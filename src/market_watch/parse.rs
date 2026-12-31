//! Turn OCR output of the currency-exchange "Market Ratio" tooltip into an
//! order book.
//!
//! The tooltip (hover the Market Ratio in the Currency Exchange) shows two
//! tables, "Available Trades" and "Competing Trades", each with a Ratio and a
//! Stock column (here Divine Orb for Chaos Orb):
//!
//! ```text
//!      AVAILABLE TRADES
//!      Ratio      Stock
//!      1 : 27.40     50
//!      1 : 27.44     18
//!    < 1 : 27.60 15,120
//!     COMPETING TRADES
//!      Ratio      Stock
//!      1 : 27.40  2,000
//!    > 1 : 27.36 1,431,668
//! ```
//!
//! The row marked `<` or `>` totals the stock of every level past the ones
//! listed; it is parsed as a [`Level`] with `beyond` set. Older captures also
//! show a "MARKET RATIO" line above the tables.
//!
//! OCR runs twice per frame (see [`super::ocr`]): once on the plain capture,
//! which finds the headings and item names, and once on inverted, upscaled
//! crops of the Ratio and Stock columns, which reads the numbers. The table
//! geometry comes from whichever pass found the headings and is applied to
//! both; each row takes its ratio and stock from the inverted pass, falling
//! back to the plain pass when one fails to parse.
//!
//! The tooltip draws a line between the columns and a border around them, and
//! OCR reads both as glyphs (`V`, `1`, `"`). The game centres the "Stock"
//! heading and every stock number in the same column, so the heading tells
//! where the lines are and which digits cannot be part of a stock.
//!
//! A side without orders has no table. The game says "There are no available
//! trades for these two items." (or "competing") instead, in a line that the
//! other table may partly cover, or that covers that table's heading. The
//! headings are in small capitals and the sentence is not, which tells
//! "COMPETING TRADES" from "no competing trades" when OCR runs them together.

use serde::{Deserialize, Serialize};

/// One recognised word, in frame pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Word {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Word {
    pub(super) fn cx(&self) -> i32 {
        self.x + self.w / 2
    }
    pub(super) fn cy(&self) -> i32 {
        self.y + self.h / 2
    }
    pub(super) fn bottom(&self) -> i32 {
        self.y + self.h
    }
}

/// One recognised line: its text and its words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Line {
    pub text: String,
    pub words: Vec<Word>,
}

/// Both OCR passes over one frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct FrameText {
    pub plain: Vec<Line>,
    pub inverted: Vec<Line>,
}

impl FrameText {
    fn passes(&self) -> [&[Line]; 2] {
        [&self.plain, &self.inverted]
    }
}

/// One order-book level: the ratio as shown (`[left, right]`) and its stock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Level {
    pub ratio: [f64; 2],
    pub stock: u64,
    /// The `<`/`>` row: total stock past the listed levels, `ratio` being
    /// where it starts.
    pub beyond: bool,
    /// Position in its table, 0 being the best price, when OCR found the
    /// Ratio/Stock column headings to measure from. A table with no level at
    /// row 0 lost its best price to an unread row: the next level is not it.
    #[serde(default)]
    pub row: Option<u32>,
}

/// The parsed tooltip.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Book {
    pub market_ratio: Option<[f64; 2]>,
    pub available: Vec<Level>,
    pub competing: Vec<Level>,
    /// Rows whose ratio or stock could not be read in either pass, or whose
    /// ratio breaks the table's price order (a misread, see [`in_order`]).
    pub unparsed_rows: u32,
    /// The game said there are no available trades. An empty `available`
    /// without this is a table that was not read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub available_empty: bool,
    /// The game said there are no competing trades.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub competing_empty: bool,
}

impl Book {
    pub(crate) fn has_levels(&self) -> bool {
        !self.available.is_empty() || !self.competing.is_empty()
    }

    /// Whether the book says anything: a level, or that there are no orders
    /// either way.
    pub(crate) fn known(&self) -> bool {
        self.has_levels() || (self.available_empty && self.competing_empty)
    }

    /// The same orders as the game shows them with I Want and I Have swapped:
    /// the tables trade places and every ratio turns around.
    pub(crate) fn reversed(&self) -> Self {
        let turn = |[left, right]: [f64; 2]| [right, left];
        let side = |levels: &[Level]| {
            levels
                .iter()
                .map(|l| Level {
                    ratio: turn(l.ratio),
                    ..l.clone()
                })
                .collect()
        };
        Self {
            market_ratio: self.market_ratio.map(turn),
            available: side(&self.competing),
            competing: side(&self.available),
            unparsed_rows: self.unparsed_rows,
            available_empty: self.competing_empty,
            competing_empty: self.available_empty,
        }
    }

    /// `available: 1:4 ×64, 1:5 ×2 | competing: 1:1 ×699`
    pub(crate) fn summary(&self) -> String {
        let side = |levels: &[Level], empty: bool| {
            if empty && levels.is_empty() {
                return "no trades".to_string();
            }
            levels
                .iter()
                .map(|l| {
                    format!(
                        "{}{}:{} ×{}",
                        if l.beyond { "beyond " } else { "" },
                        fmt_num(l.ratio[0]),
                        fmt_num(l.ratio[1]),
                        l.stock
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "available: {} | competing: {}{}",
            side(&self.available, self.available_empty),
            side(&self.competing, self.competing_empty),
            if self.unparsed_rows > 0 {
                format!(" ({} unread rows)", self.unparsed_rows)
            } else {
                String::new()
            }
        )
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

/// Parse the tooltip, or `None` when there is neither a table nor word that
/// both sides are empty (the tooltip is closed or the region points
/// elsewhere).
pub(crate) fn parse(text: &FrameText) -> Option<Book> {
    let empty = no_trades(&text.passes());
    let mut book = Book {
        available_empty: empty.available,
        competing_empty: empty.competing,
        ..Book::default()
    };
    if empty.available && empty.competing {
        return Some(book);
    }
    let geometry = text
        .passes()
        .into_iter()
        .find_map(|lines| find_geometry(lines, empty))?;
    let tol = row_tolerance(text);

    let sections = [
        (&geometry.available, &mut book.available, true),
        (&geometry.competing, &mut book.competing, false),
    ];
    let raw: Vec<_> = sections
        .iter()
        .map(|(section, _, _)| {
            section
                .as_ref()
                .map(|s| (rows(&text.plain, s, tol), rows(&text.inverted, s, tol)))
        })
        .collect();
    let pitch = row_pitch(raw.iter().flatten().map(|(p, i)| pair_rows(p, i, tol)), tol);
    for ((section, levels, ascending), raw) in sections.into_iter().zip(&raw) {
        let (Some(section), Some((plain, inverted))) = (section, raw) else {
            continue;
        };
        let pairs = pair_rows(plain, inverted, tol);
        let last = pairs.len().saturating_sub(1);
        for (n, (p, i)) in pairs.into_iter().enumerate() {
            let ratio = agreed_ratio(i.and_then(|r| r.price), p.and_then(|r| r.price));
            let stock = agreed(i.and_then(|r| r.amount), p.and_then(|r| r.amount));
            let seen = || [p, i].into_iter().flatten();
            let cy = seen().map(|r| r.cy).min().expect("a pair has a row");
            let row = row_index(section, pitch, cy);
            match (ratio, stock) {
                (Some(ratio), Some(stock)) => levels.push(Level {
                    ratio,
                    stock,
                    // Its position marks the past-the-list row; an arrow OCR
                    // saw elsewhere is noise unless the row ends the table
                    // (a table with fewer levels, should the game show one).
                    beyond: row == Some(BEYOND_ROW) || (seen().any(|r| r.beyond_mark) && n == last),
                    row: row.and_then(|r| u32::try_from(r).ok()),
                }),
                // Stray glyphs from the background (a lone "T" or "1") are not
                // a row; a row has a ratio, or digits in both columns, in
                // some pass. A ratio whose small stock ("4") went unseen is.
                _ if ratio.is_some()
                    || (seen().any(|r| r.has_digits_left())
                        && seen().any(|r| r.has_digits_right())) =>
                {
                    book.unparsed_rows += 1
                }
                _ => {}
            }
        }
        let read = levels.len();
        *levels = in_order(without_lost_points(std::mem::take(levels)), ascending);
        book.unparsed_rows += (read - levels.len()) as u32;
    }

    if let Some((top, bottom)) = geometry.market_ratio_band {
        let (left, right) = geometry.x_range();
        book.market_ratio = [&text.inverted, &text.plain].into_iter().find_map(|lines| {
            let mut band: Vec<&Word> = words(lines)
                .filter(|w| w.cy() > top && w.cy() < bottom)
                .filter(|w| w.cx() > left && w.cx() < right)
                .collect();
            band.sort_by_key(|w| (w.cy(), w.x));
            ratio_in_words(&band.iter().map(|w| w.text.clone()).collect::<Vec<_>>())
        });
    }
    Some(book)
}

/// Row index of the past-the-list row: every capture so far shows five price
/// levels and then it, and OCR does not always see its `<`/`>` arrow.
const BEYOND_ROW: i32 = 5;

/// The y distance between table rows: the median gap between consecutive
/// rows of a table. A missed row doubles one gap, which the median rides
/// out while most rows are seen.
///
/// Stray glyphs between the rows would halve the gaps, so only rows with
/// digits in both columns count or, in a table too thin for that, in one.
fn row_pitch<'a>(
    tables: impl Iterator<Item = Vec<(Option<&'a RawRow>, Option<&'a RawRow>)>>,
    tol: i32,
) -> Option<i32> {
    let tables: Vec<_> = tables.collect();
    let gaps = |columns: usize| {
        let digits = |(p, i): &(Option<&RawRow>, Option<&RawRow>)| {
            let seen = || [p, i].into_iter().flatten();
            usize::from(seen().any(|r| r.has_digits_left()))
                + usize::from(seen().any(|r| r.has_digits_right()))
        };
        let mut gaps: Vec<i32> = tables
            .iter()
            .flat_map(|pairs| {
                let cys: Vec<i32> = pairs
                    .iter()
                    .filter(|pair| digits(pair) >= columns)
                    .filter_map(|(p, i)| p.or(*i).map(|r| r.cy))
                    .collect();
                cys.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>()
            })
            .filter(|&g| g > tol)
            .collect();
        gaps.sort_unstable();
        (gaps.len() >= 2).then_some(gaps)
    };
    let gaps = gaps(2).or_else(|| gaps(1))?;
    // With only two gaps (one per thin table), a missed row could double
    // one of them; the smaller is the row pitch.
    Some(if gaps.len() == 2 {
        gaps[0]
    } else {
        gaps[gaps.len() / 2]
    })
}

/// Which row of its table (0 = first) a row centred at `cy` is: row k sits
/// k + 1 pitches below the Ratio/Stock column headings.
fn row_index(section: &Section, pitch: Option<i32>, cy: i32) -> Option<i32> {
    let (header, pitch) = (section.header_cy?, pitch?);
    Some(((cy - header) as f64 / pitch as f64 - 1.0).round() as i32)
}

/// The value both passes read, or the one only one of them read. Passes that
/// read different values (`27.36` and `27.16`) leave the row unread: one of
/// them misread a digit, and nothing says which.
fn agreed<T: PartialEq>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => (a == b).then_some(a),
        (a, b) => a.or(b),
    }
}

/// [`agreed`] for ratios, except that OCR often drops a decimal point and
/// never adds one in the right place: when the passes differ only by a lost
/// point (`27.36` and `2736`), the dotted reading wins.
fn agreed_ratio(a: Option<[f64; 2]>, b: Option<[f64; 2]>) -> Option<[f64; 2]> {
    let lost_point = |dotted: f64, plain: f64| {
        dotted.fract() != 0.0 && plain.fract() == 0.0 && (dotted * 100.0).round() == plain
    };
    let sides_match =
        |x: [f64; 2], y: [f64; 2]| (0..2).all(|i| x[i] == y[i] || lost_point(x[i], y[i]));
    match (a, b) {
        (Some(x), Some(y)) if sides_match(x, y) => Some(x),
        (Some(x), Some(y)) if sides_match(y, x) => Some(y),
        (a, b) => agreed(a, b),
    }
}

/// `levels` without those whose price sits a hundred times off the table's
/// median because both passes lost a decimal point (`58.33` read as `5833`):
/// a whole number of three or more digits that, divided by 100, lands within
/// a factor of two of the median while the number as read is twenty times
/// off it. [`in_order`] misses these when they fall at the end of a table.
fn without_lost_points(levels: Vec<Level>) -> Vec<Level> {
    let price = |r: [f64; 2]| r[1] / r[0];
    let mut prices: Vec<f64> = levels.iter().map(|l| price(l.ratio)).collect();
    if prices.len() < 3 {
        return levels;
    }
    prices.sort_by(f64::total_cmp);
    let median = prices[prices.len() / 2];
    let near = |p: f64, f: f64| p / median < f && median / p < f;
    let lost_point = |l: &Level| {
        (0..2).any(|side| {
            let v = l.ratio[side];
            let mut fixed = l.ratio;
            fixed[side] = v / 100.0;
            v >= 100.0 && v.fract() == 0.0 && !near(price(l.ratio), 20.0) && near(price(fixed), 2.0)
        })
    };
    levels.into_iter().filter(|l| !lost_point(l)).collect()
}

/// The levels on every longest run, in table order, whose price (right side
/// per left side) never falls (`ascending`, Available Trades: the cheapest
/// offer first) or never rises (Competing Trades: the best bid first). The
/// game sorts both tables that way, so a level off the order is a misread,
/// e.g. `27.36` read as `2736` once its dot was lost. When the order cannot
/// tell which of two levels is wrong (`27.40, 2.31, 27.50`), both go.
pub(super) fn in_order(levels: Vec<Level>, ascending: bool) -> Vec<Level> {
    let key = |l: &Level| {
        let v = l.ratio[1] / l.ratio[0];
        if ascending { v } else { -v }
    };
    let n = levels.len();
    let fits = |a: usize, b: usize| key(&levels[a]) <= key(&levels[b]);
    // ends[i] / starts[i]: the longest ordered run ending / starting at i.
    let mut ends = vec![1; n];
    for i in 0..n {
        ends[i] = 1
            + (0..i)
                .filter(|&j| fits(j, i))
                .map(|j| ends[j])
                .max()
                .unwrap_or(0);
    }
    let mut starts = vec![1; n];
    for i in (0..n).rev() {
        starts[i] = 1
            + (i + 1..n)
                .filter(|&j| fits(i, j))
                .map(|j| starts[j])
                .max()
                .unwrap_or(0);
    }
    let longest = ends.iter().copied().max().unwrap_or(0);
    let on_some = |i: usize| ends[i] + starts[i] - 1 == longest;
    // On some longest run, and alone at its position in such runs: on all.
    let keep: Vec<bool> = (0..n)
        .map(|i| on_some(i) && (0..n).filter(|&j| on_some(j) && ends[j] == ends[i]).count() == 1)
        .collect();
    levels
        .into_iter()
        .zip(keep)
        .filter_map(|(l, k)| k.then_some(l))
        .collect()
}

/// The Stock column, measured from its heading: the game centres the heading
/// and every number in it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StockColumn {
    centre: i32,
    width: i32,
}

/// Band and column split of one table.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Section {
    /// Row words are centred strictly inside this box. The x bounds keep the
    /// item names beside the tooltip out of the rows.
    top: i32,
    bottom: i32,
    left: i32,
    right: i32,
    /// Words centred left of this x are ratio text, right of it stock. With a
    /// `stock` column it is on the line drawn between the columns, else
    /// between the headings that were found.
    split_x: i32,
    /// y centre of the Ratio/Stock column headings, when OCR found them here
    /// or in the other table, which has them equally far below its heading.
    header_cy: Option<i32>,
    /// Set when OCR found a "Stock" heading in either table.
    stock: Option<StockColumn>,
}

