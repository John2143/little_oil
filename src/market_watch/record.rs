//! Record mode: log every order book the player hovers, in any market.
//!
//! Unlike the prompted watch ([`super::run`]) there is no market list. While
//! recording, one thread captures the region every [`INTERVAL_MS`] and queues
//! each new picture that holds still; the caller's thread reads the queue.
//! OCR of one book takes seconds, and a hover may be shorter than that.
//! Nothing is captured while another window than the game has the focus, and
//! pictures without the exchange panel are not read ([`Panel`]).
//!
//! A picture with a book is read [`MIN_READS`]–[`MAX_READS`] times, each time
//! cut by a few more pixels: OCR of the same pixels repeats its mistakes,
//! while a shifted cut makes different ones, so the reads can outvote them
//! ([`Tally`]). Each book becomes two lines of `books.jsonl`: as shown, and
//! derived from it, as the game shows it with I Want and I Have swapped.
//!
//! Like the rest of market watch this only reads the screen.

use super::ocr::Reader;
use super::panel::Panel;
use super::parse::{self, Book, FrameText, Level};
use super::{
    Control, Fingerprint, MarketWatchSettings, Pixels, Status, WatchMarket, names, next, now_ms,
    upload,
};
use crate::ScreenRegion;
use crate::app::App;
use crate::screenshot::ScreenshotData;
use anyhow::{Context, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

/// Pause between captures; short, so that a one-second hover is seen.
const INTERVAL_MS: u64 = 200;
/// Looks at the screen per check that the game has the focus: once a second,
/// as asking takes the desktop about 8 ms.
const FOCUS_EVERY: u32 = 5;
/// A picture without the exchange is still read this long after the last read,
/// in case the panel no longer looks as learned (new resolution).
const UNSEEN: Duration = Duration::from_secs(30);
/// Pictures waiting for OCR before capturing pauses (about 2 MB each).
const QUEUE: usize = 64;
/// The same book seen again within this time is not another observation.
const SAME_BOOK_MS: u64 = 10_000;
/// Shown while there is nothing to read.
const HOVER: &str = "Hover a Market Ratio";
const MIN_READS: usize = 3;
const MAX_READS: usize = 5;
/// Pixels cut off the top and left of the frame for each read of a book. On
/// four real captures 0, 3 and 7 together read all 48 rows; single reads got
/// 7 to 12 of 12.
const CUTS: [usize; MAX_READS] = [0, 3, 7, 5, 1];

/// The pair as read off the screen; `None` when a name was not clear.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Pair {
    pub want: Option<String>,
    pub have: Option<String>,
}

impl Pair {
    fn of(text: &FrameText) -> Self {
        let [want, have] = names::read_pair(text).map(|n| n.map(str::to_string));
        Self { want, have }
    }

    fn reversed(&self) -> Self {
        Self {
            want: self.have.clone(),
            have: self.want.clone(),
        }
    }

    /// The market, when both names are known.
    pub(super) fn named(self) -> Option<WatchMarket> {
        Some(WatchMarket {
            want: self.want?,
            have: self.have?,
        })
    }
}

/// One line of books.jsonl.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Recorded {
    /// Unique per book.
    pub id: String,
    /// little_oil version that read it.
    pub version: String,
    /// Unix time in milliseconds of the first frame showing the book.
    pub ts_ms: u64,
    pub market: Pair,
    /// `market_watch.league` at the time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub league: Option<String>,
    pub book: Book,
    /// OCR reads combined into `book`.
    pub reads: u32,
    /// PNG of that first frame, relative to the output directory.
    pub frame: Option<String>,
    /// Not seen on screen: the line before it with I Want and I Have swapped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub derived: bool,
}

/// Votes of several reads of one book.
#[derive(Default)]
struct Tally {
    /// Cuts of [`CUTS`] tried.
    attempts: usize,
    /// Reads that found the tables.
    reads: u32,
    names: [BTreeMap<String, u32>; 2],
    /// Votes per (competing table?, row).
    rows: BTreeMap<(bool, u32), Vec<(Level, u32)>>,
    /// Rows each read saw, read or not.
    totals: Vec<u32>,
    /// Reads that found the game saying a side is empty: available, competing.
    empty_votes: [u32; 2],
}

/// Votes a value needs: one will do while there are fewer than three reads,
/// then two.
fn needed(reads: u32) -> u32 {
    if reads >= 3 { 2 } else { 1 }
}

/// The value with more votes than any other, if it has as many as [`needed`].
fn winner<T>(votes: impl IntoIterator<Item = (T, u32)>, reads: u32) -> Option<T> {
    let mut votes: Vec<(T, u32)> = votes.into_iter().collect();
    votes.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let runner_up = votes.get(1).map_or(0, |(_, n)| *n);
    let (value, n) = votes.into_iter().next()?;
    (n >= needed(reads) && n > runner_up).then_some(value)
}

fn sides(book: &Book) -> [(bool, &[Level]); 2] {
    [(false, &book.available), (true, &book.competing)]
}

impl Tally {
    fn add(&mut self, pair: &Pair, book: &Book) {
        self.reads += 1;
        for (votes, name) in self.names.iter_mut().zip([&pair.want, &pair.have]) {
            if let Some(name) = name {
                *votes.entry(name.clone()).or_default() += 1;
            }
        }
        self.empty_votes[0] += u32::from(book.available_empty);
        self.empty_votes[1] += u32::from(book.competing_empty);
        let mut total = book.unparsed_rows;
        for (competing, levels) in sides(book) {
            total += levels.len() as u32;
            for level in levels {
                // Without a row there is nothing to line the level up with.
                let Some(row) = level.row else { continue };
                let votes = self.rows.entry((competing, row)).or_default();
                match votes.iter_mut().find(|(l, _)| l == level) {
                    Some((_, n)) => *n += 1,
                    None => votes.push((level.clone(), 1)),
                }
            }
        }
        self.totals.push(total);
    }

