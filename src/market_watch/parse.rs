//! Turn OCR output of the currency-exchange "Market Ratio" tooltip into an
//! order book.
//!
//! The tooltip (hover the Market Ratio in the Currency Exchange) shows two
//! tables, "Available Trades" and "Competing Trades", each with a Ratio and a
//! Stock column, e.g.
//!
//! ```text
//!        MARKET RATIO
//!           1 : 4
//!      AVAILABLE TRADES
//!      Ratio     Stock
//!      1 : 4       64
//!      1 : 5        2
//!     COMPETING TRADES
//!      Ratio     Stock
//!      1 : 1      699
//!    2.50 : 1       2
//! ```
//!
//! OCR runs twice per frame (see [`super::ocr`]): once on the plain capture,
//! which reads the headers and the stock column well, and once on an inverted,
//! thresholded copy, which reads the ratios (the plain pass often turns the
//! colon into an 8). The table geometry comes from whichever pass found the
//! headers and is applied to both; each row then takes its ratio from the
//! thresholded pass and its stock from the plain pass, falling back to the
//! other pass when one fails to parse.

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
    fn cx(&self) -> i32 {
        self.x + self.w / 2
    }
    fn cy(&self) -> i32 {
        self.y + self.h / 2
    }
    fn bottom(&self) -> i32 {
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
    pub binarized: Vec<Line>,
}

impl FrameText {
    fn passes(&self) -> [&[Line]; 2] {
        [&self.plain, &self.binarized]
    }
}

/// One order-book level: the ratio as shown (`[left, right]`) and its stock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Level {
    pub ratio: [f64; 2],
    pub stock: u64,
}

/// The parsed tooltip.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Book {
    pub market_ratio: Option<[f64; 2]>,
    pub available: Vec<Level>,
    pub competing: Vec<Level>,
    /// Rows whose ratio or stock could not be read in either pass.
    pub unparsed_rows: u32,
}

impl Book {
    pub(crate) fn has_levels(&self) -> bool {
        !self.available.is_empty() || !self.competing.is_empty()
    }