#[derive(Debug, PartialEq)]
struct Geometry {
    available: Option<Section>,
    competing: Option<Section>,
    /// y band under the "MARKET RATIO" heading, above the first table.
    market_ratio_band: Option<(i32, i32)>,
    /// Top of the tooltip: the "MARKET RATIO" heading, else the first table
    /// heading.
    top: i32,
    /// Height of a heading word.
    word_h: i32,
}

impl Geometry {
    /// Horizontal extent of the tables.
    fn x_range(&self) -> (i32, i32) {
        let sections = || self.available.iter().chain(&self.competing);
        (
            sections().map(|s| s.left).min().unwrap_or(0),
            sections().map(|s| s.right).max().unwrap_or(0),
        )
    }
}

/// Where the tooltip's tables are, in `lines`' coordinates: `x0..split` holds
/// the Ratio column, `split..x1` the Stock column, and `y0..y1` runs from the
/// top heading to the last row, padded by a word height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Columns {
    pub x0: i32,
    pub split: i32,
    pub x1: i32,
    pub y0: i32,
    pub y1: i32,
}

impl Columns {
    /// `(x0, y0, x1, y1)` around both columns.
    pub(crate) fn bounds(&self) -> (i32, i32, i32, i32) {
        (self.x0, self.y0, self.x1, self.y1)
    }
}

/// The tooltip's [`Columns`], or `None` without a table. When both sides are
/// empty, a box around the sentences that say so.
pub(crate) fn tooltip_columns(lines: &[Line]) -> Option<Columns> {
    let empty = no_trades(&[lines]);
    if empty.available && empty.competing {
        let said = || {
            let lines = lines.iter().filter(|l| is_no_trades_line(l));
            lines.flat_map(|l| &l.words)
        };
        let (x0, x1) = (said().map(|w| w.x).min()?, said().map(|w| w.x + w.w).max()?);
        let h = said().map(|w| w.h).max()?;
        return Some(Columns {
            x0,
            split: (x0 + x1) / 2,
            x1,
            y0: said().map(|w| w.y).min()? - h,
            y1: said().map(Word::bottom).max()? + h,
        });
    }
    let g = find_geometry(lines, empty)?;
    let (x0, x1) = g.x_range();
    let last = g.competing.or(g.available)?;
    Some(Columns {
        x0,
        split: last.split_x,
        x1,
        y0: g.top - g.word_h,
        y1: last.bottom + g.word_h,
    })
}

/// Whether a tooltip seems to be open although its table headings were not
/// recognised.
pub(super) fn hints_at_tooltip(text: &FrameText) -> bool {
    text.passes().into_iter().any(|lines| {
        lines.iter().any(is_no_trades_line)
            || words(lines).any(|w| is_word(w, "TRADES", 1) || is_word(w, "STOCK", 1))
    })
}

/// The sides the game says have no orders.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct NoTrades {
    available: bool,
    competing: bool,
}

/// Whether `line` holds (the end of) "There are no available trades for these
/// two items."
fn is_no_trades_line(line: &Line) -> bool {
    letters(&line.text).contains("THESETWO")
}

/// Which sides `passes` over one frame say are empty. Neither when the
/// sentence is there but nothing tells which side it is about.
fn no_trades(passes: &[&[Line]]) -> NoTrades {
    let lines = || passes.iter().copied().flatten();
    let said: Vec<&Line> = lines().filter(|l| is_no_trades_line(l)).collect();
    let says = |side: &str| {
        said.iter()
            .flat_map(|l| l.words.windows(2))
            .any(|w| letters(&w[0].text) == "NO" && is_word(&w[1], side, 2) && !in_capitals(&w[1]))
    };
    let named = NoTrades {
        available: says("AVAILABLE"),
        competing: says("COMPETING"),
    };
    if said.is_empty() || named != NoTrades::default() {
        return named;
    }
    // The side was not readable. A side with a table is not empty, so when
    // one table shows, the sentence is about the other.
    let shows = |side: &str| lines().flat_map(|l| &l.words).any(|w| is_heading(w, side));
    match (shows("AVAILABLE"), shows("COMPETING")) {
        (true, false) => NoTrades {
            available: false,
            competing: true,
        },
        (false, true) => NoTrades {
            available: true,
            competing: false,
        },
        _ => NoTrades::default(),
    }
}

/// Mostly upper case, as the game sets its table headings.
fn in_capitals(w: &Word) -> bool {
    let count = |f: fn(&char) -> bool| w.text.chars().filter(f).count();
    count(char::is_ascii_uppercase) > count(char::is_ascii_lowercase)
}

/// Whether `w` is the heading of the `side` table, not that word in the
/// no-trades sentence.
fn is_heading(w: &Word, side: &str) -> bool {
    is_word(w, side, 2) && in_capitals(w)
}

/// The words of `lines` without the no-trades sentence, but with a heading
/// that OCR ran together with it.
fn table_words(lines: &[Line]) -> impl Iterator<Item = &Word> {
    lines.iter().flat_map(|l| {
        let sentence = is_no_trades_line(l);
        l.words.iter().filter(move |w| !sentence || in_capitals(w))
    })
}

/// Stands in for a table heading that the no-trades sentence covers: a word
/// where it would be, just above the Ratio and Stock column headings.
fn covered_heading(all: &[&Word]) -> Option<Word> {
    let stock = all
        .iter()
        .filter(|w| is_word(w, "STOCK", 1))
        .min_by_key(|w| w.y)?;
    let ratio = all
        .iter()
        .filter(|w| is_word(w, "RATIO", 1))
        .filter(|w| (w.cy() - stock.cy()).abs() < stock.h && w.x + w.w < stock.x)
        .max_by_key(|w| w.x)?;
    Some(Word {
        text: String::new(),
        x: ratio.x,
        y: ratio.y.min(stock.y) - ratio.h,
        w: stock.x - ratio.x,
        h: ratio.h,
    })
}

