//! Market watch: read PoE2 currency-exchange order books off the screen.
//!
//! The player works through a list of markets. For each one the tool says
//! "open I Want X / I Have Y and hover the Market Ratio"; meanwhile it
//! captures the calibrated `market_watch.region` every `interval_ms`. When the
//! picture changes and then holds still for `settle_frames` captures, the
//! frame is OCR'd ([`ocr`]) and parsed ([`parse`]). A reading counts toward
//! the current market only when both item names are visible in the frame, so
//! a book still showing the previous market is logged but not credited. After
//! `readings_per_market` credited readings the next market is prompted.
//!
//! This feature only reads the screen. It never moves the pointer, clicks or
//! presses keys.
//!
//! Every reading is appended to `market_watch/readings.jsonl` under the config
//! directory, with the captured frame saved next to it (`frames/<ms>.png`) so
//! the parser can be re-run on real captures (`little_oil market-watch read`).

pub(crate) mod ocr;
pub(crate) mod parse;

use crate::ScreenRegion;
use crate::app::App;
use crate::screenshot::ScreenshotData;
use anyhow::{Context, bail};
use ocr::Reader;
use parking_lot::Mutex;
use parse::{Book, FrameText};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// One market to read: the item in the "I Want" slot and the one in "I Have".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct WatchMarket {
    pub want: String,
    pub have: String,
}

impl WatchMarket {
    fn new(want: &str, have: &str) -> Self {
        Self {
            want: want.into(),
            have: have.into(),
        }
    }

    pub(crate) fn prompt(&self) -> String {
        format!(
            "Open I Want: {} / I Have: {}, then hover the Market Ratio",
            self.want, self.have
        )
    }
}

/// The `market_watch` config key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct MarketWatchSettings {
    /// Screen region around the exchange panel: both item names and the
    /// Market Ratio tooltip. Set with `little_oil set-region market`.
    #[serde(default)]
    pub region: Option<ScreenRegion>,
    #[serde(default = "default_markets")]
    pub markets: Vec<WatchMarket>,
    /// Pause between captures.
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
    /// Unchanged captures needed before a frame is read.
    #[serde(default = "default_settle_frames")]
    pub settle_frames: u32,
    /// Credited readings before moving to the next market.
    #[serde(default = "default_readings_per_market")]
    pub readings_per_market: u32,
    /// Upscale factor before OCR (1–4).
    #[serde(default = "default_ocr_scale")]
    pub ocr_scale: u32,
    /// Cut-off of the inverted OCR pass (0–255).
    #[serde(default = "default_binarize_threshold")]
    pub binarize_threshold: u8,
    /// Keep the captured frame of every reading as a PNG.
    #[serde(default = "default_save_frames")]
    pub save_frames: bool,
}

/// The large-step, div-quoted markets from the big_oil market-making
/// analysis, plus divine/chaos.
fn default_markets() -> Vec<WatchMarket> {
    vec![
        WatchMarket::new("Perfect Chaos Orb", "Divine Orb"),
        WatchMarket::new("Perfect Jeweller's Orb", "Divine Orb"),
        WatchMarket::new("Perfect Exalted Orb", "Divine Orb"),
        WatchMarket::new("Omen of Whittling", "Divine Orb"),
        WatchMarket::new("Divine Orb", "Chaos Orb"),
    ]
}
fn default_interval_ms() -> u64 {
    500
}
fn default_settle_frames() -> u32 {
    2
}
fn default_readings_per_market() -> u32 {
    1
}
fn default_ocr_scale() -> u32 {
    2
}
fn default_binarize_threshold() -> u8 {
    140
}
fn default_save_frames() -> bool {
    true
}

impl Default for MarketWatchSettings {
    fn default() -> Self {
        Self {
            region: None,
            markets: default_markets(),
            interval_ms: default_interval_ms(),
            settle_frames: default_settle_frames(),
            readings_per_market: default_readings_per_market(),
            ocr_scale: default_ocr_scale(),
            binarize_threshold: default_binarize_threshold(),
            save_frames: default_save_frames(),
        }
    }
}