    /// `available: 1:4 ×64, 1:5 ×2 | competing: 1:1 ×699`
    pub(crate) fn summary(&self) -> String {
        let side = |levels: &[Level]| {
            levels
                .iter()
                .map(|l| {
                    format!(
                        "{}:{} ×{}",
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
            side(&self.available),
            side(&self.competing),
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

/// Parse the tooltip, or `None` when neither table heading is visible (the
/// tooltip is closed or the region points elsewhere).
pub(crate) fn parse(text: &FrameText) -> Option<Book> {
    let geometry = text.passes().into_iter().find_map(find_geometry)?;
    let tol = row_tolerance(text);

    let mut book = Book::default();
    for (section, levels) in [
        (&geometry.available, &mut book.available),
        (&geometry.competing, &mut book.competing),
    ] {
        let Some(section) = section else { continue };
        let plain = rows(&text.plain, section, tol);
        let binarized = rows(&text.binarized, section, tol);
        for (p, b) in pair_rows(&plain, &binarized, tol) {
            let ratio = b
                .and_then(|r| ratio_in_words(&r.ratio))
                .or_else(|| p.and_then(|r| ratio_in_words(&r.ratio)));
            let stock = p
                .and_then(|r| parse_stock(&r.stock))
                .or_else(|| b.and_then(|r| parse_stock(&r.stock)));
            match (ratio, stock) {
                (Some(ratio), Some(stock)) => levels.push(Level { ratio, stock }),
                // Stray glyphs from the background (a lone "T" or "1") are not
                // a row; a row has digits in both columns in some pass.
                _ if [p, b].into_iter().flatten().any(RawRow::has_digits_left)
                    && [p, b].into_iter().flatten().any(RawRow::has_digits_right) =>
                {
                    book.unparsed_rows += 1
                }
                _ => {}
            }
        }
    }

    if let Some((top, bottom)) = geometry.market_ratio_band {
        let (left, right) = geometry.x_range();
        book.market_ratio = [&text.binarized, &text.plain]
            .into_iter()
            .find_map(|lines| {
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

/// Band and column split of one table.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Section {
    /// Row words are centred strictly inside this box. The x bounds keep the
    /// item names beside the tooltip out of the rows.
    top: i32,
    bottom: i32,
    left: i32,
    right: i32,
    /// Words centred left of this x are ratio text, right of it stock.
    split_x: i32,
}

#[derive(Debug, PartialEq)]
struct Geometry {
    available: Option<Section>,
    competing: Option<Section>,
    /// y band between the "MARKET RATIO" heading and the first table.
    market_ratio_band: Option<(i32, i32)>,
    /// Top of the tooltip: the "MARKET RATIO" heading, else the first table
    /// heading.
    top: i32,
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

/// Bounding box `(x, y, w, h)` of the tooltip in `lines`' coordinates: the
/// table columns from the market-ratio heading to the last word under them,
/// padded by a word height. `None` without a table heading.
pub(crate) fn tooltip_box(lines: &[Line]) -> Option<(i32, i32, i32, i32)> {
    let g = find_geometry(lines)?;
    let (x0, x1) = g.x_range();
    let below: Vec<&Word> = words(lines)
        .filter(|w| w.cx() > x0 && w.cx() < x1 && w.y >= g.top)
        .collect();
    let pad = below.iter().map(|w| w.h).max().unwrap_or(10);
    let y1 = below.iter().map(|w| w.bottom()).max()? + pad;
    let y0 = g.top - pad;
    Some((x0, y0, x1 - x0, y1 - y0))
}

fn words(lines: &[Line]) -> impl Iterator<Item = &Word> {
    lines.iter().flat_map(|l| l.words.iter())
}

/// Uppercase ASCII letters only: "Avai1able," → "AVAIABLE".
fn letters(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn is_word(w: &Word, target: &str, max_dist: usize) -> bool {
    let l = letters(&w.text);
    !l.is_empty() && levenshtein(&l, target) <= max_dist
}

fn find_geometry(lines: &[Line]) -> Option<Geometry> {
    let all: Vec<&Word> = words(lines).collect();
    let heading = |target: &str| all.iter().copied().find(|w| is_word(w, target, 2));
    let available = heading("AVAILABLE");
    let competing = heading("COMPETING");
    if available.is_none() && competing.is_none() {
        return None;
    }
    let market = heading("MARKET");

    // The "Ratio"/"Stock" column headings that sit under a table heading.
    let header_below = |anchor: &Word, target: &str| {
        all.iter()
            .copied()
            .filter(|w| w.y > anchor.y && is_word(w, target, 1))
            .min_by_key(|w| w.y)
    };
    let section = |anchor: &Word, bottom: i32| {
        let stock = header_below(anchor, "STOCK").filter(|s| s.y < bottom);
        let ratio = header_below(anchor, "RATIO").filter(|r| r.y < bottom);
        let header_bottom = stock
            .into_iter()
            .chain(ratio)
            .map(Word::bottom)
            .max()
            .unwrap_or(anchor.bottom());
        let split_x = match (ratio, stock) {
            (Some(r), Some(s)) if r.x + r.w < s.x => (r.x + r.w + s.x) / 2,
            (_, Some(s)) => s.x - s.w / 4,
            // No column headings: split halfway across the anchor.
            _ => anchor.cx(),
        };
        let margin = anchor.w / 2;
        let left = ratio.map_or(anchor.x, |r| r.x.min(anchor.x)) - margin;
        let right = stock.map_or(anchor.x + anchor.w, |s| {
            (s.x + s.w).max(anchor.x + anchor.w)
        }) + margin;
        Section {
            top: header_bottom,
            bottom,
            left,
            right,
            split_x,
        }
    };

    let first_table = available.or(competing).expect("checked above");
    Some(Geometry {
        top: market.map_or(first_table.y, |m| m.y),
        available: available.map(|a| section(a, competing.map_or(i32::MAX, |c| c.y))),
        competing: competing.map(|c| section(c, i32::MAX)),
        market_ratio_band: market.map(|m| {
            (
                m.bottom() - m.h / 4,
                available.or(competing).map_or(i32::MAX, |a| a.y),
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
    ratio: Vec<String>,
    stock: String,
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
    let mut inside: Vec<&Word> = words(lines)
        .filter(|w| w.cy() > section.top && w.cy() < section.bottom)
        .filter(|w| w.cx() > section.left && w.cx() < section.right)
        // A heading recognised again inside the band (the other table's
        // headings when only one table heading was found) is not a row.
        .filter(|w| {
            !["RATIO", "STOCK", "AVAILABLE", "COMPETING", "TRADES"]
                .iter()
                .any(|t| is_word(w, t, 1))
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
                    .filter(|w| (w.cx() >= section.split_x) == right)
                    .map(|w| w.text.clone())
                    .collect::<Vec<_>>()
            };
            RawRow {
                cy,
                ratio: side(false),
                stock: side(true).join(" "),
            }
        })
        .collect()
}

/// Match rows of the two passes by y. Every row of either pass appears once,
/// in top-to-bottom order.
fn pair_rows<'a>(
    plain: &'a [RawRow],
    binarized: &'a [RawRow],
    tol: i32,
) -> Vec<(Option<&'a RawRow>, Option<&'a RawRow>)> {
    let mut used = vec![false; binarized.len()];
    let mut out: Vec<(i32, Option<&RawRow>, Option<&RawRow>)> = Vec::new();
    for p in plain {
        let m = binarized
            .iter()
            .enumerate()
            .filter(|(i, b)| !used[*i] && (b.cy - p.cy).abs() <= tol)
            .min_by_key(|(_, b)| (b.cy - p.cy).abs())
            .map(|(i, _)| i);
        if let Some(i) = m {
            used[i] = true;
        }
        out.push((p.cy, Some(p), m.map(|i| &binarized[i])));
    }
    for (i, b) in binarized.iter().enumerate() {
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

/// `"1 : 4"` → `[1, 4]`, `"2.50:1"` → `[2.5, 1]`. Tolerates OCR noise around
/// the numbers and doubled colons; rejects text without a colon, because
/// guessing where a misread separator was is how `1 : 4` becomes 184.
pub(crate) fn parse_ratio(s: &str) -> Option<[f64; 2]> {
    let mut cleaned = String::new();
    for c in s.chars() {
        let c = match c {
            ';' | '：' | '∶' => ':',
            c => c,
        };
        if c.is_ascii_digit() || c == '.' || (c == ':' && !cleaned.ends_with(':')) {
            cleaned.push(c);
        }
    }
    let cleaned = cleaned.trim_matches(|c| c == '.' || c == ':');
    let (a, b) = cleaned.split_once(':')?;
    if b.contains(':') {
        return None;
    }
    let num = |t: &str| t.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0);
    Some([num(a)?, num(b)?])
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
    digits.parse().ok()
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
    let found_in = |hay: &str| {
        let l: Vec<char> = letters(hay).chars().collect();
        // Any window of the line, up to `budget` letters shorter or longer
        // than the name, within `budget` edits of it.
        (target.len().saturating_sub(budget)..=target.len() + budget)
            .filter(|&n| n > 0 && n <= l.len())
            .any(|n| {
                l.windows(n)
                    .any(|win| levenshtein_chars(win, &target) <= budget)
            })
    };
    text.passes().into_iter().any(|lines| {
        lines.iter().any(|a| {
            found_in(&a.text)
                || lines
                    .iter()
                    .filter(|b| wraps_into(a, b))
                    .any(|b| found_in(&format!("{} {}", a.text, b.text)))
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

fn levenshtein(a: &str, b: &str) -> usize {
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
    /// most colons into 8s; the thresholded pass reads the ratios but mangles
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
            binarized: vec![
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
        let lv = |a: f64, b: f64, stock: u64| Level {
            ratio: [a, b],
            stock,
        };
        assert_eq!(book.market_ratio, Some([1.0, 4.0]));
        assert_eq!(
            book.available,
            vec![lv(1.0, 4.0, 64), lv(1.0, 5.0, 2), lv(1.0, 10.0, 1)]
        );
        assert_eq!(
            book.competing,
            vec![
                lv(1.0, 1.0, 699),
                lv(2.0, 1.0, 14),
                lv(2.5, 1.0, 2),
                lv(3.0, 1.0, 1)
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
        // Drop the thresholded "3:1" so only the plain ".3 81" is left.
        text.binarized.retain(|l| l.text != "3:1");
        let book = parse(&text).unwrap();
        assert_eq!(book.competing.len(), 3);
        assert_eq!(book.unparsed_rows, 1);
    }

    #[test]
    fn no_headings_means_no_book() {
        let text = FrameText {
            plain: vec![line(vec![w("Lesser", 10, 50, 50)])],
            binarized: vec![],
        };
        assert_eq!(parse(&text), None);
        assert_eq!(parse(&FrameText::default()), None);
    }

    #[test]
    fn stray_glyphs_neither_join_a_ratio_nor_count_as_rows() {
        let mut text = reference_text();
        // The balance-scale icon read as "4" right before the market ratio,
        // and lone background glyphs inside both tables.
        text.binarized[1] = line(vec![w("4", 205, 28, 10), w("1:4", 220, 28, 30)]);
        text.binarized.push(line(vec![w("T", 180, 140, 8)]));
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
                stock: 64
            }
        );
        assert_eq!(book.unparsed_rows, 0);
    }

    #[test]
    fn the_tooltip_box_spans_the_tables_and_skips_the_item_names() {
        let (x, y, w, h) = tooltip_box(&reference_text().plain).unwrap();
        // MARKET RATIO at y=10, last row bottom at 266, padded by 14.
        assert_eq!((y, y + h), (-4, 280));
        // Tables span 110..335; "Lesser" (x=10) and "Artificer's" (x=330..)
        // fall outside or on the edge.
        assert_eq!((x, x + w), (110, 335));
        assert_eq!(tooltip_box(&[]), None);
    }

    #[test]
    fn stock_rejects_letters_but_maps_lookalikes() {
        assert_eq!(parse_stock("699"), Some(699));
        assert_eq!(parse_stock("1,204"), Some(1204));
        assert_eq!(parse_stock("1O"), Some(10));
        assert_eq!(parse_stock("6gg"), None);
        assert_eq!(parse_stock(""), None);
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
}