pub(super) fn words(lines: &[Line]) -> impl Iterator<Item = &Word> {
    lines.iter().flat_map(|l| l.words.iter())
}

/// Uppercase ASCII letters only: "Avai1able," → "AVAIABLE".
fn letters(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub(super) fn is_word(w: &Word, target: &str, max_dist: usize) -> bool {
    let l = letters(&w.text);
    !l.is_empty() && levenshtein(&l, target) <= max_dist
}

/// The tables in `lines`, none for a side that is `empty`.
fn find_geometry(lines: &[Line], empty: NoTrades) -> Option<Geometry> {
    let all: Vec<&Word> = table_words(lines).collect();
    let heading = |side: &str| all.iter().copied().find(|w| is_heading(w, side));
    let covered = (empty != NoTrades::default())
        .then(|| covered_heading(&all))
        .flatten();
    let covered = |other_empty: bool| covered.as_ref().filter(|_| other_empty);
    let available = heading("AVAILABLE")
        .or(covered(empty.competing))
        .filter(|_| !empty.available);
    let competing = heading("COMPETING")
        .or(covered(empty.available))
        .filter(|_| !empty.competing);
    if available.is_none() && competing.is_none() {
        return None;
    }
    let market = all.iter().copied().find(|w| is_word(w, "MARKET", 2));

    // The "Ratio"/"Stock" column headings that sit under a table heading.
    let header_below = |anchor: &Word, target: &str| {
        all.iter()
            .copied()
            .filter(|w| w.y > anchor.y && is_word(w, target, 1))
            .min_by_key(|w| w.y)
    };
    // A section and how sure its column split is: 2 from both column
    // headings, 1 from one, 0 from the table heading alone.
    let section = |anchor: &Word, bottom: i32| {
        let stock = header_below(anchor, "STOCK").filter(|s| s.y < bottom);
        let ratio = header_below(anchor, "RATIO").filter(|r| r.y < bottom);
        let header_bottom = stock
            .into_iter()
            .chain(ratio)
            .map(Word::bottom)
            .max()
            .unwrap_or(anchor.bottom());
        let (split_x, sure) = match (ratio, stock) {
            (Some(r), Some(s)) if r.x + r.w < s.x => ((r.x + r.w + s.x) / 2, 2),
            (_, Some(s)) => (s.x - s.w / 4, 1),
            (Some(r), None) => (r.x + r.w + r.h, 1),
            // No column headings: split halfway across the anchor.
            _ => (anchor.cx(), 0),
        };
        let margin = anchor.w / 2;
        let left = ratio.map_or(anchor.x, |r| r.x.min(anchor.x)) - margin;
        let right = stock.map_or(anchor.x + anchor.w, |s| {
            (s.x + s.w).max(anchor.x + anchor.w)
        }) + margin;
        let headers: Vec<i32> = stock.into_iter().chain(ratio).map(Word::cy).collect();
        let section = Section {
            top: header_bottom,
            bottom,
            left,
            right,
            split_x,
            header_cy: (!headers.is_empty())
                .then(|| headers.iter().sum::<i32>() / headers.len() as i32),
            stock: stock.map(|s| StockColumn {
                centre: s.cx(),
                width: (s.w as f64 * 1.9).round() as i32,
            }),
        };
        (section, sure)
    };

    let mut tables = [
        available.map(|a| section(a, competing.map_or(i32::MAX, |c| c.y))),
        competing.map(|c| section(c, i32::MAX)),
    ];
    // Both tables share their columns: use the surest split and the union
    // of their extents for both.
    let flat = || tables.iter().flatten();
    let split_x = flat()
        .max_by_key(|(_, sure)| *sure)
        .map(|(s, _)| s.split_x)?;
    let left = flat().map(|(s, _)| s.left).min()?;
    let right = flat().map(|(s, _)| s.right).max()?;
    for (s, _) in tables.iter_mut().flatten() {
        (s.split_x, s.left, s.right) = (split_x, left, right);
    }

    // The last table ends at its last row: the first gap of three heading
    // heights below it ends the tooltip (the HUD under it is not rows).
    let last = competing.or(available).expect("checked above");
    let mut below: Vec<&Word> = all
        .iter()
        .copied()
        .filter(|w| w.y > last.y && w.cx() > left && w.cx() < right)
        .collect();
    below.sort_by_key(|w| w.y);
    let mut bottom = last.bottom();
    for w in below {
        if w.y > bottom + 3 * last.h {
            break;
        }
        bottom = bottom.max(w.bottom());
    }
    if let Some((s, _)) = tables.iter_mut().flatten().last() {
        s.bottom = bottom;
    }

    // Better than the split and extent above, where a Stock heading allows it.
    let stock = tables.iter().flatten().find_map(|(s, _)| s.stock);
    if let Some(StockColumn { centre, width }) = stock {
        for (s, _) in tables.iter_mut().flatten() {
            s.split_x = centre - width / 2;
            s.left = s.split_x - width * 5 / 4;
            s.right = s.split_x + width;
            s.stock = stock;
        }
    }

    // A table whose column headings were not read has them as far below its
    // own heading as the other table does.
    if let ([Some((a, _)), Some((c, _))], Some(a_word), Some(c_word)) =
        (&mut tables, available, competing)
    {
        let (a_cy, c_cy) = (a.header_cy, c.header_cy);
        for (own, own_word, other_cy, other_word) in
            [(a, a_word, c_cy, c_word), (c, c_word, a_cy, a_word)]
        {
            if let (None, Some(h)) = (own.header_cy, other_cy) {
                let header_cy = own_word.cy() + h - other_word.cy();
                own.header_cy = Some(header_cy);
                own.top = own.top.max(header_cy);
            }
        }
    }

    let first_table = available.or(competing).expect("checked above");
    let [available, competing] = tables.map(|t| t.map(|(s, _)| s));
    Some(Geometry {
        top: market.map_or(first_table.y, |m| m.y),
        word_h: first_table.h,
        available,
        competing,
        // The value sits right under its heading; a band reaching the next
        // heading found would swallow a table whose own heading OCR missed.
        market_ratio_band: market.map(|m| {
            (
                m.bottom() - m.h / 4,
                first_table.y.min(m.bottom() + 2 * m.h),
            )
        }),
    })
}

/// Rows closer than this (in y centres) are the same row: 60% of the median
/// word height across both passes.
fn row_tolerance(text: &FrameText) -> i32 {
    let mut heights: Vec<i32> = text
        .passes()
        .into_iter()
        .flat_map(words)
        .map(|w| w.h)
        .collect();
    if heights.is_empty() {
        return 1;
    }
    heights.sort_unstable();
    (heights[heights.len() / 2] * 6 / 10).max(1)
}

/// The raw text of one table row in one pass.
#[derive(Clone, Debug, PartialEq)]
struct RawRow {
    cy: i32,
    /// Words left of the column split, in reading order.
    /// A word that straddles the split is in both `ratio` and `stock`.
    ratio: Vec<String>,
    stock: String,
    /// The values, when the row's words give them safely.
    price: Option<[f64; 2]>,
    amount: Option<u64>,
    /// The ratio text carries the `<`/`>` of the past-the-list row.
    beyond_mark: bool,
}

impl RawRow {
    fn has_digits_left(&self) -> bool {
        self.ratio
            .iter()
            .any(|w| w.chars().any(|c| c.is_ascii_digit()))
    }
    fn has_digits_right(&self) -> bool {
        self.stock.chars().any(|c| c.is_ascii_digit())
    }
}

fn rows(lines: &[Line], section: &Section, tol: i32) -> Vec<RawRow> {
    let mut inside: Vec<&Word> = table_words(lines)
        .filter(|w| w.cy() > section.top && w.cy() < section.bottom)
        .filter(|w| w.cx() > section.left && w.cx() < section.right)
        // A heading recognised again inside the band (the other table's
        // headings when only one table heading was found) is not a row.
        .filter(|w| {
            !["RATIO", "STOCK", "AVAILABLE", "COMPETING", "TRADES"]
                .iter()
                .any(|t| is_word(w, t, 1))
        })
        // Nor is the line drawn between the columns: no number starts there,
        // except a stock in the millions, which fills its column.
        .filter(|w| {
            section.stock.is_none_or(|StockColumn { width, .. }| {
                let line = section.split_x - width * 12 / 100..=section.split_x + width * 4 / 100;
                !line.contains(&w.x) || (w.x >= section.split_x && w.w > width / 2)
            })
        })
        .collect();
    inside.sort_by_key(|w| (w.cy(), w.x));

    let mut out: Vec<(i32, Vec<&Word>)> = Vec::new();
    for w in inside {
        match out.last_mut() {
            Some((cy, row)) if (w.cy() - *cy).abs() <= tol => row.push(w),
            _ => out.push((w.cy(), vec![w])),
        }
    }
    out.into_iter()
        .map(|(cy, mut row)| {
            row.sort_by_key(|w| w.x);
            let side = |right: bool| {
                row.iter()
                    .filter(|w| section.straddles(w) || (w.cx() >= section.split_x) == right)
                    .map(|w| w.text.clone())
                    .collect::<Vec<_>>()
            };
            let ratio = side(false);
            let beyond_mark = has_beyond_mark(&ratio.join(" "));
            RawRow {
                cy,
                ratio,
                stock: side(true).join(" "),
                price: read_ratio(&row, section),
                amount: read_stock(&row, section),
                beyond_mark,
            }
        })
        .collect()
}

impl Section {
    fn straddles(&self, w: &Word) -> bool {
        w.x < self.split_x && w.x + w.w > self.split_x
    }
}

/// The ratio in one row's words, sorted by x.
///
/// A word that straddles the column split may hold digits of the stock
/// (`1:27.4050`), which cannot be split safely. Only one that ends just past
/// it, with the stock in a word of its own, is a ratio that reaches over the
/// drawn line.
fn read_ratio(row: &[&Word], section: &Section) -> Option<[f64; 2]> {
    let has_digit = |w: &Word| w.text.chars().any(|c| c.is_ascii_digit());
    let mut texts = Vec::new();
    for w in row {
        if section.straddles(w) {
            let end = w.x + w.w;
            let width = section.stock?.width;
            let only_reaches_over = w.cx() < section.split_x
                && end <= section.split_x + width * 15 / 100
                && row.iter().any(|q| q.x > end && has_digit(q));
            if !only_reaches_over {
                return None;
            }
        } else if w.cx() >= section.split_x {
            continue;
        }
        texts.push(w.text.clone());
    }
    // The game always shows one side as 1.
    let read = |texts: &[String]| ratio_in_words(texts).filter(|r| r.contains(&1.0));
    read(&texts).or_else(|| {
        // A speck read as a dot after the colon (`1:.44.92`).
        let colons = texts.iter().flat_map(|t| t.matches([':', ';'])).count();
        let undotted = |t: &String| t.replace(":.", ":").replace(";.", ";");
        (colons == 1)
            .then(|| texts.iter().map(undotted).collect::<Vec<_>>())
            .and_then(|texts| read(&texts))
    })
}

/// The stock in one row's words, sorted by x: digits that stand together in
/// the middle of the column. The tooltip's border, read as a `1`, is not.
fn read_stock(row: &[&Word], section: &Section) -> Option<u64> {
    let mut number: Vec<&Word> = Vec::new();
    for &w in row {
        if section.straddles(w) {
            // Without a measured column nothing tells a ratio that reaches
            // over the split from one that swallowed the stock.
            section.stock?;
            if w.cx() >= section.split_x {
                return None;
            }
        } else if w.cx() >= section.split_x {
            number.push(w);
        }
    }
    let end = |w: &Word| w.x + w.w;
    if number
        .windows(2)
        .any(|w| 2 * (w[1].x - end(w[0])) >= w[0].h)
    {
        return None;
    }
    if let Some(StockColumn { centre, width }) = section.stock {
        let left = number.first()?.x;
        let right = number.iter().map(|w| end(w)).max()?;
        let off_centre = ((left + right) as f64 / 2.0 - centre as f64).abs();
        if off_centre > width as f64 * 0.06 {
            return None;
        }
    }
    let text: String = number.iter().map(|w| w.text.as_str()).collect();
    parse_stock(&text.replace(['"', '-'], ""))
}

/// Whether ratio text carries the arrow of the past-the-list row. OCR reads
/// the arrow as `<`, `>` or a parenthesis, none of which appear in a ratio
/// otherwise, or as a 0 glued to the left number (`01: 27.60`); the game
/// never shows a leading zero.
fn has_beyond_mark(ratio: &str) -> bool {
    let left = ratio.split([':', ';']).next().unwrap_or("");
    let glued_zero = left.split_whitespace().last().is_some_and(|t| {
        let t = t.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        t.len() >= 2
            && t.starts_with(['0', 'O', 'o'])
            && t[1..].starts_with(|c: char| c.is_ascii_digit())
    });
    ratio.contains(['<', '>', '‹', '›', '«', '»', '(', ')']) || (ratio.contains(':') && glued_zero)
}

/// Match rows of the two passes by y. Every row of either pass appears once,
/// in top-to-bottom order.
fn pair_rows<'a>(
    plain: &'a [RawRow],
    inverted: &'a [RawRow],
    tol: i32,
) -> Vec<(Option<&'a RawRow>, Option<&'a RawRow>)> {
    let mut used = vec![false; inverted.len()];
    let mut out: Vec<(i32, Option<&RawRow>, Option<&RawRow>)> = Vec::new();
    for p in plain {
        let m = inverted
            .iter()
            .enumerate()
            .filter(|(i, b)| !used[*i] && (b.cy - p.cy).abs() <= tol)
            .min_by_key(|(_, b)| (b.cy - p.cy).abs())
            .map(|(i, _)| i);
        if let Some(i) = m {
            used[i] = true;
        }
        out.push((p.cy, Some(p), m.map(|i| &inverted[i])));
    }
    for (i, b) in inverted.iter().enumerate() {
        if !used[i] {
            out.push((b.cy, None, Some(b)));
        }
    }
    out.sort_by_key(|(cy, _, _)| *cy);
    out.into_iter().map(|(_, p, b)| (p, b)).collect()
}

