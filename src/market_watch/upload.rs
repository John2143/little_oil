//! Sends recorded books to a big_oil server, and asks it which markets are
//! worth recording. Off unless `market_watch.upload_url` and
//! `market_watch.league` are both set.
//!
//! books.jsonl is the queue: `uploaded.json` holds how much of it was dealt
//! with, so an interrupted or offline session continues next time. The server
//! ignores a book it already has, so sending one twice is harmless. Books
//! without both names, or recorded with no league set, stay local, and so do
//! derived ones: the server turns a book around itself.

use super::{MarketWatchSettings, Status, WatchMarket, next};
use anyhow::Context;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

/// The server takes at most 20 books and 64 KiB at once.
const BATCH: usize = 20;
const BATCH_BYTES: usize = 60_000;
/// Pause before another try when the server could not be reached.
const RETRY: Duration = Duration::from_secs(30);
/// Also the longest that stopping a recording waits for a dead server.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How many of the server's busiest markets to suggest.
const SUGGESTED: usize = 40;

/// Why books were not sent.
#[derive(Debug)]
enum Failure {
    /// Worth another try.
    Later(String),
    /// The server will not take this batch however often it is sent.
    Refused(String),
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Failure::Later(format!("{e:#}"))
    }
}

pub(super) struct Server {
    url: String,
    league: String,
    agent: ureq::Agent,
}

impl Server {
    /// The configured server, if uploading is on.
    pub(super) fn of(cfg: &MarketWatchSettings) -> Option<Self> {
        let (url, league) = (cfg.upload_url.trim(), cfg.league.trim());
        if url.is_empty() || league.is_empty() {
            return None;
        }
        Some(Self {
            url: url.trim_end_matches('/').into(),
            league: league.into(),
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(TIMEOUT))
                .build()
                .into(),
        })
    }

    /// The busiest markets with the time their last book was captured.
    fn markets(&self) -> anyhow::Result<Vec<(WatchMarket, Option<u64>)>> {
        #[derive(Deserialize)]
        struct Answer {
            markets: Vec<Row>,
        }
        #[derive(Deserialize)]
        struct Row {
            base_name: Option<String>,
            quote_name: Option<String>,
            book: Option<Captured>,
        }
        #[derive(Deserialize)]
        struct Captured {
            captured_at_ms: u64,
        }
        let mut resp = self
            .agent
            .get(format!("{}/v1/poe2/markets", self.url))
            .query("league", &self.league)
            .call()?;
        anyhow::ensure!(resp.status() == 200, "HTTP {}", resp.status());
        let answer: Answer = resp.body_mut().read_json()?;
        Ok(answer
            .markets
            .into_iter()
            .filter_map(|r| {
                let market = next::known(&WatchMarket {
                    want: r.base_name?,
                    have: r.quote_name?,
                })?;
                Some((market, r.book.map(|b| b.captured_at_ms)))
            })
            .take(SUGGESTED)
            .collect())
    }

    /// Send one batch; the books the server rejected, with the reason.
    fn send(&self, batch: &Batch) -> Result<Vec<Rejected>, Failure> {
        #[derive(Deserialize)]
        struct Answer {
            results: Vec<Outcome>,
        }
        #[derive(Deserialize)]
        struct Outcome {
            status: String,
            reason: Option<String>,
        }
        let later = |e: ureq::Error| Failure::Later(e.to_string());
        let mut resp = self
            .agent
            .post(format!("{}/v1/poe2/books", self.url))
            .send_json(json!({"league": batch.league, "books": batch.books}))
            .map_err(later)?;
        let status = resp.status().as_u16();
        if status != 200 {
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            let what = format!(
                "HTTP {status} {}",
                body.chars().take(200).collect::<String>().trim()
            );
            return Err(match status {
                400 | 413 | 415 | 422 => Failure::Refused(what),
                _ => Failure::Later(what),
            });
        }
        let Answer { results } = resp.body_mut().read_json().map_err(later)?;
        if results.len() != batch.books.len() {
            return Err(Failure::Later("the answer does not match the books".into()));
        }
        Ok(results
            .into_iter()
            .zip(&batch.books)
            .filter(|(r, _)| r.status == "rejected")
            .map(|(r, book)| Rejected {
                id: book["id"].clone(),
                reason: r.reason,
            })
            .collect())
    }
}