/// `$XDG_CONFIG_HOME/little_oil/market_watch` (readings.jsonl, frames/).
pub(crate) fn output_dir() -> anyhow::Result<PathBuf> {
    dirs::config_dir()
        .ok_or_else(|| anyhow::anyhow!("no XDG config directory — set XDG_CONFIG_HOME or HOME"))
        .map(|d| d.join("little_oil").join("market_watch"))
}

/// Requests from the UI to a running watch.
#[derive(Default)]
pub(crate) struct Control {
    pub stop: AtomicBool,
    pub skip: AtomicBool,
}

/// What a running watch reports to the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Status {
    /// Index into the market list of the market being prompted.
    pub index: usize,
    pub total: usize,
    pub market: Option<WatchMarket>,
    pub captures: u64,
    pub readings_here: u32,
    pub readings_total: u64,
    /// Summary of the last logged book.
    pub last: Option<String>,
    /// Why the last read frame was not credited, if it was not.
    pub note: Option<String>,
    pub done: bool,
}

/// One line of readings.jsonl.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Reading {
    /// Unix time in milliseconds.
    pub ts_ms: u64,
    pub market: WatchMarket,
    /// Both item names were visible in the frame.
    pub verified: bool,
    pub book: Book,
    /// Frame PNG, relative to the output directory.
    pub frame: Option<String>,
    pub ocr: FrameText,
}

/// Downsampled greyscale picture of a frame, for change detection.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fingerprint(Vec<u8>);

const FP_SIDE: usize = 32;

impl Fingerprint {
    pub(crate) fn of(frame: &ScreenshotData) -> Self {
        let mut sums = vec![0u64; FP_SIDE * FP_SIDE];
        let mut counts = vec![0u64; FP_SIDE * FP_SIDE];
        for y in 0..frame.height {
            let gy = y * FP_SIDE / frame.height.max(1);
            for x in 0..frame.width {
                let gx = x * FP_SIDE / frame.width.max(1);
                let i = (y * frame.width + x) * 4;
                let p = &frame.pixels[i..i + 3];
                let l = (299 * p[0] as u64 + 587 * p[1] as u64 + 114 * p[2] as u64) / 1000;
                sums[gy * FP_SIDE + gx] += l;
                counts[gy * FP_SIDE + gx] += 1;
            }
        }
        Self(
            sums.iter()
                .zip(&counts)
                .map(|(s, c)| (s / (*c).max(1)) as u8)
                .collect(),
        )
    }