    fn pair(&self) -> Pair {
        let [want, have] = [0, 1].map(|i| {
            winner(
                self.names[i].iter().map(|(k, n)| (k.clone(), *n)),
                self.reads,
            )
        });
        Pair { want, have }
    }

    /// `pair` and `book` the way round the tallied book is, when they can be
    /// another look at it: as they are, or with I Want and I Have swapped.
    fn aligned(&self, pair: Pair, book: Book) -> Option<(Pair, Book)> {
        if self.fits(&pair, &book) {
            return Some((pair, book));
        }
        let (pair, book) = (pair.reversed(), book.reversed());
        self.fits(&pair, &book).then_some((pair, book))
    }

    /// Whether `pair` and `book` can be another look at the tallied book:
    /// the names do not contradict it, and at most one row does (one misread
    /// digit).
    fn fits(&self, pair: &Pair, book: &Book) -> bool {
        let names_fit = self
            .names
            .iter()
            .zip([&pair.want, &pair.have])
            .all(|(votes, name)| match name {
                Some(n) => votes.is_empty() || votes.contains_key(n.as_str()),
                None => true,
            });
        if !book.has_levels() {
            let own = self.book();
            return names_fit
                && !own.has_levels()
                && (book.available_empty, book.competing_empty)
                    == (own.available_empty, own.competing_empty);
        }
        let mut agree = 0;
        let mut differ = 0;
        for (competing, levels) in sides(book) {
            for level in levels {
                let Some(votes) = level.row.and_then(|r| self.rows.get(&(competing, r))) else {
                    continue;
                };
                match votes.iter().any(|(l, _)| l == level) {
                    true => agree += 1,
                    false => differ += 1,
                }
            }
        }
        names_fit && differ <= 1 && agree > differ
    }

    fn book(&self) -> Book {
        let mut book = Book::default();
        for (&(competing, _), votes) in &self.rows {
            if let Some(level) = winner(votes.iter().cloned(), self.reads) {
                match competing {
                    true => book.competing.push(level),
                    false => book.available.push(level),
                }
            }
        }
        book.available = parse::in_order(book.available, true);
        book.competing = parse::in_order(book.competing, false);
        let empty = |votes: u32| votes >= needed(self.reads);
        book.available_empty = book.available.is_empty() && empty(self.empty_votes[0]);
        book.competing_empty = book.competing.is_empty() && empty(self.empty_votes[1]);
        // The row count most reads agree on, less the rows that made it.
        let read = (book.available.len() + book.competing.len()) as u32;
        let mut totals: BTreeMap<u32, u32> = BTreeMap::new();
        for t in &self.totals {
            *totals.entry(*t).or_default() += 1;
        }
        let total = totals
            .into_iter()
            .max_by_key(|&(_, n)| n)
            .map_or(0, |(t, _)| t);
        let placed = self.rows.len() as u32;
        book.unparsed_rows = total.max(placed).saturating_sub(read);
        book
    }

    fn wants_read(&self) -> bool {
        self.attempts < MIN_READS || (self.attempts < MAX_READS && !self.complete())
    }

    /// Read `frame`, known to show the tallied book, with the next cut.
    fn read(&mut self, reader: &dyn Reader, frame: &ScreenshotData) -> anyhow::Result<()> {
        let text = reader.read(&cut(frame, CUTS[self.attempts]))?;
        self.attempts += 1;
        if let Some(book) = parse::parse(&text).filter(Book::known) {
            self.add(&Pair::of(&text), &book);
        }
        Ok(())
    }

    fn complete(&self) -> bool {
        let pair = self.pair();
        pair.want.is_some() && pair.have.is_some() && self.book().unparsed_rows == 0
    }
}

/// A new picture that held still.
struct Scene {
    ts_ms: u64,
    frame: ScreenshotData,
}

/// What the capture thread tells the reader.
enum Event {
    Scene(Scene),
    /// The exchange is no longer on screen.
    Closed,
    /// The game went to the background, or came back.
    Away,
    Back,
}

/// The book being tallied.
struct Open {
    /// The first scene showing it.
    first: Scene,
    tally: Tally,
}

/// `frame` without its first `n` columns and rows.
fn cut(frame: &ScreenshotData, n: usize) -> ScreenshotData {
    let n = n
        .min(frame.width.saturating_sub(1))
        .min(frame.height.saturating_sub(1));
    ScreenshotData {
        width: frame.width - n,
        height: frame.height - n,
        pixels: frame
            .pixels
            .chunks_exact(frame.width * 4)
            .skip(n)
            .flat_map(|row| &row[n * 4..])
            .copied()
            .collect(),
        origin: (frame.origin.0 + n as i32, frame.origin.1 + n as i32),
    }
}

/// What a look at the screen gave.
pub(crate) enum Shot {
    Picture(ScreenshotData),
    /// The game is not in front; nothing was captured.
    Away,
    /// There are no more frames.
    #[cfg_attr(not(test), expect(dead_code, reason = "only a recording ends"))]
    End,
}

/// Where record mode gets its frames; a recording in tests.
pub(crate) trait Frames: Send {
    fn next(&mut self) -> anyhow::Result<Shot>;
}

struct Live<'a> {
    app: &'a App,
    region: ScreenRegion,
    /// Calls of `next` so far.
    looks: u32,
    in_front: bool,
}

