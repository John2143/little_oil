//! Item names read from the exchange panel's I Want / I Have boxes.
//!
//! A wrong pair is worse than a missing one, so a name is reported only when
//! the text matches one known item clearly better than any other; anything
//! else is `None`.
//!
//! `items_poe2.txt` lists the 733 items traded on the PoE2 currency exchange
//! in any league in the week to 2026-12-22 (ids from GGG's exchange feed,
//! names from RePoE). An item added to the game later reads as unknown until
//! it is added.

use super::parse::{FrameText, Word, is_word, levenshtein, words};
use std::sync::LazyLock;

/// `(normalised, name)` of every known item.
static ITEMS: LazyLock<Vec<(String, &'static str)>> = LazyLock::new(|| {
    include_str!("items_poe2.txt")
        .lines()
        .filter(|l| !l.is_empty())
        .map(|n| (normalise(n), n))
        .collect()
});

/// Uppercase letters and digits only, accents dropped with their letter
/// folded: `Mórrigan's Insight` → `MORRIGANSINSIGHT`.
fn normalise(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ó' => 'o',
            'í' => 'i',
            c => c,
        })
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// The item called `name`, whatever its case and punctuation.
pub(super) fn known(name: &str) -> Option<&'static str> {
    let name = normalise(name);
    ITEMS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, name)| *name)
}

/// The names in the I Want and I Have boxes.
pub(crate) fn read_pair(text: &FrameText) -> [Option<&'static str>; 2] {
    let all: Vec<&Word> = words(&text.plain).collect();
    // Where a name starts left of its heading word, in heading widths,
    // measured on eight captures (1.00-1.10 and 1.24-1.32).
    [("WANT", 1.05), ("HAVE", 1.27)].map(|(heading, offset)| {
        let raw = box_text(&all, heading, offset)?;
        identify(&raw)
    })
}

/// The heading word of the panel's I Want box.
pub(super) fn want_heading(text: &FrameText) -> Option<&Word> {
    topmost(words(&text.plain), "WANT")
}

fn topmost<'a>(all: impl Iterator<Item = &'a Word>, heading: &str) -> Option<&'a Word> {
    all.filter(|w| is_word(w, heading, 1)).min_by_key(|w| w.y)
}

/// The text of the name box under `heading`. `None` when a line of it does
/// not start at the box's text edge: OCR lost its first word, and "Greater
/// Exalted Orb" without "Greater" is another item.
fn box_text(all: &[&Word], heading: &str, offset: f32) -> Option<String> {
    let head = topmost(all.iter().copied(), heading)?;
    let width = head.w as f32;
    let edge = head.x as f32 - offset * width;
    let slack = 0.3 * width;
    let mut inside: Vec<&Word> = all
        .iter()
        .copied()
        .filter(|w| w.cy() > head.bottom() && w.cy() < head.bottom() + 4 * head.h)
        // Left of the edge is the item's icon, right of the box the amount.
        .filter(|w| w.x as f32 > edge - slack && (w.cx() as f32) < edge + 3.9 * width)
        .collect();
    inside.sort_by_key(|w| w.cy());
    let mut lines: Vec<Vec<&Word>> = Vec::new();
    for w in inside {
        match lines.last_mut() {
            Some(l) if w.cy() - l[0].cy() < head.h * 6 / 10 => l.push(w),
            _ => lines.push(vec![w]),
        }
    }
    if lines.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for line in &mut lines {
        line.sort_by_key(|w| w.x);
        if (line[0].x as f32 - edge).abs() > slack {
            return None;
        }
        out.extend(line.iter().map(|w| w.text.as_str()));
    }
    Some(out.join(" "))
}

/// The known item `raw` names: an exact match, or one within an edit per
/// eight letters while every other item is at least two edits further off.
/// Items that differ in one character ("(Level 18)", "(Level 19)") therefore
/// need an exact match.
fn identify(raw: &str) -> Option<&'static str> {
    let raw = normalise(raw);
    let mut best: Option<(usize, &'static str)> = None;
    let mut second = usize::MAX;
    for (key, name) in ITEMS.iter() {
        let d = levenshtein(&raw, key);
        match best {
            Some((b, _)) if d >= b => second = second.min(d),
            _ => {
                second = best.map_or(second, |(b, _)| b);
                best = Some((d, name));
            }
        }
    }
    let (d, name) = best?;
    let budget = (raw.len() / 8).max(1);
    (d == 0 || (d <= budget && second >= d + 2)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(json: &str) -> FrameText {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn every_real_capture_names_its_pair() {
        for (json, pair) in [
            (
                include_str!("testdata/divine_chaos_region.json"),
                ["Divine Orb", "Chaos Orb"],
            ),
            (
                include_str!("testdata/greater_chaos_exalted_region.json"),
                ["Greater Chaos Orb", "Exalted Orb"],
            ),
            (
                include_str!("testdata/perfect_transmutation_exalted_region.json"),
                ["Perfect Orb of Transmutation", "Exalted Orb"],
            ),
            (
                include_str!("testdata/perfect_augmentation_exalted_region.json"),
                ["Perfect Orb of Augmentation", "Exalted Orb"],
            ),
            (
                include_str!("testdata/video_chaos_greater_exalted_region.json"),
                ["Chaos Orb", "Greater Exalted Orb"],
            ),
            (
                include_str!("testdata/video_divine_greater_exalted_region.json"),
                ["Divine Orb", "Greater Exalted Orb"],
            ),
            (
                include_str!("testdata/video_exalted_greater_exalted_region.json"),
                ["Exalted Orb", "Greater Exalted Orb"],
            ),
        ] {
            assert_eq!(read_pair(&fixture(json)), pair.map(Some));
        }
    }

    #[test]
    fn a_garbled_heading_makes_the_name_unknown() {
        // Full screen: "I WANT" was read as "REFCANT".
        let text = fixture(include_str!("testdata/divine_chaos_fullscreen.json"));
        assert_eq!(read_pair(&text), [None, Some("Chaos Orb")]);
    }

    #[test]
    fn a_lost_first_word_makes_the_name_unknown() {
        let mut text = fixture(include_str!(
            "testdata/video_divine_greater_exalted_region.json"
        ));
        for l in &mut text.plain {
            l.words.retain(|w| w.text != "Greater");
        }
        // Not "Exalted Orb".
        assert_eq!(read_pair(&text), [Some("Divine Orb"), None]);
    }

    #[test]
    fn unclear_names_are_unknown() {
        assert_eq!(identify("Fxalted Orb"), Some("Exalted Orb"));
        assert_eq!(
            identify("Uncut Spirit Gem (Level 10)"),
            Some("Uncut Spirit Gem (Level 10)")
        );
        // One character off several levels of the same gem.
        assert_eq!(identify("Uncut Spirit Gem (Level 1O)"), None);
        assert_eq!(identify("Orb"), None);
        assert_eq!(identify("Some Future Orb"), None);
        assert_eq!(identify(""), None);
    }
}