    /// Mean absolute difference per cell is at most 2 of 255: compression
    /// noise and a blinking caret, not a new book.
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        let diff: u64 = self
            .0
            .iter()
            .zip(&other.0)
            .map(|(a, b)| a.abs_diff(*b) as u64)
            .sum();
        diff <= 2 * self.0.len() as u64
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Append one reading to `out_dir/readings.jsonl`, saving its frame first.
fn log_reading(
    out_dir: &Path,
    frame: &ScreenshotData,
    save_frame: bool,
    mut reading: Reading,
) -> anyhow::Result<()> {
    if save_frame {
        let rel = format!("frames/{}.png", reading.ts_ms);
        let path = out_dir.join(&rel);
        std::fs::create_dir_all(path.parent().expect("frames/ has a parent"))?;
        frame
            .save_png(&path)
            .with_context(|| format!("saving {}", path.display()))?;
        reading.frame = Some(rel);
    }
    let path = out_dir.join("readings.jsonl");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    writeln!(f, "{}", serde_json::to_string(&reading)?)?;
    Ok(())
}

/// The region to capture, or why the watch cannot start.
fn check_ready(cfg: &MarketWatchSettings) -> anyhow::Result<ScreenRegion> {
    let Some(region) = cfg.region else {
        bail!(
            "Market watch region not set — run: little_oil set-region market \
             (or pick \"Market order book\" in the GUI Calibrate tab)"
        );
    };
    if cfg.markets.is_empty() {
        bail!("No markets to watch — add some to market_watch.markets in the config");
    }
    Ok(region)
}

/// Run the watch until every market has its readings or `ctl.stop` is set.
/// `on_status` is called whenever the status changes.
pub(crate) fn run(
    app: &App,
    reader: &dyn Reader,
    out_dir: &Path,
    ctl: &Control,
    status: &Mutex<Status>,
    on_status: &dyn Fn(),
) -> anyhow::Result<()> {
    let cfg = app.settings.read().market_watch.clone();
    let region = check_ready(&cfg)?;
    std::fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;

    let update = |f: &dyn Fn(&mut Status)| {
        f(&mut status.lock());
        on_status();
    };
    update(&|s| {
        *s = Status {
            total: cfg.markets.len(),
            ..Status::default()
        }
    });

    // Kept across markets: after the prompt moves on, the previous market's
    // book is usually still on screen and needs no second read.
    let mut last_read: Option<Fingerprint> = None;
    for (index, market) in cfg.markets.iter().enumerate() {
        update(&|s| {
            s.index = index;
            s.market = Some(market.clone());
            s.readings_here = 0;
            s.note = None;
        });
        app.backend().notify(&market.prompt());

        let mut previous: Option<Fingerprint> = None;
        let mut still = 0u32;
        let mut credited = 0u32;
        while credited < cfg.readings_per_market {
            if ctl.stop.load(Ordering::Acquire) {
                update(&|s| s.done = true);
                return Ok(());
            }
            if ctl.skip.swap(false, Ordering::AcqRel) {
                break;
            }

            let frame = app.backend().capture_region(region)?;
            let fp = Fingerprint::of(&frame);
            still = match &previous {
                Some(p) if p.same_as(&fp) => still + 1,
                _ => 0,
            };
            previous = Some(fp.clone());
            update(&|s| s.captures += 1);

            let fresh = last_read.as_ref().is_none_or(|l| !l.same_as(&fp));
            if still >= cfg.settle_frames && fresh {
                last_read = Some(fp);
                let text = reader.read(&frame)?;
                match parse::parse(&text) {
                    Some(book) if book.has_levels() => {
                        let verified = parse::mentions(&text, &market.want)
                            && parse::mentions(&text, &market.have);
                        let summary = book.summary();
                        log_reading(
                            out_dir,
                            &frame,
                            cfg.save_frames,
                            Reading {
                                ts_ms: now_ms(),
                                market: market.clone(),
                                verified,
                                book,
                                frame: None,
                                ocr: text,
                            },
                        )?;
                        if verified {
                            credited += 1;
                        }
                        update(&|s| {
                            s.last = Some(summary.clone());
                            s.note = (!verified).then(|| {
                                format!(
                                    "Logged, but {} / {} is not visible — is the right market open?",
                                    market.want, market.have
                                )
                            });
                            if verified {
                                s.readings_here += 1;
                                s.readings_total += 1;
                            }
                        });
                    }
                    _ => update(&|s| {
                        s.note = Some("No order book in the region — hover the Market Ratio".into())
                    }),
                }
            }
            app.backend().sleep_ms(cfg.interval_ms);
        }
    }
    update(&|s| s.done = true);
    app.backend().notify("Market watch: every market read");
    Ok(())
}

/// `little_oil market-watch`: run in the terminal, printing each prompt.
pub(crate) fn run_cli(app: &App) -> anyhow::Result<()> {
    let cfg = app.settings.read().market_watch.clone();
    check_ready(&cfg)?;
    println!("Loading OCR models (the first run downloads ~12 MB)…");
    let reader = ocr::OcrReader::load(cfg.ocr_scale, cfg.binarize_threshold)?;
    let out_dir = output_dir()?;
    println!("Logging to {}", out_dir.join("readings.jsonl").display());
    let ctl = Control::default();
    let status = Mutex::new(Status::default());
    let shown = Mutex::new(Status::default());
    let print = || {
        let s = status.lock().clone();
        let mut prev = shown.lock();
        if s.market != prev.market
            && let Some(m) = &s.market
        {
            println!("\n[{}/{}] {}", s.index + 1, s.total, m.prompt());
        }
        if s.last != prev.last
            && let Some(last) = &s.last
        {
            println!("  {last}");
        }
        if s.note != prev.note
            && let Some(note) = &s.note
        {
            println!("  ! {note}");
        }
        *prev = s;
    };
    run(app, &reader, &out_dir, &ctl, &status, &print)?;
    println!("Done.");
    Ok(())
}

/// `little_oil market-watch read <png>…`: OCR and parse saved frames or
/// screenshots and print the result as JSON. For tuning the parser.
pub(crate) fn read_files(app: &App, files: &[PathBuf]) -> anyhow::Result<()> {
    let cfg = app.settings.read().market_watch.clone();
    let reader = ocr::OcrReader::load(cfg.ocr_scale, cfg.binarize_threshold)?;
    for path in files {
        let frame = ocr::load_frame(path)?;
        let text = reader.read(&frame)?;
        let book = parse::parse(&text);
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "file": path.display().to_string(),
                "book": book,
                "summary": book.as_ref().map(Book::summary),
                "ocr": text,
            }))?
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{blank_frame, fill_rect, test_app};
    use std::collections::VecDeque;

    const REGION: ScreenRegion = ScreenRegion {
        x: 100,
        y: 50,
        width: 64,
        height: 64,
    };

    /// A frame with a block painted at `x`: different `x`, different picture.
    fn frame(x: u32) -> ScreenshotData {
        let mut f = blank_frame(REGION, 0x202020FF);
        fill_rect(&mut f, x, 10, 16, 16, 0xF0E0C0FF);
        f
    }

    /// Replays canned text; sets `stop` once it runs out.
    struct FakeReader<'a> {
        texts: Mutex<VecDeque<FrameText>>,
        reads: Mutex<u32>,
        ctl: &'a Control,
    }

    impl Reader for FakeReader<'_> {
        fn read(&self, _frame: &ScreenshotData) -> anyhow::Result<FrameText> {
            *self.reads.lock() += 1;
            let mut texts = self.texts.lock();
            let t = texts.pop_front().unwrap_or_default();
            if texts.is_empty() {
                self.ctl.stop.store(true, Ordering::Release);
            }
            Ok(t)
        }
    }

    fn settings(markets: Vec<WatchMarket>) -> crate::Settings {
        let mut s = crate::default_settings();
        s.market_watch.region = Some(REGION);
        s.market_watch.markets = markets;
        s.market_watch.settle_frames = 1;
        s
    }

    fn readings(dir: &Path) -> Vec<Reading> {
        std::fs::read_to_string(dir.join("readings.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn identical_frames_match_and_a_moved_block_does_not() {
        assert!(Fingerprint::of(&frame(0)).same_as(&Fingerprint::of(&frame(0))));
        assert!(!Fingerprint::of(&frame(0)).same_as(&Fingerprint::of(&frame(40))));
    }

    #[test]
    fn a_settled_verified_book_is_logged_and_advances_to_the_next_market() {
        let (app, fake) = test_app(settings(vec![
            WatchMarket::new("Lesser Jeweller's Orb", "Artificer's Orb"),
            WatchMarket::new("Divine Orb", "Chaos Orb"),
        ]));
        // Market 1: changing, then still → one read. Market 2: the same
        // picture (not read again), then a new picture that settles.
        for x in [0, 20, 20, 20, 40, 40] {
            fake.push_frame(frame(x));
        }
        let ctl = Control::default();
        let reader = FakeReader {
            // The second book is still market 1 on screen: logged, unverified.
            texts: Mutex::new(VecDeque::from([
                parse::tests::reference_text(),
                parse::tests::reference_text(),
            ])),
            reads: Mutex::new(0),
            ctl: &ctl,
        };
        let dir = tempfile::tempdir().unwrap();
        let status = Mutex::new(Status::default());
        let changes = Mutex::new(0u32);
        run(&app, &reader, dir.path(), &ctl, &status, &|| {
            *changes.lock() += 1
        })
        .unwrap();

        assert_eq!(*reader.reads.lock(), 2, "one read per settled new picture");
        let logged = readings(dir.path());
        assert_eq!(logged.len(), 2);
        assert_eq!(logged[0].market.want, "Lesser Jeweller's Orb");
        assert!(logged[0].verified);
        assert_eq!(logged[0].book.available[0].stock, 64);
        assert!(dir.path().join(logged[0].frame.as_ref().unwrap()).exists());
        assert_eq!(logged[1].market.want, "Divine Orb");
        assert!(!logged[1].verified, "the old market was still on screen");

        let s = status.lock().clone();
        assert_eq!(s.index, 1);
        assert_eq!(s.readings_total, 1);
        assert_eq!(s.readings_here, 0);
        assert!(s.note.unwrap().contains("Divine Orb / Chaos Orb"));
        assert!(s.done);
        assert!(*changes.lock() > 0);
        // Reading the screen never sends input.
        assert!(
            fake.events().iter().all(|e| !matches!(
                e,
                crate::test_support::Ev::Move(..)
                    | crate::test_support::Ev::Button(..)
                    | crate::test_support::Ev::Key(..)
            )),
            "market watch must not move, click or type"
        );
    }

    #[test]
    fn frames_without_a_book_are_not_logged() {
        let (app, fake) = test_app(settings(vec![WatchMarket::new("A", "B")]));
        fake.push_frame(frame(0));
        let ctl = Control::default();
        let reader = FakeReader {
            texts: Mutex::new(VecDeque::from([FrameText::default()])),
            reads: Mutex::new(0),
            ctl: &ctl,
        };
        let dir = tempfile::tempdir().unwrap();
        let status = Mutex::new(Status::default());
        run(&app, &reader, dir.path(), &ctl, &status, &|| {}).unwrap();
        assert!(readings(dir.path()).is_empty());
        assert!(
            status
                .lock()
                .note
                .as_ref()
                .unwrap()
                .contains("hover the Market Ratio")
        );
    }

    #[test]
    fn skip_moves_on_without_a_reading_and_stop_ends_the_run() {
        let (app, fake) = test_app(settings(vec![
            WatchMarket::new("A", "B"),
            WatchMarket::new("C", "D"),
        ]));
        fake.push_frame(frame(0));
        let ctl = Control::default();
        ctl.skip.store(true, Ordering::Release);
        // Market 2 reads one empty frame, then the reader stops the run.
        let reader = FakeReader {
            texts: Mutex::new(VecDeque::from([FrameText::default()])),
            reads: Mutex::new(0),
            ctl: &ctl,
        };
        let dir = tempfile::tempdir().unwrap();
        let status = Mutex::new(Status::default());
        run(&app, &reader, dir.path(), &ctl, &status, &|| {}).unwrap();
        let s = status.lock().clone();
        assert_eq!(s.index, 1, "skipped to the second market");
        assert!(s.done);
    }

    #[test]
    fn a_missing_region_is_an_actionable_error() {
        let (app, _fake) = test_app(crate::default_settings());
        let ctl = Control::default();
        let reader = FakeReader {
            texts: Mutex::new(VecDeque::new()),
            reads: Mutex::new(0),
            ctl: &ctl,
        };
        let dir = tempfile::tempdir().unwrap();
        let err = run(
            &app,
            &reader,
            dir.path(),
            &ctl,
            &Mutex::new(Status::default()),
            &|| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("set-region market"));
    }

    #[test]
    fn old_configs_load_with_default_market_watch_settings() {
        let s: MarketWatchSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(s, MarketWatchSettings::default());
        assert_eq!(s.markets.len(), 5);
    }
}