/// The first ratio in a run of one to three adjacent words, shortest run
/// first: `["4", "1:4"]` (a stray glyph before the ratio) → `[1, 4]`, and
/// `["1:", "10"]` → `[1, 10]`. Joining everything would read `41:4`.
fn ratio_in_words(words: &[String]) -> Option<[f64; 2]> {
    (1..=3.min(words.len()))
        .find_map(|n| words.windows(n).find_map(|win| parse_ratio(&win.join(" "))))
}

/// `"1 : 4"` → `[1, 4]`, `"2.50:1"` → `[2.5, 1]`, `"< 1: 27.60"` →
/// `[1, 27.6]`.
///
/// Each side is the number token next to the colon, with digit look-alikes
/// mapped and other glyphs dropped. Text without a colon is rejected, because
/// guessing where a misread separator was is how `1 : 4` becomes 184. A
/// number must be a whole number or have exactly two decimals, as the game
/// shows them, so `27.4050` (a ratio run into its stock) and `27.4` (a
/// dropped digit) are rejected rather than misread.
///
/// The game always shows one side as 1, so when one side is missing or
/// unreadable and the other is not 1 (`": 27.57"`, its "1" lost), that side
/// is 1.
pub(crate) fn parse_ratio(s: &str) -> Option<[f64; 2]> {
    let s = s.replace([';', '：', '∶'], ":");
    let (left, right) = s.split_once(':')?;
    let right = right.trim_start_matches([':', ' ']);
    if right.contains(':') {
        return None;
    }
    let clean = |token: &str| -> String {
        token
            .chars()
            .filter_map(|c| match c {
                '0'..='9' | '.' => Some(c),
                'O' | 'o' => Some('0'),
                'l' | 'I' | '|' | '!' => Some('1'),
                _ => None,
            })
            .collect()
    };
    // The token next to the colon, skipping glyphs that clean to nothing.
    let a = left
        .split_whitespace()
        .rev()
        .map(clean)
        .find(|t| !t.is_empty());
    let b = right.split_whitespace().map(clean).find(|t| !t.is_empty());
    let num = |t: &str| -> Option<f64> {
        let (whole, frac) = t.split_once('.').unwrap_or((t, "00"));
        if whole.is_empty() || frac.len() != 2 || !frac.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        t.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)
    };
    match (a.as_deref().and_then(num), b.as_deref().and_then(num)) {
        (Some(a), Some(b)) => Some([a, b]),
        (None, Some(b)) if b != 1.0 => Some([1.0, b]),
        (Some(a), None) if a != 1.0 => Some([a, 1.0]),
        _ => None,
    }
}

/// `"699"` → 699, `"1,204"` → 1204. Rejects text with letters other than the
/// usual digit look-alikes, so a misread `"6gg"` falls back to the other pass
/// instead of becoming 6.
pub(crate) fn parse_stock(s: &str) -> Option<u64> {
    let mut digits = String::new();
    for c in s.chars() {
        match c {
            '0'..='9' => digits.push(c),
            'O' | 'o' => digits.push('0'),
            'l' | 'I' | '|' => digits.push('1'),
            ',' | ' ' | '.' | '\'' => {}
            _ => return None,
        }
    }
    // A listed level always has stock.
    digits.parse().ok().filter(|&n| n > 0)
}

/// Whether `name` (an item name, e.g. "Lesser Jeweller's Orb") appears in the
/// frame text, allowing about one OCR mistake per five letters. Long names
/// wrap ("Lesser Jeweller's" / "Orb"), so each line is also tried joined with
/// the line directly below it.
pub(crate) fn mentions(text: &FrameText, name: &str) -> bool {
    let target: Vec<char> = letters(name).chars().collect();
    if target.is_empty() {
        return false;
    }
    let budget = (target.len() / 5).max(1);
    // Item-name qualifiers: "Exalted Orb" must not match "Greater Exalted
    // Orb", while OCR noise like "dh " before a name is fine.
    let qualifiers: Vec<Vec<char>> = ["LESSER", "GREATER", "PERFECT"]
        .iter()
        .map(|w| w.chars().collect())
        .collect();
    let target_has = |word: &[char]| target.windows(word.len()).any(|w| w == word);
    let found_in = |hay: &str| {
        let chars: Vec<char> = hay.chars().collect();
        // Letters of the haystack, whether each starts and ends a word, and
        // which word it belongs to.
        let mut l: Vec<char> = Vec::new();
        let mut word_start: Vec<bool> = Vec::new();
        let mut word_end: Vec<bool> = Vec::new();
        let mut letter_word: Vec<usize> = Vec::new();
        let mut words: Vec<Vec<char>> = Vec::new();
        for (i, &c) in chars.iter().enumerate() {
            if c.is_ascii_alphabetic() {
                let prev_alpha = i > 0 && chars[i - 1].is_ascii_alphabetic();
                let next_alpha = i + 1 < chars.len() && chars[i + 1].is_ascii_alphabetic();
                let upper = c.to_ascii_uppercase();
                if !prev_alpha {
                    words.push(Vec::new());
                }
                words.last_mut().expect("a word was started").push(upper);
                l.push(upper);
                word_start.push(!prev_alpha);
                word_end.push(!next_alpha);
                letter_word.push(words.len() - 1);
            }
        }
        let not_part_of_longer_name = |start: usize, n: usize| {
            let first = letter_word[start];
            let last = letter_word[start + n - 1];
            let qualifier = |w: &[char]| {
                qualifiers
                    .iter()
                    .any(|q| levenshtein_chars(w, q) <= 1 && !target_has(q))
            };
            let before = first
                .checked_sub(1)
                .map(|i| &words[i])
                .is_some_and(|w| qualifier(w));
            let after = words.get(last + 1).is_some_and(|w| {
                qualifier(w) || (w.as_slice() == ['O', 'F'] && !target_has(&['O', 'F']))
            });
            !before && !after
        };
        // Any window of the line starting and ending on word boundaries, up
        // to `budget` letters shorter or longer than the name, within
        // `budget` edits of it.
        (target.len().saturating_sub(budget)..=target.len() + budget)
            .filter(|&n| n > 0 && n <= l.len())
            .any(|n| {
                (0..=l.len() - n).any(|start| {
                    word_start[start]
                        && word_end[start + n - 1]
                        && not_part_of_longer_name(start, n)
                        && levenshtein_chars(&l[start..start + n], &target) <= budget
                })
            })
    };
    text.passes().into_iter().any(|lines| {
        lines.iter().any(|a| {
            found_in(&a.text)
                || lines.iter().filter(|b| wraps_into(a, b)).any(|b| {
                    let joined = format!("{} {}", a.text, b.text);
                    found_in(&joined)
                        || lines
                            .iter()
                            .filter(|c| wraps_into(b, c))
                            .any(|c| found_in(&format!("{} {}", joined, c.text)))
                })
        })
    })
}