/// One line of rejected.jsonl.
#[derive(Debug, Serialize)]
struct Rejected {
    id: Value,
    reason: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
struct Batch {
    league: String,
    books: Vec<Value>,
    /// Bytes of books.jsonl covered, lines that stay local included.
    used: usize,
}

/// The first batch of `text`: complete lines of books.jsonl, up to the limits
/// of the server or a change of league.
fn next_batch(text: &[u8]) -> Batch {
    let mut batch = Batch::default();
    let mut bytes = 0;
    for line in text.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        let book = serde_json::from_slice::<Value>(line)
            .ok()
            .filter(|b| b["derived"] != true);
        if let Some(mut book) = book
            && let Some(Value::String(league)) =
                book.as_object_mut().and_then(|b| b.remove("league"))
            && book["market"]["want"].is_string()
            && book["market"]["have"].is_string()
        {
            let full = batch.books.len() == BATCH || bytes + line.len() > BATCH_BYTES;
            if !batch.books.is_empty() && (full || league != batch.league) {
                break;
            }
            batch.league = league;
            batch.books.push(book);
            bytes += line.len();
        }
        batch.used += line.len();
    }
    batch
}

/// How much of books.jsonl was dealt with.
#[derive(Default, Serialize, Deserialize)]
struct Progress {
    offset: u64,
}

const PROGRESS: &str = "uploaded.json";

/// Send every book not sent before; `sent` is told the number after each
/// batch.
fn send_pending(server: &Server, out_dir: &Path, sent: &dyn Fn(u64)) -> Result<(), Failure> {
    let mut file = match std::fs::File::open(out_dir.join("books.jsonl")) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Failure::Later(e.to_string())),
    };
    let mut progress: Progress = std::fs::read(out_dir.join(PROGRESS))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // The file was replaced by a shorter one.
    if progress.offset > file.metadata().context("books.jsonl")?.len() {
        progress.offset = 0;
    }
    let mut text = Vec::new();
    file.seek(SeekFrom::Start(progress.offset))
        .and_then(|_| file.read_to_end(&mut text))
        .context("reading books.jsonl")?;
    let mut rest = &text[..];
    loop {
        let batch = next_batch(rest);
        if batch.used == 0 {
            return Ok(());
        }
        let rejected = match batch.books.is_empty() {
            true => Vec::new(),
            false => server.send(&batch)?,
        };
        keep_rejected(out_dir, &rejected)?;
        rest = &rest[batch.used..];
        progress.offset += batch.used as u64;
        std::fs::write(
            out_dir.join(PROGRESS),
            serde_json::to_vec(&progress).context("progress")?,
        )
        .context("writing uploaded.json")?;
        sent((batch.books.len() - rejected.len()) as u64);
    }
}

fn keep_rejected(out_dir: &Path, rejected: &[Rejected]) -> anyhow::Result<()> {
    if rejected.is_empty() {
        return Ok(());
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out_dir.join("rejected.jsonl"))
        .context("opening rejected.jsonl")?;
    for r in rejected {
        tracing::warn!(id = %r.id, reason = ?r.reason, "the server rejected a book");
        writeln!(f, "{}", serde_json::to_string(r)?)?;
    }
    Ok(())
}