impl<'a> Live<'a> {
    fn new(app: &'a App, region: ScreenRegion) -> Self {
        Self {
            app,
            region,
            looks: 0,
            in_front: true,
        }
    }
}

impl Frames for Live<'_> {
    fn next(&mut self) -> anyhow::Result<Shot> {
        let backend = self.app.backend();
        if self.looks > 0 {
            backend.sleep_ms(INTERVAL_MS);
        }
        if self.looks.is_multiple_of(FOCUS_EVERY) {
            // A desktop that cannot tell must not stop the recording.
            self.in_front = backend.game_in_front().unwrap_or(true);
        }
        self.looks += 1;
        if !self.in_front {
            return Ok(Shot::Away);
        }
        backend.capture_region(self.region).map(Shot::Picture)
    }
}

/// Record until `ctl.stop` is set.
pub(crate) fn run(
    app: &App,
    reader: &dyn Reader,
    out_dir: &Path,
    ctl: &Control,
    status: &Mutex<Status>,
    on_status: &(dyn Fn() + Sync),
) -> anyhow::Result<()> {
    let cfg = app.settings.read().market_watch.clone();
    let mut frames = Live::new(app, super::check_region(&cfg)?);
    record(&cfg, &mut frames, reader, out_dir, ctl, status, on_status)
}

fn record(
    cfg: &MarketWatchSettings,
    frames: &mut dyn Frames,
    reader: &dyn Reader,
    out_dir: &Path,
    ctl: &Control,
    status: &Mutex<Status>,
    on_status: &(dyn Fn() + Sync),
) -> anyhow::Result<()> {
    std::fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    // Two recorders would save and upload every book twice. Closing the file
    // unlocks it, however recording ends.
    let _only_one = lock(out_dir)?;
    let update = |f: &dyn Fn(&mut Status)| {
        f(&mut status.lock());
        on_status();
    };
    let recorded = next::recorded_before(out_dir);
    update(&|s| {
        *s = Status {
            note: Some(HOVER.into()),
            markets: cfg.markets.clone(),
            recorded: recorded.clone(),
            ..Status::default()
        }
    });

    let panel = Panel::load(out_dir, cfg.region);
    // Where the tooltip opens: the same place every time, so once one was
    // found, in this session or before, only a change there is worth a read.
    // The panel glows and the game moves around it.
    let tooltip = Mutex::new(panel.as_ref().map(|p| p.tooltip));
    let panel = Mutex::new(panel);
    let (send, events) = std::sync::mpsc::sync_channel(QUEUE);
    let server = upload::Server::of(cfg);
    let (saved_one, on_saved) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let capture = scope.spawn(|| capture(frames, ctl, &tooltip, &panel, UNSEEN, send));
        // Dropped when recording ends, which ends the upload thread.
        let saved_one = saved_one;
        if let Some(server) = &server {
            scope.spawn(move || upload::run(server, out_dir, on_saved, status, on_status));
        }

        let mut current: Option<Open> = None;
        let mut saved: Option<Open> = None;
        let mut save = |open: Open| -> anyhow::Result<()> {
            // One failed read mid-hover ends a book; the rest of the hover
            // shows it again. Swapping I Want and I Have shows the book that
            // was derived from it.
            if let Some(last) = &saved
                && open.first.ts_ms.saturating_sub(last.first.ts_ms) < SAME_BOOK_MS
                && last
                    .tally
                    .aligned(open.tally.pair(), open.tally.book())
                    .is_some()
            {
                return Ok(());
            }
            let named = open.tally.pair().named().is_some();
            if let Some((line, written)) = append(out_dir, cfg, &open)? {
                // Nobody listens while uploading is off.
                let _ = saved_one.send(());
                update(&|s| {
                    s.readings_total += written;
                    s.last = Some(line.clone());
                    s.note = Some(
                        match named {
                            true => "Saved. Hover the next Market Ratio",
                            false => "Saved, but the item names were not clear",
                        }
                        .into(),
                    );
                });
            } else {
                update(&|s| s.note = Some("Could not read that order book".into()));
            }
            saved = Some(open);
            Ok(())
        };

        for event in events {
            let scene = match event {
                Event::Scene(scene) => scene,
                Event::Closed => {
                    if let Some(open) = current.take() {
                        save(open)?;
                    }
                    continue;
                }
                Event::Away => {
                    if let Some(open) = current.take() {
                        save(open)?;
                    }
                    update(&|s| s.note = Some("Paused: the game is not in front".into()));
                    continue;
                }
                Event::Back => {
                    update(&|s| s.note = Some(HOVER.into()));
                    continue;
                }
            };
            let mut text = reader.read(&scene.frame)?;
            let mut attempts = 1;
            if parse::parse(&text).is_none() && parse::hints_at_tooltip(&text) {
                text = reader.read(&cut(&scene.frame, CUTS[attempts]))?;
                attempts += 1;
            }
            let Some(book) = parse::parse(&text).filter(Book::known) else {
                if let Some(open) = current.take() {
                    save(open)?;
                }
                continue;
            };
            let opened = parse::tooltip_columns(&text.plain).map(|c| c.bounds());
            if opened.is_some() {
                *tooltip.lock() = opened;
            }
            let pair = Pair::of(&text);
            // A second attempt read a cut, which moves the words.
            if attempts == 1
                && pair.want.is_some()
                && pair.have.is_some()
                && !panel.lock().as_ref().is_some_and(|p| p.shows(&scene.frame))
                && let Some(opened) = opened
                && let Some(learned) = Panel::learn(cfg.region, &scene.frame, &text, opened)
            {
                if let Err(e) = learned.save(out_dir) {
                    tracing::warn!("{e:#}");
                }
                *panel.lock() = Some(learned);
            }
            // The cursor moved over the tooltip: one more vote.
            if let Some(open) = &mut current
                && let Some((pair, book)) = open.tally.aligned(pair.clone(), book.clone())
            {
                open.tally.add(&pair, &book);
                continue;
            }
            if let Some(open) = current.take() {
                save(open)?;
            }
            update(&|s| s.note = Some("Reading…".into()));
            let mut tally = Tally {
                attempts,
                ..Tally::default()
            };
            tally.add(&pair, &book);
            while tally.wants_read() {
                tally.read(reader, &scene.frame)?;
            }
            // Counts now, not once the tooltip closes, so that the player
            // sees the next market while this one is still open.
            if tally.book().known() {
                let market = tally.pair().named();
                update(&|s| match &market {
                    Some(market) => {
                        s.recorded.insert(market.clone(), scene.ts_ms);
                        s.note = Some("Read. Open the next market".into());
                    }
                    None => s.note = Some("Read, but the item names were not clear".into()),
                });
            }
            current = Some(Open {
                first: scene,
                tally,
            });
        }
        if let Some(open) = current.take() {
            save(open)?;
        }
        capture.join().expect("the capture thread does not panic")
    })?;
    update(&|s| {
        s.done = true;
        s.note = None;
    });
    Ok(())
}