/// `b` starts within two line heights below `a` and overlaps it horizontally.
fn wraps_into(a: &Line, b: &Line) -> bool {
    let bounds = |l: &Line| {
        let x0 = l.words.iter().map(|w| w.x).min()?;
        let x1 = l.words.iter().map(|w| w.x + w.w).max()?;
        let y = l.words.iter().map(|w| w.y).min()?;
        let h = l.words.iter().map(|w| w.h).max()?;
        Some((x0, x1, y, h))
    };
    let (Some((ax0, ax1, ay, ah)), Some((bx0, bx1, by, _))) = (bounds(a), bounds(b)) else {
        return false;
    };
    by > ay && by - ay <= 2 * ah && bx0 < ax1 && ax0 < bx1
}

pub(super) fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    levenshtein_chars(&a, &b)
}

fn levenshtein_chars(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn w(text: &str, x: i32, y: i32, wd: i32) -> Word {
        Word {
            text: text.into(),
            x,
            y,
            w: wd,
            h: 14,
        }
    }

    fn line(ws: Vec<Word>) -> Line {
        Line {
            text: ws
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            words: ws,
        }
    }

    /// The reference tooltip (Lesser Jeweller's Orb for Artificer's Orb) as the
    /// two OCR passes saw it: the plain pass reads headings and stock but turns
    /// most colons into 8s; the inverted pass reads the ratios but mangles
    /// the headings and one stock value.
    pub(crate) fn reference_text() -> FrameText {
        FrameText {
            plain: vec![
                line(vec![w("Lesser", 10, 50, 50), w("lewellep", 64, 50, 70)]),
                line(vec![w("Orb", 30, 64, 30)]),
                line(vec![w("Artificer's", 330, 55, 80), w("Orh", 414, 55, 30)]),
                line(vec![w("MARKET", 190, 10, 60), w("RATIO", 255, 10, 50)]),
                line(vec![w("184", 220, 28, 30)]),
                line(vec![w("AVAILABLE", 160, 50, 80), w("TRADES", 245, 50, 60)]),
                line(vec![w("Ratio", 170, 68, 40), w("Stock", 245, 68, 45)]),
                line(vec![w("184", 175, 84, 28), w("64", 260, 84, 18)]),
                line(vec![w("185", 175, 100, 28), w("2", 263, 100, 9)]),
                line(vec![
                    w("1:", 172, 116, 14),
                    w("10", 188, 116, 16),
                    w("1", 263, 116, 8),
                ]),
                line(vec![
                    w("COMPETING", 155, 170, 90),
                    w("TRADES", 250, 170, 60),
                ]),
                line(vec![w("Ratio", 170, 188, 40), w("Stock", 245, 188, 45)]),
                line(vec![w("181", 178, 204, 28), w("699", 255, 204, 28)]),
                line(vec![w("281", 178, 220, 28), w("14", 259, 220, 18)]),
                line(vec![
                    w("2.50", 165, 236, 30),
                    w("81", 197, 236, 18),
                    w("2", 263, 236, 9),
                ]),
                line(vec![
                    w(".3", 172, 252, 12),
                    w("81", 186, 252, 18),
                    w("1", 263, 252, 8),
                ]),
            ],
            inverted: vec![
                line(vec![w("S", 200, 10, 10)]),
                line(vec![w("1:4", 220, 28, 30)]),
                line(vec![w("LE", 175, 50, 20)]),
                line(vec![w("ROtiO", 170, 68, 40)]),
                line(vec![
                    w("1:", 175, 84, 14),
                    w("4", 191, 84, 10),
                    w("64", 260, 84, 18),
                ]),
                line(vec![w("1::", 175, 100, 18), w("5", 195, 100, 10)]),
                line(vec![w("?1:10", 170, 116, 36)]),
                line(vec![w("EINGN", 160, 170, 60)]),
                line(vec![w("1:1", 178, 204, 24), w("6gg", 255, 204, 28)]),
                line(vec![w("2:1", 178, 220, 24), w("14", 259, 220, 18)]),
                line(vec![w("2.50:1", 165, 236, 46)]),
                line(vec![w("3:1", 178, 252, 24)]),
            ],
        }
    }

    #[test]
    fn the_reference_tooltip_parses_into_both_tables() {
        let book = parse(&reference_text()).expect("headings are visible");
        let lv = |a: f64, b: f64, stock: u64, row: u32| Level {
            ratio: [a, b],
            stock,
            beyond: false,
            row: Some(row),
        };
        assert_eq!(book.market_ratio, Some([1.0, 4.0]));
        assert_eq!(
            book.available,
            vec![lv(1.0, 4.0, 64, 0), lv(1.0, 5.0, 2, 1), lv(1.0, 10.0, 1, 2)]
        );
        assert_eq!(
            book.competing,
            vec![
                lv(1.0, 1.0, 699, 0),
                lv(2.0, 1.0, 14, 1),
                lv(2.5, 1.0, 2, 2),
                lv(3.0, 1.0, 1, 3)
            ]
        );
        assert_eq!(book.unparsed_rows, 0);
        assert_eq!(
            book.summary(),
            "available: 1:4 ×64, 1:5 ×2, 1:10 ×1 | competing: 1:1 ×699, 2:1 ×14, 2.5:1 ×2, 3:1 ×1"
        );
    }

    #[test]
    fn a_row_unreadable_in_both_passes_is_counted_not_guessed() {
        let mut text = reference_text();
        // Drop the inverted "3:1" so only the plain ".3 81" is left.
        text.inverted.retain(|l| l.text != "3:1");
        let book = parse(&text).unwrap();
        assert_eq!(book.competing.len(), 3);
        assert_eq!(book.unparsed_rows, 1);
    }

    #[test]
    fn a_ratio_whose_stock_went_unseen_is_counted() {
        let mut text = reference_text();
        // A one-digit stock ("2") missed by OCR: the row still has a ratio.
        let row = text
            .plain
            .iter_mut()
            .find(|l| l.words[0].text == "185")
            .unwrap();
        row.words.retain(|w| w.text != "2");
        let book = parse(&text).unwrap();
        assert_eq!(book.available.len(), 2);
        assert_eq!(book.available[1].row, Some(2));
        assert_eq!(book.unparsed_rows, 1);
    }

    #[test]
    fn no_headings_means_no_book() {
        let text = FrameText {
            plain: vec![line(vec![w("Lesser", 10, 50, 50)])],
            inverted: vec![],
        };
        assert_eq!(parse(&text), None);
        assert_eq!(parse(&FrameText::default()), None);
    }

    #[test]
    fn stray_glyphs_neither_join_a_ratio_nor_count_as_rows() {
        let mut text = reference_text();
        // The balance-scale icon read as "4" right before the market ratio,
        // and lone background glyphs inside both tables.
        text.inverted[1] = line(vec![w("4", 205, 28, 10), w("1:4", 220, 28, 30)]);
        text.inverted.push(line(vec![w("T", 180, 140, 8)]));
        text.plain.push(line(vec![w("1", 263, 268, 8)]));
        let book = parse(&text).unwrap();
        assert_eq!(book.market_ratio, Some([1.0, 4.0]));
        assert_eq!(book.available.len(), 3);
        assert_eq!(book.competing.len(), 4);
        assert_eq!(book.unparsed_rows, 0);
    }

    #[test]
    fn ratio_words_are_tried_shortest_run_first() {
        let v = |ws: &[&str]| ws.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(ratio_in_words(&v(&["4", "1:4"])), Some([1.0, 4.0]));
        assert_eq!(ratio_in_words(&v(&["1:", "10"])), Some([1.0, 10.0]));
        assert_eq!(ratio_in_words(&v(&["1", ":", "4"])), Some([1.0, 4.0]));
        assert_eq!(ratio_in_words(&v(&["<", "1:", "27.60"])), Some([1.0, 27.6]));
        assert_eq!(ratio_in_words(&v(&["184"])), None);
        assert_eq!(ratio_in_words(&[]), None);
    }

    #[test]
    fn ratios_need_a_colon() {
        assert_eq!(parse_ratio("1 : 4"), Some([1.0, 4.0]));
        assert_eq!(parse_ratio("?1:10"), Some([1.0, 10.0]));
        assert_eq!(parse_ratio("1:: 5"), Some([1.0, 5.0]));
        assert_eq!(parse_ratio("2.50:1"), Some([2.5, 1.0]));
        assert_eq!(parse_ratio("\"1:1"), Some([1.0, 1.0]));
        assert_eq!(parse_ratio("2;1"), Some([2.0, 1.0]));
        assert_eq!(parse_ratio("184"), None);
        assert_eq!(parse_ratio("2.50 81"), None);
        assert_eq!(parse_ratio("0:1"), None);
        assert_eq!(parse_ratio("1:2:3"), None);
        assert_eq!(parse_ratio(""), None);
    }

    #[test]
    fn ratios_read_the_tokens_beside_the_colon() {
        assert_eq!(parse_ratio("< 1: 27.60"), Some([1.0, 27.6]));
        assert_eq!(parse_ratio("1 1: 27.36"), Some([1.0, 27.36]));
        assert_eq!(parse_ratio("|: 27.50"), Some([1.0, 27.5]));
        assert_eq!(parse_ratio("1-: 27.60"), Some([1.0, 27.6]));
        assert_eq!(parse_ratio("1 : 27.4O"), Some([1.0, 27.4]));
    }

    #[test]
    fn ratio_numbers_need_none_or_two_decimals() {
        // A ratio run into its stock, a dropped digit, a stray dot.
        assert_eq!(parse_ratio("1:27.4050"), None);
        assert_eq!(parse_ratio("1:27.402,000"), None);
        assert_eq!(parse_ratio("1:27.4"), None);
        assert_eq!(parse_ratio("1:.27.40"), None);
        // ".50 : 1" lost the "2" of 2.50; it must not become 50 : 1.
        assert_eq!(parse_ratio(".50 : 1"), None);
    }

    #[test]
    fn a_lost_side_is_one_only_when_the_other_side_is_not() {
        assert_eq!(parse_ratio(": 27.57"), Some([1.0, 27.57]));
        assert_eq!(parse_ratio("2.50 :"), Some([2.5, 1.0]));
        assert_eq!(parse_ratio("1.:27.44"), Some([1.0, 27.44]));
        // "x : 1" with x lost could be anything.
        assert_eq!(parse_ratio(": 1"), None);
        assert_eq!(parse_ratio("1 :"), None);
        assert_eq!(parse_ratio(":"), None);
    }

    #[test]
    fn words_beside_the_tooltip_are_not_rows() {
        let mut text = reference_text();
        // An item name level with the first available row, left of the table.
        text.plain
            .push(line(vec![w("Divine", 10, 84, 50), w("Orb", 64, 84, 30)]));
        let book = parse(&text).unwrap();
        assert_eq!(
            book.available[0],
            Level {
                ratio: [1.0, 4.0],
                stock: 64,
                beyond: false,
                row: Some(0),
            }
        );
        assert_eq!(book.unparsed_rows, 0);
    }

    #[test]
    fn a_word_spanning_both_columns_gives_that_pass_no_values() {
        let mut text = reference_text();
        // The inverted pass ran "1:4" into its stock; the plain pass's "184"
        // has no colon, so the row is unreadable rather than 1:464.
        text.inverted[4] = line(vec![w("1:464", 175, 84, 100)]);
        let book = parse(&text).unwrap();
        assert_eq!(book.available.len(), 2);
        assert_eq!(book.available[0].ratio, [1.0, 5.0]);
        assert_eq!(book.unparsed_rows, 1);
    }

    #[test]
    fn the_arrow_row_is_the_stock_past_the_list() {
        let mut text = reference_text();
        text.inverted
            .push(line(vec![w("<", 160, 132, 8), w("1:10", 175, 132, 30)]));
        text.plain.push(line(vec![
            w("1:10", 175, 132, 30),
            w("15,120", 250, 132, 40),
        ]));
        let book = parse(&text).unwrap();
        assert_eq!(
            book.available.last(),
            Some(&Level {
                ratio: [1.0, 10.0],
                stock: 15120,
                beyond: true,
                row: Some(3),
            })
        );
        assert!(book.available[..3].iter().all(|l| !l.beyond));
        assert!(book.summary().contains("1:10 ×1, beyond 1:10 ×15120 |"));
    }

    #[test]
    fn passes_that_disagree_leave_the_value_unread() {
        assert_eq!(agreed(Some(1177), Some(1177)), Some(1177));
        assert_eq!(agreed(Some(684), None), Some(684));
        assert_eq!(agreed(None, Some(684)), Some(684));
        assert_eq!(agreed(Some(684), Some(664)), None);
        let r = |b: f64| Some([1.0, b]);
        assert_eq!(agreed_ratio(r(27.36), r(27.16)), None);
        // A lost decimal point is the one disagreement with a known answer.
        assert_eq!(agreed_ratio(r(27.36), r(2736.0)), r(27.36));
        assert_eq!(agreed_ratio(r(2736.0), r(27.36)), r(27.36));
        assert_eq!(agreed_ratio(r(27.36), r(273.0)), None);
        assert_eq!(
            agreed_ratio(Some([2.5, 1.0]), Some([250.0, 1.0])),
            Some([2.5, 1.0])
        );
    }

    #[test]
    fn the_market_ratio_is_not_taken_from_a_table_row() {
        let mut text = reference_text();
        // OCR missed both the AVAILABLE heading and the market ratio value:
        // the first row under the heading ("1: 4") is not the market ratio.
        text.plain.retain(|l| !l.text.starts_with("AVAILABLE"));
        text.inverted.retain(|l| l.text != "1:4");
        assert_eq!(parse(&text).unwrap().market_ratio, None);
    }

    #[test]
    fn a_level_off_the_price_order_is_a_misread() {
        let lv = |b: f64| Level {
            ratio: [1.0, b],
            stock: 1,
            beyond: false,
            row: None,
        };
        let rights = |ls: &[Level]| ls.iter().map(|l| l.ratio[1]).collect::<Vec<_>>();
        // "1 : 27.36" read as 2736 among the competing bids.
        let competing = vec![lv(27.40), lv(27.38), lv(2736.0), lv(27.36), lv(27.36)];
        assert_eq!(
            rights(&in_order(competing, false)),
            [27.40, 27.38, 27.36, 27.36]
        );
        // Either 27.40 or 2.31 is wrong; the order cannot say which.
        let available = vec![lv(27.40), lv(2.31), lv(27.50), lv(27.60), lv(27.60)];
        assert_eq!(rights(&in_order(available, true)), [27.50, 27.60, 27.60]);
        // "2.50 : 1" is a lower price than "1 : 1": in order for bids.
        let bids = vec![
            Level {
                ratio: [1.0, 1.0],
                ..lv(1.0)
            },
            Level {
                ratio: [2.5, 1.0],
                ..lv(1.0)
            },
        ];
        assert_eq!(in_order(bids.clone(), false), bids);
        assert_eq!(in_order(vec![], true), vec![]);
    }

    /// What a tooltip shows: five `1 : price` levels and the past-the-list
    /// row (at the fifth level's price) for each table.
    fn truth(available: [(f64, u64); 6], competing: [(f64, u64); 6]) -> (Vec<Level>, Vec<Level>) {
        truth_as(|b| [1.0, b], available, competing)
    }

    /// [`truth`] with each table's numbers placed by `ratio` (`|a| [a, 1.0]`
    /// for `7.75 : 1` tables).
    fn truth_as(
        ratio: fn(f64) -> [f64; 2],
        available: [(f64, u64); 6],
        competing: [(f64, u64); 6],
    ) -> (Vec<Level>, Vec<Level>) {
        let table = |rows: [(f64, u64); 6]| {
            rows.iter()
                .enumerate()
                .map(|(i, &(b, stock))| Level {
                    ratio: ratio(b),
                    stock,
                    beyond: i == 5,
                    row: Some(i as u32),
                })
                .collect()
        };
        (table(available), table(competing))
    }

    /// Divine Orb for Chaos Orb, the user's 2453×1439 capture.
    fn divine_chaos_truth() -> (Vec<Level>, Vec<Level>) {
        truth(
            [
                (27.40, 50),
                (27.44, 18),
                (27.50, 66),
                (27.57, 56),
                (27.60, 25),
                (27.60, 15_120),
            ],
            [
                (27.40, 2_000),
                (27.38, 1_533),
                (27.37, 1_177),
                (27.36, 903),
                (27.36, 684),
                (27.36, 1_431_668),
            ],
        )
    }

    fn fixture(json: &str) -> Book {
        parse(&serde_json::from_str(json).unwrap()).expect("headings are visible")
    }

    /// Every level read is exact (`beyond` included), every row is either
    /// read or counted unread, and at least `min_read` of the 12 are read.
    fn reads_without_misreads(
        book: &Book,
        (available, competing): (Vec<Level>, Vec<Level>),
        min_read: usize,
    ) {
        for (got, truth) in [(&book.available, &available), (&book.competing, &competing)] {
            for level in got {
                assert!(truth.contains(level), "misread {level:?}");
            }
        }
        let read = book.available.len() + book.competing.len();
        assert_eq!(read + book.unparsed_rows as usize, 12);
        assert!(read >= min_read, "read only {read} of 12");
    }

    #[test]
    fn real_captures_of_exalt_markets_misread_nothing() {
        // Panel-region crops of three more captures at other resolutions,
        // with whole-number ratios ("1 : 30") and names wrapping onto two
        // lines.
        let greater_chaos = truth(
            [
                (30.0, 196),
                (30.42, 24),
                (30.67, 3),
                (30.75, 4),
                (30.86, 7),
                (30.86, 684),
            ],
            [
                (29.20, 5_840),
                (29.0, 4_669),
                (28.50, 6_213),
                (28.0, 37_212),
                (27.50, 11_825),
                (27.50, 71_292),
            ],
        );
        let perfect_transmutation = truth(
            [
                (18.0, 2),
                (20.0, 43),
                (22.0, 65),
                (22.50, 14),
                (22.80, 5),
                (22.80, 210),
            ],
            [
                (17.0, 102),
                (16.0, 8_240),
                (15.50, 2_280),
                (15.25, 2_928),
                (15.0, 15),
                (15.0, 474),
            ],
        );
        let perfect_augmentation = || {
            truth(
                [
                    (56.0, 22),
                    (57.0, 21),
                    (57.33, 3),
                    (58.0, 58),
                    (58.33, 3),
                    (58.33, 536),
                ],
                [
                    (55.0, 2_255),
                    (54.0, 62_856),
                    (53.0, 265),
                    (50.0, 3_150),
                    (45.0, 270),
                    (45.0, 19_876),
                ],
            )
        };
        let cases = [
            (
                include_str!("testdata/greater_chaos_exalted_region.json"),
                greater_chaos,
                11,
            ),
            (
                include_str!("testdata/perfect_transmutation_exalted_region.json"),
                perfect_transmutation,
                11,
            ),
            (
                include_str!("testdata/perfect_augmentation_exalted_region.json"),
                perfect_augmentation(),
                10,
            ),
            // Full screen; OCR misses the arrow of the past-the-list row, so
            // only its position marks it.
            (
                include_str!("testdata/perfect_augmentation_exalted_fullscreen.json"),
                perfect_augmentation(),
                9,
            ),
        ];
        for (json, truth, min_read) in cases {
            reads_without_misreads(&fixture(json), truth, min_read);
        }
    }

    #[test]
    fn frames_of_a_screen_recording_misread_nothing() {
        // 1478×984 frames of a recording, panel-region crops unless noted.
        // The cursor sits on the Available "Stock" heading in every one.
        let perfect_augmentation = || {
            truth(
                [
                    (55.0, 115),
                    (55.75, 8),
                    (56.0, 45),
                    (58.0, 113),
                    (58.33, 3),
                    (58.33, 500),
                ],
                [
                    (54.0, 5_616),
                    (53.0, 795),
                    (50.0, 3_150),
                    (45.0, 270),
                    (44.0, 440),
                    (44.0, 19_417),
                ],
            )
        };
        let chaos = truth(
            [
                (1.60, 10),
                (1.64, 11),
                (1.66, 146),
                (1.75, 1_000),
                (1.75, 500),
                (1.75, 9_490),
            ],
            [
                (1.53, 153),
                (1.50, 314),
                (1.50, 7_203),
                (1.50, 769),
                (1.50, 520),
                (1.50, 12_649),
            ],
        );
        // Shown as "7.75 : 1": the wanted item is the cheaper one.
        let exalted = truth_as(
            |a| [a, 1.0],
            [
                (7.75, 31),
                (7.67, 23),
                (7.60, 38),
                (7.0, 35),
                (5.20, 2_522),
                (5.20, 1_278),
            ],
            [
                (8.0, 174),
                (8.50, 4),
                (8.70, 10),
                (8.80, 35),
                (9.0, 2_052),
                (9.0, 5_446),
            ],
        );
        let divine = truth(
            [
                (42.0, 1),
                (48.50, 8),
                (49.0, 10),
                (50.0, 31),
                (52.0, 5),
                (52.0, 27),
            ],
            [
                (39.0, 1_638),
                (36.0, 216),
                (35.0, 700),
                (34.50, 552),
                (34.0, 680),
                (34.0, 11_264),
            ],
        );
        let cases = [
            // "58.33" read as "5833" by both passes on rows 4 and 5.
            (
                include_str!("testdata/video_perfect_augmentation_exalted_region.json"),
                perfect_augmentation(),
                10,
            ),
            // Full frame: an arrow-like glyph on competing row 3, which is
            // not the past-the-list row.
            (
                include_str!("testdata/video_perfect_augmentation_exalted_fullscreen.json"),
                perfect_augmentation(),
                8,
            ),
            (
                include_str!("testdata/video_chaos_greater_exalted_region.json"),
                chaos,
                11,
            ),
            (
                include_str!("testdata/video_exalted_greater_exalted_region.json"),
                exalted,
                10,
            ),
            (
                include_str!("testdata/video_divine_greater_exalted_region.json"),
                divine,
                12,
            ),
        ];
        for (json, truth, min_read) in cases {
            reads_without_misreads(&fixture(json), truth, min_read);
        }
    }

    #[test]
    fn rows_beside_the_tooltip_lines_are_read_and_misread_nothing() {
        // Frames recorded with the default region. The drawn line and the
        // border were read as glyphs beside the numbers, which used to turn a
        // stock of 1 into 11 and hide the best prices.
        let atalui = truth(
            [
                (725.0, 1),
                (731.0, 1),
                (732.0, 1),
                (738.0, 1),
                (740.0, 1),
                (740.0, 12),
            ],
            [
                (672.0, 672),
                (671.0, 671),
                (670.0, 670),
                (662.0, 662),
                (661.0, 661),
                (661.0, 6_007),
            ],
        );
        // The Competing table's column headings were not read.
        let echoes = truth(
            [
                (44.80, 5),
                (44.92, 12),
                (45.0, 124),
                (45.12, 16),
                (45.25, 12),
                (45.25, 1_195),
            ],
            [
                (44.67, 134),
                (44.50, 534),
                (44.0, 484),
                (43.50, 5_229),
                (43.0, 22_274),
                (43.0, 51_949),
            ],
        );
        let echoes_later = truth(
            [
                (44.92, 12),
                (45.0, 122),
                (45.12, 16),
                (45.25, 12),
                (46.0, 169),
                (46.0, 1_026),
            ],
            [
                (44.50, 445),
                (44.0, 396),
                (43.50, 5_229),
                (43.0, 22_274),
                (42.50, 425),
                (42.50, 51_524),
            ],
        );
        let cases = [
            (include_str!("testdata/atalui_chaos_region.json"), atalui, 9),
            (
                include_str!("testdata/echoes_chaos_region.json"),
                echoes,
                10,
            ),
            (
                include_str!("testdata/echoes_chaos_later_region.json"),
                echoes_later,
                11,
            ),
        ];
        for (json, truth, min_read) in cases {
            reads_without_misreads(&fixture(json), truth, min_read);
        }
    }

    #[test]
    fn a_lost_decimal_point_is_dropped_even_in_price_order() {
        let lv = |b: f64| Level {
            ratio: [1.0, b],
            stock: 1,
            beyond: false,
            row: None,
        };
        let rights = |ls: &[Level]| ls.iter().map(|l| l.ratio[1]).collect::<Vec<_>>();
        let levels = vec![lv(55.0), lv(56.0), lv(58.0), lv(5833.0), lv(5833.0)];
        assert_eq!(rights(&without_lost_points(levels)), [55.0, 56.0, 58.0]);
        let inverted = vec![
            Level {
                ratio: [775.0, 1.0],
                ..lv(1.0)
            },
            Level {
                ratio: [7.67, 1.0],
                ..lv(1.0)
            },
            Level {
                ratio: [7.6, 1.0],
                ..lv(1.0)
            },
        ];
        assert_eq!(without_lost_points(inverted.clone()), inverted[1..]);
        // A wide but real table keeps its levels.
        let wide = vec![lv(1.0), lv(20.0), lv(150.0), lv(300.0)];
        assert_eq!(without_lost_points(wide.clone()), wide);
    }

    #[test]
    fn a_real_capture_of_the_exchange_panel_reads_exactly() {
        // OCR output of a 986×540 region around the I Want / I Have boxes
        // and the tooltip, as `set-region market` would capture it.
        let book = fixture(include_str!("testdata/divine_chaos_region.json"));
        let (available, competing) = divine_chaos_truth();
        assert_eq!(book.available, available);
        assert_eq!(book.competing, competing);
        assert_eq!(book.unparsed_rows, 0);
        assert_eq!(book.market_ratio, None);
    }

    #[test]
    fn a_real_full_screen_capture_loses_rows_but_misreads_none() {
        // The whole 2453×1439 screen, HUD and all: OCR is worse at this size,
        // and the rows it garbles must be counted, not guessed.
        let book = fixture(include_str!("testdata/divine_chaos_fullscreen.json"));
        reads_without_misreads(&book, divine_chaos_truth(), 9);
    }

    #[test]
    fn the_arrow_is_recognised_however_ocr_reads_it() {
        for marked in [
            "< 1: 27.60",
            ">1:27.36",
            ") 1: 27.36",
            "( 1: 27.60",
            "01: 27.60",
            "O1:27.60",
        ] {
            assert!(has_beyond_mark(marked), "{marked}");
        }
        for plain in [
            "1: 27.60",
            "1 1: 27.36",
            "\"1:1",
            "2.50 : 1",
            "10 : 1",
            "0.50 : 1",
            "01",
        ] {
            assert!(!has_beyond_mark(plain), "{plain}");
        }
    }

    #[test]
    fn the_columns_span_the_tables_and_skip_the_item_names() {
        let c = tooltip_columns(&reference_text().plain).unwrap();
        // MARKET RATIO at y=10, last row bottom at 266, padded by 14.
        assert_eq!((c.y0, c.y1), (-4, 280));
        // The Stock heading (45 wide, centred at 267) makes its column 86
        // wide, from the drawn line at 224. "Lesser" (x=10) and "Artificer's"
        // (x=330) fall outside.
        assert_eq!((c.x0, c.split, c.x1), (117, 224, 310));
        assert_eq!(tooltip_columns(&[]), None);
    }

    #[test]
    fn a_glyph_of_the_drawn_line_is_not_part_of_the_stock() {
        let mut text = reference_text();
        for lines in [&mut text.plain, &mut text.inverted] {
            lines.push(line(vec![w("V", 220, 84, 8)]));
        }
        assert_eq!(parse(&text), parse(&reference_text()));
    }

    #[test]
    fn a_stock_that_fills_its_column_is_not_the_drawn_line() {
        let mut text = reference_text();
        for lines in [&mut text.plain, &mut text.inverted] {
            for l in lines {
                for word in l.words.iter_mut().filter(|w| w.text == "64") {
                    *word = w("1,431,668", 225, 84, 84);
                }
            }
        }
        let book = parse(&text).unwrap();
        assert_eq!(book.available[0], level([1.0, 4.0], 1_431_668, 0));
    }

    #[test]
    fn a_glyph_of_the_border_does_not_join_the_stock() {
        let mut text = reference_text();
        // The second row's "2", then the border: not 21.
        text.plain.push(line(vec![w("1", 300, 100, 6)]));
        let book = parse(&text).unwrap();
        assert_eq!(book.available.len(), 2);
        assert_eq!(book.available[1].row, Some(2));
        assert_eq!(book.unparsed_rows, 1);
    }

    #[test]
    fn a_stock_off_the_centre_of_its_column_is_unread() {
        let mut text = reference_text();
        // The second row's "2" went unseen and only the border is left: not 1.
        for l in &mut text.plain {
            l.words.retain(|w| w.text != "2" || w.y != 100);
        }
        text.plain.push(line(vec![w("1", 300, 100, 6)]));
        let book = parse(&text).unwrap();
        assert_eq!(book.available.len(), 2);
        assert_eq!(book.unparsed_rows, 1);
    }

    #[test]
    fn a_ratio_reaching_just_past_the_line_is_read() {
        let mut text = reference_text();
        // The line is at 224 and the stock "64" stands alone at 260.
        text.inverted[4] = line(vec![w("1:4", 175, 84, 55), w("64", 260, 84, 18)]);
        assert_eq!(parse(&text), parse(&reference_text()));
        // Without a stock of its own, the word may have swallowed it.
        for lines in [&mut text.plain, &mut text.inverted] {
            for l in lines {
                l.words.retain(|w| w.text != "64");
            }
        }
        assert_eq!(parse(&text).unwrap().available[0].ratio, [1.0, 5.0]);
    }

    #[test]
    fn a_dot_after_the_colon_is_a_speck() {
        let mut text = reference_text();
        for (lines, old) in [(&mut text.plain, "10"), (&mut text.inverted, "?1:10")] {
            for l in lines.iter_mut().filter(|l| l.words[0].y == 116) {
                for w in l.words.iter_mut().filter(|w| w.text == old) {
                    w.text = if old == "10" { "?" } else { "1:.44.92" }.into();
                }
            }
        }
        let book = parse(&text).unwrap();
        assert_eq!(book.available[2], level([1.0, 44.92], 1, 2));
        assert_eq!(book.unparsed_rows, 0);
    }

    #[test]
    fn a_table_without_column_headings_still_numbers_its_rows() {
        for y in [68, 188] {
            let mut text = reference_text();
            for lines in [&mut text.plain, &mut text.inverted] {
                lines.retain(|l| l.words[0].y != y);
            }
            assert_eq!(parse(&text), parse(&reference_text()), "y={y}");
        }
    }

    /// `reference_text` with only the `shown` table left, and `sentence` in a
    /// line above it.
    fn one_sided(shown: &str, sentence: &str) -> FrameText {
        let mut text = reference_text();
        let other = match shown {
            "AVAILABLE" => "COMPETING",
            _ => "AVAILABLE",
        };
        let y = |target: &str| words(&text.plain).find(|w| w.text == target).unwrap().y;
        let split = y("COMPETING");
        for lines in [&mut text.plain, &mut text.inverted] {
            lines.retain(|l| match other {
                "COMPETING" => l.words[0].y < split,
                _ => l.words[0].y >= split || l.words[0].y < 20,
            });
        }
        text.plain.push(said(sentence, -20));
        text
    }

    fn said(sentence: &str, y: i32) -> Line {
        let words = sentence.split(' ').enumerate();
        line(
            words
                .map(|(i, t)| w(t, 40 + 60 * i as i32, y, 50))
                .collect(),
        )
    }

    #[test]
    fn a_side_the_game_says_is_empty_is_flagged() {
        let full = parse(&reference_text()).unwrap();
        assert!(!full.available_empty && !full.competing_empty);

        let sentence = "There are no competing trades for these two items.";
        let book = parse(&one_sided("AVAILABLE", sentence)).unwrap();
        assert!(book.competing_empty && !book.available_empty);
        assert_eq!(book.available, full.available);
        assert_eq!(book.competing, []);
        assert!(book.summary().ends_with("| competing: no trades"));

        // The side is unreadable: the table that shows tells.
        let book = parse(&one_sided("COMPETING", "xfor these two itenf")).unwrap();
        assert!(book.available_empty && !book.competing_empty);
        assert_eq!(book.available, []);
        assert_eq!(book.competing, full.competing);
    }

    #[test]
    fn an_absent_table_without_the_sentence_is_not_known_to_be_empty() {
        let book = parse(&one_sided("AVAILABLE", "Divine Orb")).unwrap();
        assert!(!book.available_empty && !book.competing_empty);
        // Both tables show, so the sentence tells nothing.
        let mut text = reference_text();
        text.plain.push(said("xfor these two itenf", -20));
        assert_eq!(parse(&text), parse(&reference_text()));
    }

    #[test]
    fn both_sides_can_be_empty() {
        let text = FrameText {
            plain: vec![
                said("There are no available trades for these two items.", 20),
                said("There are no competing trades for these two items.", 50),
            ],
            inverted: vec![],
        };
        let book = parse(&text).unwrap();
        assert!(book.available_empty && book.competing_empty);
        assert!(!book.has_levels() && book.known());
        // Around both sentences, padded by a word height.
        let c = tooltip_columns(&text.plain).unwrap();
        assert_eq!(c.bounds(), (40, 6, 40 + 8 * 60 + 50, 78));

        // One empty side and nothing about the other is not a book.
        let half = FrameText {
            plain: text.plain[..1].to_vec(),
            inverted: vec![],
        };
        assert_eq!(parse(&half), None);
        assert!(hints_at_tooltip(&half));
    }

    #[test]
    fn a_real_table_over_the_sentence_names_the_empty_side() {
        // The table hides "e are no available trad".
        let book = fixture(include_str!(
            "testdata/echoes_greater_exalted_no_available_region.json"
        ));
        assert!(book.available_empty && !book.competing_empty);
        assert_eq!(book.available, []);
        assert_eq!(
            book.competing,
            [level([1.0, 40.0], 520, 0), level([1.0, 10.0], 10, 1)]
        );

        // OCR reads "COMPETING TRADES efor these two itens" as one line,
        // which does not say that there are no competing trades.
        let book = fixture(include_str!(
            "testdata/augmentation_vaal_no_available_region.json"
        ));
        assert!(book.available_empty && !book.competing_empty);
        assert_eq!(book.available, []);
        let mut last = level([6.0, 1.0], 3, 5);
        last.beyond = true;
        assert_eq!(
            book.competing,
            [
                level([1.0, 5.0], 365, 0),
                level([1.0, 1.0], 6, 1),
                level([3.0, 1.0], 10, 2),
                level([6.0, 1.0], 1, 4),
                last
            ]
        );
    }

    #[test]
    fn a_real_sentence_over_the_heading_leaves_the_rows_on_their_side() {
        // "There are no competing trades …" hides "AVAILABLE TRADES".
        let text = include_str!("testdata/vaal_augmentation_no_competing_region.json");
        let book = fixture(text);
        assert!(book.competing_empty && !book.available_empty);
        assert_eq!(book.available, [level([5.0, 1.0], 365, 0)]);
        assert_eq!(book.competing, []);
        // The columns are found, so that they are read again upscaled.
        let text: FrameText = serde_json::from_str(text).unwrap();
        let c = tooltip_columns(&text.plain).unwrap();
        assert!(c.x0 < 476 && c.split > 542 && c.split < 599 && c.x1 > 647);

        // The same market from the other side.
        let other = fixture(include_str!(
            "testdata/augmentation_vaal_no_available_region.json"
        ))
        .reversed();
        assert!(other.competing_empty && !other.available_empty);
        assert_eq!(other.available[0], book.available[0]);
    }

    #[test]
    fn glyphs_between_the_rows_do_not_shift_them() {
        // Six rows each; read as rows 6 and 7 when specks counted as rows.
        let book = fixture(include_str!("testdata/vaal_greater_exalted_region.json"));
        let rows = |levels: &[Level]| levels.iter().map(|l| l.row.unwrap()).collect::<Vec<_>>();
        assert_eq!(rows(&book.available), [0, 2, 3, 4, 5]);
        assert_eq!(rows(&book.competing), [0, 1, 2, 3, 4, 5]);
    }

    fn level(ratio: [f64; 2], stock: u64, row: u32) -> Level {
        Level {
            ratio,
            stock,
            beyond: false,
            row: Some(row),
        }
    }

    #[test]
    fn a_reversed_book_swaps_the_tables_and_turns_the_ratios() {
        let mut beyond = level([1.0, 27.6], 15_120, 5);
        beyond.beyond = true;
        let book = Book {
            market_ratio: Some([1.0, 28.0]),
            available: vec![level([1.0, 29.0], 7, 0), beyond.clone()],
            competing: vec![level([1.0, 27.0], 9, 1)],
            unparsed_rows: 3,
            available_empty: false,
            competing_empty: true,
        };
        let reversed = book.reversed();
        beyond.ratio = [27.6, 1.0];
        assert_eq!(
            reversed,
            Book {
                market_ratio: Some([28.0, 1.0]),
                available: vec![level([27.0, 1.0], 9, 1)],
                competing: vec![level([29.0, 1.0], 7, 0), beyond],
                unparsed_rows: 3,
                available_empty: true,
                competing_empty: false,
            }
        );
        assert_eq!(reversed.reversed(), book);
    }

    #[test]
    fn older_lines_load_and_unflagged_books_look_as_before() {
        let old = r#"{"market_ratio":null,"available":[],"competing":[],"unparsed_rows":2}"#;
        let book: Book = serde_json::from_str(old).unwrap();
        assert!(!book.available_empty && !book.competing_empty);
        assert_eq!(serde_json::to_string(&book).unwrap(), old);
    }

    #[test]
    fn stock_rejects_letters_but_maps_lookalikes() {
        assert_eq!(parse_stock("699"), Some(699));
        assert_eq!(parse_stock("1,204"), Some(1204));
        assert_eq!(parse_stock("1O"), Some(10));
        assert_eq!(parse_stock("6gg"), None);
        assert_eq!(parse_stock(""), None);
        assert_eq!(parse_stock("0"), None);
    }

    #[test]
    fn item_names_match_despite_ocr_errors() {
        let text = reference_text();
        assert!(mentions(&text, "Lesser Jeweller's Orb"));
        assert!(mentions(&text, "Artificer's Orb"));
        assert!(!mentions(&text, "Divine Orb"));
        assert!(!mentions(&text, "Perfect Chaos Orb"));
        assert!(!mentions(&text, ""));
    }

    #[test]
    fn real_captures_verify_both_item_names() {
        let cases: [(&str, &str, &str); 6] = [
            (
                include_str!("testdata/divine_chaos_region.json"),
                "Divine Orb",
                "Chaos Orb",
            ),
            (
                include_str!("testdata/greater_chaos_exalted_region.json"),
                "Exalted Orb",
                "Greater Chaos Orb",
            ),
            (
                include_str!("testdata/perfect_augmentation_exalted_region.json"),
                "Perfect Orb of Augmentation",
                "Exalted Orb",
            ),
            (
                include_str!("testdata/video_exalted_greater_exalted_region.json"),
                "Exalted Orb",
                "Greater Exalted Orb",
            ),
            (
                include_str!("testdata/video_chaos_greater_exalted_region.json"),
                "Greater Exalted Orb",
                "Chaos Orb",
            ),
            (
                include_str!("testdata/perfect_transmutation_exalted_region.json"),
                "Perfect Orb of Transmutation",
                "Exalted Orb",
            ),
        ];
        for (json, want, have) in cases {
            let text: FrameText = serde_json::from_str(json).unwrap();
            assert!(mentions(&text, want), "{want} not found");
            assert!(mentions(&text, have), "{have} not found");
        }
    }

    #[test]
    fn item_names_do_not_match_inside_longer_names() {
        // A longer item must not credit the market of a shorter name it
        // contains, e.g. Perfect Chaos Orb vs Chaos Orb.
        let text = FrameText {
            plain: vec![line(vec![
                w("Perfect", 10, 50, 50),
                w("Chaos", 64, 50, 40),
                w("Orb", 108, 50, 30),
            ])],
            inverted: vec![],
        };
        assert!(mentions(&text, "Perfect Chaos Orb"));
        assert!(!mentions(&text, "Chaos Orb"));
        let text = FrameText {
            plain: vec![line(vec![
                w("Greater", 10, 50, 50),
                w("Exalted", 64, 50, 50),
                w("Orb", 118, 50, 30),
            ])],
            inverted: vec![],
        };
        assert!(mentions(&text, "Greater Exalted Orb"));
        assert!(!mentions(&text, "Exalted Orb"));
    }

    #[test]
    fn item_names_wrapping_onto_three_lines_match() {
        let text = FrameText {
            plain: vec![
                line(vec![w("Perfect", 10, 50, 50)]),
                line(vec![w("Jeweller's", 10, 64, 60)]),
                line(vec![w("Orb", 10, 78, 30)]),
            ],
            inverted: vec![],
        };
        assert!(mentions(&text, "Perfect Jeweller's Orb"));
        assert!(!mentions(&text, "Perfect Chaos Orb"));
    }

    #[test]
    fn a_thin_market_reads_fewer_levels_and_its_arrow_row() {
        // One price level per table, each followed by its past-the-list row
        // at a position other than row 5, with only two row gaps in total.
        let text = FrameText {
            plain: vec![
                line(vec![w("AVAILABLE", 160, 50, 80), w("TRADES", 245, 50, 60)]),
                line(vec![w("Ratio", 170, 68, 40), w("Stock", 245, 68, 45)]),
                line(vec![w("1:10", 175, 84, 30), w("500", 250, 84, 25)]),
                line(vec![
                    w("<", 162, 100, 10),
                    w("1:15", 175, 100, 30),
                    w("1,200", 250, 100, 40),
                ]),
                line(vec![
                    w("COMPETING", 155, 170, 90),
                    w("TRADES", 250, 170, 60),
                ]),
                line(vec![w("Ratio", 170, 188, 40), w("Stock", 245, 188, 45)]),
                line(vec![w("2:1", 178, 204, 24), w("40", 255, 204, 18)]),
                line(vec![
                    w(">", 162, 220, 10),
                    w("4:1", 178, 220, 24),
                    w("900", 255, 220, 28),
                ]),
            ],
            inverted: vec![],
        };
        let book = parse(&text).expect("headings are visible");
        assert_eq!(
            book.available,
            vec![
                Level {
                    ratio: [1.0, 10.0],
                    stock: 500,
                    beyond: false,
                    row: Some(0)
                },
                Level {
                    ratio: [1.0, 15.0],
                    stock: 1200,
                    beyond: true,
                    row: Some(1)
                },
            ]
        );
        assert_eq!(
            book.competing,
            vec![
                Level {
                    ratio: [2.0, 1.0],
                    stock: 40,
                    beyond: false,
                    row: Some(0)
                },
                Level {
                    ratio: [4.0, 1.0],
                    stock: 900,
                    beyond: true,
                    row: Some(1)
                },
            ]
        );
        assert_eq!(book.unparsed_rows, 0);
    }
}