/// Upload in the background of a recording: once at the start, then whenever
/// `saved` reports a new book, until its sender is gone.
pub(super) fn run(
    server: &Server,
    out_dir: &Path,
    saved: Receiver<()>,
    status: &Mutex<Status>,
    on_status: &(dyn Fn() + Sync),
) {
    let update = |f: &dyn Fn(&mut Status)| {
        f(&mut status.lock());
        on_status();
    };
    let mut listed = false;
    let mut refused = false;
    loop {
        if !listed {
            match server.markets() {
                Ok(markets) => {
                    listed = true;
                    update(&|s| suggest(s, &markets));
                }
                Err(e) => tracing::warn!("no market list from the server: {e:#}"),
            }
        }
        if !refused {
            let result = send_pending(server, out_dir, &|n| update(&|s| s.uploaded += n));
            let note = match result {
                Ok(()) => None,
                Err(Failure::Later(e)) => Some(format!("Not uploaded yet, will retry: {e}")),
                Err(Failure::Refused(e)) => {
                    refused = true;
                    Some(format!("Upload stopped, the server refused the books: {e}"))
                }
            };
            if status.lock().upload_note != note {
                update(&|s| s.upload_note = note.clone());
            }
        }
        match saved.recv_timeout(RETRY) {
            // One pass sends everything saved so far.
            Ok(()) => while saved.try_recv().is_ok() {},
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Add the server's markets to the suggestions, after the configured ones.
fn suggest(status: &mut Status, markets: &[(WatchMarket, Option<u64>)]) {
    for (market, captured) in markets {
        if let Some(at) = captured {
            let latest = status.recorded.entry(market.clone()).or_default();
            *latest = (*latest).max(*at);
        }
        let listed = status
            .markets
            .iter()
            .filter_map(next::known)
            .any(|m| m == *market || m == market.reversed());
        if !listed {
            status.markets.push(market.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// Answers one request per entry of `answers` with that status and body,
    /// and returns the request lines and bodies.
    fn serve(
        answers: Vec<(u16, String)>,
    ) -> (String, std::thread::JoinHandle<Vec<(String, String)>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut request, mut length, mut line) = (String::new(), 0, String::new());
                reader.read_line(&mut request).unwrap();
                while reader.read_line(&mut line).unwrap() > 2 {
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        length = v.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut got = vec![0; length];
                reader.read_exact(&mut got).unwrap();
                seen.push((request, String::from_utf8(got).unwrap()));
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            seen
        });
        (url, thread)
    }

    fn server(url: &str) -> Server {
        Server::of(&MarketWatchSettings {
            upload_url: url.into(),
            league: "Conquerors of Wraeclast".into(),
            ..Default::default()
        })
        .unwrap()
    }

    fn line(id: &str, want: &str, league: &str) -> String {
        format!(
            r#"{{"id":"{id}","market":{{"want":{want},"have":"Chaos Orb"}},"league":{league}}}"#
        ) + "\n"
    }

    fn ids(books: &Value) -> Vec<&str> {
        let books = books.as_array().unwrap();
        books.iter().map(|b| b["id"].as_str().unwrap()).collect()
    }

    fn stored(n: usize) -> String {
        json!({"results": vec![json!({"id": null, "status": "stored", "reason": null}); n]})
            .to_string()
    }

    #[test]
    fn off_until_both_address_and_league_are_set() {
        assert!(Server::of(&MarketWatchSettings::default()).is_none());
        let only_url = MarketWatchSettings {
            upload_url: "http://x".into(),
            league: " ".into(),
            ..Default::default()
        };
        assert!(Server::of(&only_url).is_none());
    }

    #[test]
    fn a_batch_is_one_league_and_leaves_out_what_stays_local() {
        let (divine, a, b) = (r#""Divine Orb""#, r#""A""#, r#""B""#);
        let text = [
            line("1", divine, a),
            line("unnamed", "null", a),
            line("no-league", divine, "null"),
            "damaged\n".into(),
            line("2", divine, a),
            line("3", divine, b),
            line("unfinished", divine, b).trim_end().into(),
        ]
        .concat();
        let first = next_batch(text.as_bytes());
        assert_eq!(first.league, "A");
        assert_eq!(ids(&json!(first.books)), ["1", "2"]);
        // The league goes with the batch, not the book.
        assert!(first.books[0].get("league").is_none());
        let rest = &text.as_bytes()[first.used..];
        let second = next_batch(rest);
        assert_eq!(second.league, "B");
        assert_eq!(ids(&json!(second.books)), ["3"]);
        assert_eq!(next_batch(&rest[second.used..]).used, 0);
    }

    #[test]
    fn derived_books_stay_local_but_count_as_dealt_with() {
        let derived = |id: &str| {
            let line = line(id, r#""A""#, r#""Divine Orb""#);
            line.replacen('{', r#"{"derived":true,"#, 1)
        };
        let shown = |id: &str| line(id, r#""Divine Orb""#, r#""A""#);
        let text = [shown("1"), derived("2"), shown("3"), derived("4")].concat();
        let batch = next_batch(text.as_bytes());
        let ids: Vec<_> = batch.books.iter().map(|b| &b["id"]).collect();
        assert_eq!(ids, ["1", "3"]);
        assert_eq!(batch.used, text.len());

        let batch = next_batch(derived("5").as_bytes());
        assert_eq!((batch.books.len(), batch.used), (0, derived("5").len()));
    }

    #[test]
    fn batches_keep_to_the_limits_of_the_server() {
        let many: String = (0..45)
            .map(|i| line(&i.to_string(), r#""Divine Orb""#, r#""A""#))
            .collect();
        assert_eq!(next_batch(many.as_bytes()).books.len(), BATCH);
        let long = line(&"x".repeat(25_000), r#""Divine Orb""#, r#""A""#).repeat(3);
        assert_eq!(next_batch(long.as_bytes()).books.len(), 2);
    }

    #[test]
    fn each_book_is_sent_once_and_rejected_ones_are_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let books = dir.path().join("books.jsonl");
        let divine = |id| line(id, r#""Divine Orb""#, r#""A""#);
        std::fs::write(&books, divine("1") + &divine("2") + &divine("3")).unwrap();
        let answer = json!({"results": [
            {"id": "1", "status": "stored", "reason": null},
            {"id": "2", "status": "rejected", "reason": "crossed"},
            {"id": "3", "status": "duplicate", "reason": null},
        ]});
        let (url, requests) = serve(vec![(200, answer.to_string()), (200, stored(1))]);
        let server = server(&url);
        let sent = Mutex::new(0);
        let count = |n| *sent.lock() += n;

        send_pending(&server, dir.path(), &count).unwrap();
        assert_eq!(*sent.lock(), 2);
        // Nothing new, so no request.
        send_pending(&server, dir.path(), &count).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&books)
            .unwrap();
        f.write_all(divine("4").as_bytes()).unwrap();
        send_pending(&server, dir.path(), &count).unwrap();
        assert_eq!(*sent.lock(), 3);

        let requests = requests.join().unwrap();
        assert!(requests[0].0.starts_with("POST /v1/poe2/books "));
        let body: Value = serde_json::from_str(&requests[0].1).unwrap();
        assert_eq!(body["league"], "A");
        assert_eq!(ids(&body["books"]), ["1", "2", "3"]);
        let body: Value = serde_json::from_str(&requests[1].1).unwrap();
        assert_eq!(ids(&body["books"]), ["4"]);
        let rejected = std::fs::read_to_string(dir.path().join("rejected.jsonl")).unwrap();
        assert_eq!(rejected, "{\"id\":\"2\",\"reason\":\"crossed\"}\n");
    }

    #[test]
    fn a_failed_batch_stays_in_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("books.jsonl"),
            line("1", r#""Divine Orb""#, r#""A""#),
        )
        .unwrap();
        let (url, requests) = serve(vec![
            (503, "warming up".into()),
            (404, String::new()),
            (400, "unknown league".into()),
            (200, stored(0)),
            (200, stored(1)),
        ]);
        let server = server(&url);
        let send = || send_pending(&server, dir.path(), &|_| {});
        assert!(matches!(send(), Err(Failure::Later(e)) if e.contains("warming up")));
        assert!(matches!(send(), Err(Failure::Later(_))));
        assert!(matches!(send(), Err(Failure::Refused(e)) if e.contains("unknown league")));
        // An answer that does not cover the batch.
        assert!(matches!(send(), Err(Failure::Later(_))));
        send().unwrap();
        let requests = requests.join().unwrap();
        assert!(requests.iter().all(|r| r.1 == requests[0].1));
        // Nobody listens any more, but nothing is left to send either.
        send().unwrap();
    }

    #[test]
    fn the_servers_markets_follow_the_configured_ones() {
        let row = |base: Value, book: Value| json!({"base": "x", "base_name": base, "quote_name": "Chaos Orb", "book": book});
        let answer = json!({"league": "x", "markets": [
            row(json!("Regal Orb"), json!({"captured_at_ms": 500, "best_bid": null, "best_ask": 1})),
            row(json!("Divine Orb"), Value::Null),
            row(Value::Null, Value::Null),
            row(json!("Item Added Yesterday"), Value::Null),
            row(json!("Vaal Orb"), Value::Null),
        ]});
        let (url, requests) = serve(vec![(200, answer.to_string())]);
        let markets = server(&url).markets().unwrap();
        assert!(
            requests.join().unwrap()[0]
                .0
                .starts_with("GET /v1/poe2/markets?league=Conquerors%20of%20Wraeclast ")
        );
        let chaos = |want: &str| WatchMarket::new(want, "Chaos Orb");
        let mut status = Status {
            // The other direction of Divine Orb for Chaos Orb.
            markets: vec![WatchMarket::new("Chaos Orb", "Divine Orb")],
            ..Status::default()
        };
        suggest(&mut status, &markets);
        assert_eq!(
            status.markets,
            [
                WatchMarket::new("Chaos Orb", "Divine Orb"),
                chaos("Regal Orb"),
                chaos("Vaal Orb"),
            ]
        );
        assert_eq!(
            status.recorded,
            next::Times::from([(chaos("Regal Orb"), 500)])
        );
    }

    #[test]
    fn a_book_saved_just_before_stopping_is_still_sent() {
        let dir = tempfile::tempdir().unwrap();
        let (url, requests) = serve(vec![
            (200, json!({"markets": []}).to_string()),
            (200, stored(1)),
        ]);
        let server = server(&url);
        let status = Mutex::new(Status::default());
        let (saved, signal) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| run(&server, dir.path(), signal, &status, &|| {}));
            std::fs::write(
                dir.path().join("books.jsonl"),
                line("1", r#""Divine Orb""#, r#""A""#),
            )
            .unwrap();
            saved.send(()).unwrap();
            drop(saved);
        });
        assert_eq!(requests.join().unwrap().len(), 2);
        assert_eq!(status.lock().uploaded, 1);
        assert_eq!(status.lock().upload_note, None);
    }
}