/// The lock held while recording into `out_dir`.
fn lock(out_dir: &Path) -> anyhow::Result<File> {
    let path = out_dir.join("record.lock");
    let file = File::create(&path).with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("Another little_oil is already recording"),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// Send every new picture of the exchange that holds still, and when the
/// exchange or the game goes away, until `ctl.stop` is set, the frames end or
/// the reader is gone. Without a known panel, and `unseen` after the last
/// picture sent, any picture counts.
fn capture(
    frames: &mut dyn Frames,
    ctl: &Control,
    tooltip: &Mutex<Option<(i32, i32, i32, i32)>>,
    panel: &Mutex<Option<Panel>>,
    unseen: Duration,
    events: SyncSender<Event>,
) -> anyhow::Result<()> {
    let mut previous: Option<Fingerprint> = None;
    let mut sent: Option<ScreenshotData> = None;
    let mut last_sent = Instant::now();
    // The reader was last sent a picture.
    let mut open = false;
    let mut away = false;
    while !ctl.stop.load(Ordering::Acquire) {
        let frame = match frames.next()? {
            Shot::Picture(frame) => frame,
            Shot::Away => {
                if !std::mem::replace(&mut away, true) {
                    (previous, sent, open) = (None, None, false);
                    if events.send(Event::Away).is_err() {
                        break;
                    }
                }
                continue;
            }
            Shot::End => break,
        };
        if std::mem::take(&mut away) && events.send(Event::Back).is_err() {
            break;
        }
        let ts_ms = now_ms();
        let look = Fingerprint::of(&frame);
        let still = previous.as_ref().is_some_and(|p| p.same_as(&look));
        previous = Some(look);
        let area = *tooltip.lock();
        if still
            && sent
                .as_ref()
                .is_none_or(|s| Pixels::of(s, area).changed(&frame))
        {
            let visible = panel.lock().as_ref().is_none_or(|p| p.shows(&frame));
            if !visible && last_sent.elapsed() < unseen {
                // The same tooltip opened again is new.
                sent = None;
                if std::mem::take(&mut open) && events.send(Event::Closed).is_err() {
                    break;
                }
                continue;
            }
            (last_sent, open) = (Instant::now(), true);
            sent = Some(frame.clone());
            if events.send(Event::Scene(Scene { ts_ms, frame })).is_err() {
                break;
            }
        }
    }
    Ok(())
}

/// Append `open` to `out_dir/books.jsonl`, saving its frame first, and, when
/// both names are known, the reverse market derived from it. Returns the line
/// to show and how many books were written, or `None` when nothing was read.
fn append(
    out_dir: &Path,
    cfg: &MarketWatchSettings,
    open: &Open,
) -> anyhow::Result<Option<(String, u64)>> {
    let (book, market) = (open.tally.book(), open.tally.pair());
    if !book.known() {
        return Ok(None);
    }
    let name = |n: &Option<String>| n.clone().unwrap_or_else(|| "?".into());
    let line = format!(
        "{} ← {}: {}",
        name(&market.want),
        name(&market.have),
        book.summary()
    );
    let ts_ms = open.first.ts_ms;
    let id = || format!("{ts_ms}-{:08x}", rand::random::<u32>());
    let recorded = Recorded {
        id: id(),
        version: env!("CARGO_PKG_VERSION").into(),
        ts_ms,
        market,
        league: Some(cfg.league.trim().to_string()).filter(|l| !l.is_empty()),
        book,
        reads: open.tally.reads,
        frame: match cfg.save_frames {
            true => Some(super::save_frame(out_dir, &open.first.frame, ts_ms)?),
            false => None,
        },
        derived: false,
    };
    let mut lines = serde_json::to_string(&recorded)? + "\n";
    let mut written = 1;
    if recorded.market.want.is_some() && recorded.market.have.is_some() {
        let reverse = Recorded {
            id: id(),
            market: recorded.market.reversed(),
            book: recorded.book.reversed(),
            derived: true,
            ..recorded
        };
        lines += &(serde_json::to_string(&reverse)? + "\n");
        written = 2;
    }
    let path = out_dir.join("books.jsonl");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    f.write_all(lines.as_bytes())?;
    Ok(Some((line, written)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{blank_frame, fill_rect, test_app};
    use std::path::PathBuf;

    const DIVINE: &str = include_str!("testdata/video_divine_greater_exalted_region.json");
    const CHAOS: &str = include_str!("testdata/video_chaos_greater_exalted_region.json");
    /// Vaal Orb for Perfect Orb of Augmentation, and with the two swapped.
    const VAAL: &str = include_str!("testdata/vaal_augmentation_no_competing_region.json");
    const VAAL_SWAPPED: &str = include_str!("testdata/augmentation_vaal_no_available_region.json");

    fn text(json: &str) -> FrameText {
        serde_json::from_str(json).unwrap()
    }

    /// Stands in for a frame without the exchange panel: which text it shows,
    /// in its brightness.
    fn elsewhere(shows: u8) -> ScreenshotData {
        let region = ScreenRegion {
            x: 0,
            y: 0,
            width: 1040,
            height: 540,
        };
        let v = shows as u32;
        blank_frame(region, v << 24 | v << 16 | v << 8 | 0xFF)
    }

    /// The same with the panel's "I Want" heading, and `cursor` painted over
    /// the tooltip.
    fn frame(shows: u8, cursor: bool) -> ScreenshotData {
        let mut f = elsewhere(shows);
        fill_rect(&mut f, 130, 20, 160, 80, 0x555555FF);
        if cursor {
            fill_rect(&mut f, 500, 200, 20, 20, 0xFFFFFFFF);
        }
        f
    }
    const IDLE: u8 = 0;
    const BOOK_A: u8 = 100;
    const BOOK_B: u8 = 200;
    const ONE_SIDED: u8 = 120;
    const ONE_SIDED_SWAPPED: u8 = 140;
    const NO_ORDERS: u8 = 160;

    /// [`VAAL`] with the game saying that the other side is empty as well.
    fn no_orders() -> FrameText {
        let mut t = text(VAAL);
        let said = t.plain.iter().find(|l| l.text.contains("competing"));
        let mut line = said.unwrap().clone();
        for w in &mut line.words {
            if w.text == "competing" {
                w.text = "available".into();
            }
        }
        t.plain.push(line);
        t
    }

    struct Queue(std::vec::IntoIter<Shot>);
    impl Frames for Queue {
        fn next(&mut self) -> anyhow::Result<Shot> {
            Ok(self.0.next().unwrap_or(Shot::End))
        }
    }

    /// Reads [`frame`]s back; `garble` may damage a read, by its number.
    struct Canned<F: Fn(u32, &mut FrameText)> {
        reads: Mutex<u32>,
        garble: F,
    }
    impl<F: Fn(u32, &mut FrameText)> Reader for Canned<F> {
        fn read(&self, frame: &ScreenshotData) -> anyhow::Result<FrameText> {
            let mut n = self.reads.lock();
            *n += 1;
            let mut t = match frame.pixels[0] {
                BOOK_A => text(DIVINE),
                BOOK_B => text(CHAOS),
                ONE_SIDED => text(VAAL),
                ONE_SIDED_SWAPPED => text(VAAL_SWAPPED),
                NO_ORDERS => no_orders(),
                _ => FrameText::default(),
            };
            (self.garble)(*n, &mut t);
            Ok(t)
        }
    }

    /// The books as shown, without the derived ones, and the number of reads.
    fn record_all(
        frames: Vec<ScreenshotData>,
        garble: impl Fn(u32, &mut FrameText),
    ) -> (Vec<Recorded>, u32) {
        let (mut books, reads, _) = record_with_status(frames, garble);
        books.retain(|b| !b.derived);
        (books, reads)
    }

    fn hovers(shown: &[u8]) -> Vec<ScreenshotData> {
        let hover = |shows: &u8| {
            (0..6)
                .map(move |_| frame(*shows, false))
                .collect::<Vec<_>>()
        };
        shown.iter().flat_map(hover).collect()
    }

    fn record_with_status(
        frames: Vec<ScreenshotData>,
        garble: impl Fn(u32, &mut FrameText),
    ) -> (Vec<Recorded>, u32, Status) {
        let dir = tempfile::tempdir().unwrap();
        let shots = frames.into_iter().map(Shot::Picture).collect();
        let (books, reads, seen) = record_in(dir.path(), shots, garble);
        (books, reads, seen.into_iter().next_back().unwrap())
    }

    /// Records `shots` into `dir`: the books, the number of reads and every
    /// status reported.
    fn record_in(
        dir: &Path,
        shots: Vec<Shot>,
        garble: impl Fn(u32, &mut FrameText),
    ) -> (Vec<Recorded>, u32, Vec<Status>) {
        let reader = Canned {
            reads: Mutex::new(0),
            garble,
        };
        let status = Mutex::new(Status::default());
        let seen = Mutex::new(Vec::new());
        record(
            &MarketWatchSettings::default(),
            &mut Queue(shots.into_iter()),
            &reader,
            dir,
            &Control::default(),
            &status,
            &|| seen.lock().push(status.lock().clone()),
        )
        .unwrap();
        let books = books(dir);
        for b in &books {
            assert!(dir.join(b.frame.as_ref().unwrap()).exists());
        }
        (books, *reader.reads.lock(), seen.into_inner())
    }

    fn books(dir: &Path) -> Vec<Recorded> {
        std::fs::read_to_string(dir.join("books.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn pair(want: &str, have: &str) -> Pair {
        Pair {
            want: Some(want.into()),
            have: Some(have.into()),
        }
    }

    #[test]
    fn each_hovered_book_is_recorded_once_named_from_the_screen() {
        let mut frames = Vec::new();
        for (shows, n) in [(IDLE, 3), (BOOK_A, 20), (IDLE, 5), (BOOK_B, 20), (IDLE, 5)] {
            frames.extend((0..n).map(|_| frame(shows, false)));
        }
        let (books, reads) = record_all(frames, |_, _| {});
        assert_eq!(books.len(), 2);
        assert_eq!(books[0].market, pair("Divine Orb", "Greater Exalted Orb"));
        assert_eq!(books[0].book.available[0].ratio, [1.0, 42.0]);
        assert_eq!(books[0].book.unparsed_rows, 0);
        assert_eq!(books[1].market, pair("Chaos Orb", "Greater Exalted Orb"));
        assert_ne!(books[0].id, books[1].id);
        assert_eq!(books[0].version, env!("CARGO_PKG_VERSION"));
        // Three idle pictures once each, and the reads of two books: nothing
        // is read over and over.
        assert!(reads <= 3 + 2 * MAX_READS as u32, "{reads} reads");
    }

    #[test]
    fn a_hover_also_records_the_reverse_market() {
        let (books, _, status) = record_with_status(hovers(&[BOOK_A]), |_, _| {});
        let [shown, derived] = &books[..] else {
            panic!("{books:?}");
        };
        assert!(!shown.derived && derived.derived);
        assert_eq!(shown.market, pair("Divine Orb", "Greater Exalted Orb"));
        assert_eq!(derived.market, pair("Greater Exalted Orb", "Divine Orb"));
        assert_eq!(derived.book, shown.book.reversed());
        assert_eq!(derived.book.competing[0].ratio, [42.0, 1.0]);
        assert_ne!(derived.id, shown.id);
        assert_eq!(
            (derived.ts_ms, derived.reads, &derived.frame),
            (shown.ts_ms, shown.reads, &shown.frame)
        );
        assert_eq!(status.readings_total, 2);
    }

    #[test]
    fn an_empty_side_is_recorded_from_both_sides() {
        let (books, _, _) = record_with_status(hovers(&[ONE_SIDED]), |_, _| {});
        assert_eq!(books.len(), 2);
        assert_eq!(
            books[0].market,
            pair("Vaal Orb", "Perfect Orb of Augmentation")
        );
        let flags = |b: &Recorded| (b.book.available_empty, b.book.competing_empty);
        assert_eq!(flags(&books[0]), (false, true));
        assert_eq!(books[0].book.available[0].ratio, [5.0, 1.0]);
        assert_eq!(flags(&books[1]), (true, false));
        assert_eq!(books[1].book.competing[0].ratio, [1.0, 5.0]);
    }

    #[test]
    fn swapping_want_and_have_shows_the_book_already_derived() {
        for shown in [
            &[ONE_SIDED, ONE_SIDED_SWAPPED][..],
            &[ONE_SIDED, IDLE, ONE_SIDED_SWAPPED],
        ] {
            let (books, _, _) = record_with_status(hovers(shown), |_, _| {});
            assert_eq!(books.len(), 2, "{shown:?}");
            assert_eq!(books[0].market.want.as_deref(), Some("Vaal Orb"));
        }
    }

    #[test]
    fn a_market_without_any_orders_is_recorded() {
        let (books, _, status) = record_with_status(hovers(&[NO_ORDERS]), |_, _| {});
        assert_eq!(books.len(), 2);
        for b in &books {
            assert!(b.book.available_empty && b.book.competing_empty);
            assert!(!b.book.has_levels());
        }
        assert_eq!(status.recorded.len(), 1);
    }

    #[test]
    fn one_read_cannot_call_a_side_empty() {
        // The sentence is seen in the first read only.
        let (books, _) = record_all(hovers(&[BOOK_A]), |n, t| {
            if n == 1 {
                *t = no_orders();
            }
        });
        assert_eq!(books.len(), 1);
        assert!(!books[0].book.available_empty && !books[0].book.competing_empty);
        assert!(books[0].book.has_levels());
    }

    #[test]
    fn a_book_directly_after_another_is_a_new_line() {
        let mut frames: Vec<_> = (0..8).map(|_| frame(BOOK_A, false)).collect();
        frames.extend((0..8).map(|_| frame(BOOK_B, false)));
        let (books, _) = record_all(frames, |_, _| {});
        let wants: Vec<_> = books
            .iter()
            .map(|b| b.market.want.clone().unwrap())
            .collect();
        assert_eq!(wants, ["Divine Orb", "Chaos Orb"]);
    }

    #[test]
    fn a_moving_cursor_does_not_split_a_book() {
        let frames = [false, false, false, true, true, false, false, true, true]
            .map(|c| frame(BOOK_A, c))
            .into();
        assert_eq!(record_all(frames, |_, _| {}).0.len(), 1);
    }

    #[test]
    fn a_short_hover_still_gets_all_its_reads() {
        let frames = vec![frame(BOOK_A, false), frame(BOOK_A, false)];
        let (books, reads) = record_all(frames, |_, _| {});
        assert_eq!(books.len(), 1);
        assert_eq!(reads, MIN_READS as u32);
        assert_eq!(books[0].reads, MIN_READS as u32);
    }

    #[test]
    fn hovers_shorter_than_the_ocr_are_all_recorded() {
        // The reader is still busy with the first book when the others open
        // and close.
        let mut frames = Vec::new();
        for shows in [BOOK_A, IDLE, BOOK_B, IDLE] {
            frames.extend((0..2).map(|_| frame(shows, false)));
        }
        let (books, _) = record_all(frames, |_, _| std::thread::sleep(Duration::from_millis(20)));
        assert_eq!(books.len(), 2);
        assert_eq!(books[1].market, pair("Chaos Orb", "Greater Exalted Orb"));
    }

    #[test]
    fn nothing_is_captured_while_the_game_is_not_in_front() {
        let (app, fake) = test_app(crate::default_settings());
        fake.push_frame(frame(BOOK_A, false));
        fake.set_in_front(Some(false));
        let region = ScreenRegion {
            x: 0,
            y: 0,
            width: 1040,
            height: 540,
        };
        let mut live = Live::new(&app, region);
        for _ in 0..2 * FOCUS_EVERY {
            assert!(matches!(live.next().unwrap(), Shot::Away));
        }
        assert_eq!((fake.capture_count(), fake.focus_checks()), (0, 2));
        // A desktop that cannot tell.
        fake.set_in_front(None);
        assert!(matches!(live.next().unwrap(), Shot::Picture(_)));
    }

    #[test]
    fn leaving_the_game_ends_the_book_and_pauses() {
        let dir = tempfile::tempdir().unwrap();
        let shots = |shown| hovers(&[shown]).into_iter().map(Shot::Picture);
        let mut both: Vec<Shot> = shots(BOOK_A).collect();
        both.extend([Shot::Away, Shot::Away]);
        both.extend(shots(BOOK_B));
        let (books, _, seen) = record_in(dir.path(), both, |_, _| {});
        assert_eq!(books.iter().filter(|b| !b.derived).count(), 2);
        let notes = |seen: &[Status]| -> Vec<String> {
            let mut notes: Vec<_> = seen.iter().filter_map(|s| s.note.clone()).collect();
            notes.dedup();
            notes
        };
        let paused = "Paused: the game is not in front";
        let notes_seen = notes(&seen);
        let at = notes_seen.iter().position(|n| n == paused).unwrap();
        assert_eq!(notes_seen[at + 1], HOVER);
        assert_eq!(notes_seen.iter().filter(|n| *n == paused).count(), 1);

        let dir = tempfile::tempdir().unwrap();
        let one = shots(BOOK_A).chain([Shot::Away]).collect();
        let (books, _, seen) = record_in(dir.path(), one, |_, _| {});
        assert_eq!(books.iter().filter(|b| !b.derived).count(), 1);
        assert_eq!(notes(&seen).last().unwrap(), paused);
    }

    /// The panel of [`frame`].
    fn panel() -> Panel {
        let text = text(DIVINE);
        let tooltip = parse::tooltip_columns(&text.plain).unwrap().bounds();
        Panel::learn(None, &frame(BOOK_A, false), &text, tooltip).unwrap()
    }

    /// A directory with that panel already learned.
    fn panel_known() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        panel().save(dir.path()).unwrap();
        dir
    }

    #[test]
    fn movement_beside_the_tooltip_is_not_read_even_before_the_first_hover() {
        let mut frames = Vec::new();
        for x in [0, 20, 40, 60] {
            let mut f = frame(IDLE, false);
            fill_rect(&mut f, x, 300, 20, 20, 0xFFFFFFFF);
            frames.extend((0..3).map(|_| f.clone()));
        }
        frames.extend(hovers(&[BOOK_A]));
        let shots = |frames: &[ScreenshotData]| frames.iter().cloned().map(Shot::Picture).collect();
        let (books, reads, _) = record_in(panel_known().path(), shots(&frames), |_, _| {});
        assert_eq!(books.iter().filter(|b| !b.derived).count(), 1);
        assert_eq!(reads, 1 + MIN_READS as u32);
        // Without a panel nothing tells the movement from a tooltip.
        let dir = tempfile::tempdir().unwrap();
        let (_, reads, _) = record_in(dir.path(), shots(&frames), |_, _| {});
        assert_eq!(reads, 4 + MIN_READS as u32);
    }

    #[test]
    fn only_one_recorder_runs_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let record = || {
            let reader = Canned {
                reads: Mutex::new(0),
                garble: |_, _: &mut FrameText| {},
            };
            record(
                &MarketWatchSettings::default(),
                &mut Queue(Vec::new().into_iter()),
                &reader,
                dir.path(),
                &Control::default(),
                &Mutex::new(Status::default()),
                &|| {},
            )
        };
        let held = lock(dir.path()).unwrap();
        let e = record().unwrap_err();
        assert!(e.to_string().contains("already recording"), "{e:#}");
        drop(held);
        record().unwrap();
        record().unwrap();
    }

    #[test]
    fn pictures_without_the_exchange_are_not_read() {
        let mut frames = Vec::new();
        for shows in [10, 30, 50, 170, 220] {
            frames.extend((0..3).map(|_| elsewhere(shows)));
        }
        frames.extend(hovers(&[BOOK_A]));
        frames.extend((0..3).map(|_| elsewhere(10)));
        let shots = frames.into_iter().map(Shot::Picture).collect();
        let (books, reads, _) = record_in(panel_known().path(), shots, |_, _| {});
        assert_eq!(books.iter().filter(|b| !b.derived).count(), 1);
        assert_eq!(reads, MIN_READS as u32);
    }

    #[test]
    fn closing_the_exchange_ends_the_book() {
        let mut frames = hovers(&[BOOK_A]);
        frames.extend((0..3).map(|_| elsewhere(10)));
        frames.extend(hovers(&[BOOK_A]));
        let shots = frames.into_iter().map(Shot::Picture).collect();
        let (books, reads, _) = record_in(panel_known().path(), shots, |_, _| {});
        // Read again from the start, and then recognised as the same book.
        assert_eq!(books.iter().filter(|b| !b.derived).count(), 1);
        assert_eq!(reads, 2 * MIN_READS as u32);
    }

    #[test]
    fn the_first_book_teaches_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let shots = hovers(&[BOOK_A]).into_iter().map(Shot::Picture).collect();
        record_in(dir.path(), shots, |_, _| {});
        let panel = Panel::load(dir.path(), None).unwrap();
        assert!(panel.shows(&frame(BOOK_B, false)));
        assert!(!panel.shows(&elsewhere(BOOK_B)));

        let region = ScreenRegion {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        };
        assert_eq!(Panel::load(dir.path(), Some(region)), None);
        std::fs::write(dir.path().join("panel.json"), "{").unwrap();
        assert_eq!(Panel::load(dir.path(), None), None);
    }

    #[test]
    fn a_panel_that_no_longer_matches_is_overridden_after_a_while() {
        let panel = Mutex::new(Some(panel()));
        let events = |unseen| {
            let (send, events) = std::sync::mpsc::sync_channel(QUEUE);
            let shots: Vec<_> = (0..3).map(|_| Shot::Picture(elsewhere(BOOK_A))).collect();
            capture(
                &mut Queue(shots.into_iter()),
                &Control::default(),
                &Mutex::new(None),
                &panel,
                unseen,
                send,
            )
            .unwrap();
            events.iter().collect::<Vec<_>>()
        };
        assert!(events(UNSEEN).is_empty());
        assert!(matches!(events(Duration::ZERO)[..], [Event::Scene(_)]));
    }

    #[test]
    fn a_failed_read_mid_hover_does_not_save_the_book_twice() {
        // The cursor moves; the read of that picture finds no tables.
        let frames = [false, false, true, true, false, false]
            .map(|c| frame(BOOK_A, c))
            .into();
        let (books, _) = record_all(frames, |n, t| {
            if n == MIN_READS as u32 + 1 {
                *t = FrameText::default();
            }
        });
        assert_eq!(books.len(), 1);
    }

    #[test]
    fn one_misread_is_outvoted() {
        // Seen in the recording: `52 x5` read as `52 x56`.
        let misread = |n: u32, t: &mut FrameText| {
            if n == 1 {
                for w in t
                    .plain
                    .iter_mut()
                    .chain(&mut t.inverted)
                    .flat_map(|l| &mut l.words)
                {
                    if w.text == "1,638" || w.text == "1.638" {
                        w.text = "1,688".into();
                    }
                }
            }
        };
        let mut first = text(DIVINE);
        misread(1, &mut first);
        assert_eq!(parse::parse(&first).unwrap().competing[0].stock, 1_688);

        let frames = (0..6).map(|_| frame(BOOK_A, false)).collect();
        let (books, _) = record_all(frames, misread);
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].book.competing[0].stock, 1_638);
    }

    #[test]
    fn an_unclear_name_is_recorded_as_unknown() {
        let frames = (0..6).map(|_| frame(BOOK_A, false)).collect();
        let (books, _) = record_all(frames, |_, t| {
            for l in &mut t.plain {
                l.words.retain(|w| w.text != "Greater");
            }
        });
        assert_eq!(books[0].market.want.as_deref(), Some("Divine Orb"));
        assert_eq!(books[0].market.have, None);
    }

    #[test]
    fn only_a_book_with_both_names_ticks_its_market_off() {
        let frames = || (0..6).map(|_| frame(BOOK_A, false)).collect::<Vec<_>>();
        let (books, _, status) = record_with_status(frames(), |_, _| {});
        let market = WatchMarket::new("Divine Orb", "Greater Exalted Orb");
        assert_eq!(
            status.recorded,
            next::Times::from([(market, books[0].ts_ms)])
        );

        let (books, _, status) = record_with_status(frames(), |_, t| {
            for l in &mut t.plain {
                l.words.retain(|w| w.text != "Greater");
            }
        });
        assert_eq!(books.len(), 1);
        assert!(status.recorded.is_empty());
    }

    #[test]
    fn ties_and_lone_votes_decide_nothing() {
        assert_eq!(winner([("a", 1)], 1), Some("a"));
        assert_eq!(winner([("a", 1)], 3), None);
        assert_eq!(winner([("a", 1), ("b", 1)], 2), None);
        assert_eq!(winner([("a", 2), ("b", 1)], 3), Some("a"));
        assert_eq!(winner([("a", 2), ("b", 2)], 4), None);
    }

    /// Plays a directory of PNGs (sorted by name) in real time at
    /// `REPLAY_FPS` and prints what is recorded:
    /// `REPLAY_DIR=… REPLAY_FPS=10 cargo test replay_a_recording -- --ignored --nocapture`
    #[test]
    #[ignore = "needs REPLAY_DIR and the OCR models"]
    fn replay_a_recording() {
        struct Replay(Vec<PathBuf>, f64, Instant);
        impl Frames for Replay {
            fn next(&mut self) -> anyhow::Result<Shot> {
                std::thread::sleep(Duration::from_millis(INTERVAL_MS));
                let i = (self.2.elapsed().as_secs_f64() * self.1) as usize;
                match self.0.get(i) {
                    Some(p) => super::super::ocr::load_frame(p).map(Shot::Picture),
                    None => Ok(Shot::End),
                }
            }
        }
        let dir = std::env::var("REPLAY_DIR").expect("REPLAY_DIR");
        let fps = std::env::var("REPLAY_FPS")
            .expect("REPLAY_FPS")
            .parse()
            .unwrap();
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "png"))
            .collect();
        files.sort();
        let reader = super::super::ocr::OcrReader::load(1).unwrap();
        let out = tempfile::tempdir().unwrap();
        record(
            &MarketWatchSettings::default(),
            &mut Replay(files, fps, Instant::now()),
            &reader,
            out.path(),
            &Control::default(),
            &Mutex::new(Status::default()),
            &|| {},
        )
        .unwrap();
        for b in books(out.path()) {
            println!("{:?} reads={} {}", b.market, b.reads, b.book.summary());
        }
    }
}
