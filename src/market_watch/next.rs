//! Which market to open next while recording.
//!
//! The configured markets and the server's busiest ones ([`super::upload`]),
//! the one recorded longest ago first. Nothing is
//! opened for the player: the GUI's side window shows the list and the player
//! clicks into the market.

use super::{Status, WatchMarket, names};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// When each market was last recorded, in Unix milliseconds.
pub(crate) type Times = BTreeMap<WatchMarket, u64>;

/// `market` with its names spelled as record mode writes them; `None` when
/// one is not an item of the exchange, so that it could never be recorded.
pub(crate) fn known(market: &WatchMarket) -> Option<WatchMarket> {
    Some(WatchMarket::new(
        names::known(&market.want)?,
        names::known(&market.have)?,
    ))
}

/// The known ones of `status.markets`, the longest not recorded or skipped
/// first; each with the time it was last recorded, from either side.
pub(crate) fn upcoming(status: &Status) -> Vec<(WatchMarket, Option<u64>)> {
    let mut list: Vec<_> = status
        .markets
        .iter()
        .filter_map(known)
        .map(|m| {
            let at = |m| status.recorded.get(m).copied();
            let recorded = at(&m).max(at(&m.reversed()));
            (m, recorded)
        })
        .collect();
    list.sort_by_key(|(m, recorded)| (*recorded).max(status.skipped.get(m).copied()));
    list
}

/// The latest time of each named market in `out_dir/books.jsonl`. Lines that
/// cannot be read are passed over.
pub(super) fn recorded_before(out_dir: &Path) -> Times {
    #[derive(Deserialize)]
    struct Line {
        ts_ms: u64,
        market: super::record::Pair,
    }
    let mut times = Times::new();
    let text = std::fs::read(out_dir.join("books.jsonl")).unwrap_or_default();
    for line in text.split(|b| *b == b'\n') {
        if let Ok(Line { ts_ms, market }) = serde_json::from_slice(line)
            && let Some(market) = market.named()
        {
            let latest = times.entry(market).or_default();
            *latest = ts_ms.max(*latest);
        }
    }
    times
}

/// "never", "just now", "12 min ago", "3 h ago", "2 days ago".
pub(crate) fn age(recorded: Option<u64>, now_ms: u64) -> String {
    let Some(at) = recorded else {
        return "never".into();
    };
    match now_ms.saturating_sub(at) / 60_000 {
        0 => "just now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m @ 60..2880 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn market(want: &str, have: &str) -> WatchMarket {
        WatchMarket::new(want, have)
    }

    fn wants(status: &Status) -> Vec<String> {
        upcoming(status).into_iter().map(|(m, _)| m.want).collect()
    }

    #[test]
    fn the_market_recorded_longest_ago_is_next() {
        let markets =
            ["Divine Orb", "Exalted Orb", "Regal Orb", "Vaal Orb"].map(|w| market(w, "Chaos Orb"));
        let mut status = Status {
            markets: markets.to_vec(),
            ..Status::default()
        };
        // Nothing recorded: the order of the list.
        assert_eq!(
            wants(&status),
            ["Divine Orb", "Exalted Orb", "Regal Orb", "Vaal Orb"]
        );
        status.recorded.insert(markets[0].clone(), 300);
        status.recorded.insert(markets[1].clone(), 200);
        status.recorded.insert(markets[2].clone(), 100);
        assert_eq!(
            wants(&status),
            ["Vaal Orb", "Regal Orb", "Exalted Orb", "Divine Orb"]
        );
        // Skipping moves a market to the back without calling it recorded.
        status.skipped.insert(markets[3].clone(), 400);
        assert_eq!(
            wants(&status),
            ["Regal Orb", "Exalted Orb", "Divine Orb", "Vaal Orb"]
        );
        assert_eq!(upcoming(&status)[3].1, None);
    }

    #[test]
    fn names_are_spelled_as_recorded_and_unknown_ones_left_out() {
        let markets = [
            market("divine orb", "CHAOS ORB"),
            market("Divine Orbb", "Chaos Orb"),
        ];
        let mut status = Status {
            markets: markets.to_vec(),
            ..Status::default()
        };
        status
            .recorded
            .insert(market("Divine Orb", "Chaos Orb"), 100);
        assert_eq!(
            upcoming(&status),
            [(market("Divine Orb", "Chaos Orb"), Some(100))]
        );
        assert_eq!(known(&markets[1]), None);
        // The other direction shows the same book.
        status.recorded = Times::from([(market("Chaos Orb", "Divine Orb"), 200)]);
        assert_eq!(upcoming(&status)[0].1, Some(200));
    }

    #[test]
    fn the_default_markets_are_known() {
        for m in super::super::default_markets() {
            assert_eq!(known(&m), Some(m));
        }
    }

    #[test]
    fn earlier_recordings_count_and_damaged_lines_do_not() {
        let dir = tempfile::tempdir().unwrap();
        assert!(recorded_before(dir.path()).is_empty());
        let line = |ts: u64, want: &str| {
            format!(r#"{{"ts_ms":{ts},"market":{{"want":{want},"have":"Chaos Orb"}},"reads":3}}"#)
        };
        let text = [
            line(300, r#""Divine Orb""#),
            line(200, r#""Divine Orb""#),
            line(400, "null"),
            r#"{"ts_ms":500,"mar"#.to_string(),
        ]
        .join("\n");
        std::fs::write(dir.path().join("books.jsonl"), text).unwrap();
        assert_eq!(
            recorded_before(dir.path()),
            Times::from([(market("Divine Orb", "Chaos Orb"), 300)])
        );
    }

    #[test]
    fn ages_are_rounded_down() {
        let min = 60_000;
        for (ago, shown) in [
            (min - 1, "just now"),
            (min, "1 min ago"),
            (60 * min, "1 h ago"),
            (48 * 60 * min, "2 days ago"),
        ] {
            assert_eq!(age(Some(0), ago), shown);
        }
        assert_eq!(age(None, 5), "never");
    }
}
