//! Tells without OCR whether the currency exchange is on screen.

use super::parse::FrameText;
use super::{Pixels, names};
use crate::ScreenRegion;
use crate::screenshot::ScreenshotData;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How the panel's "I Want" heading looks, and where its tooltip opens. The
/// heading is always in the same place and, unlike the tooltip, there for
/// every market. Learned from the first book read and kept in `panel.json`, so
/// it fits any resolution and region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Panel {
    /// The capture region it was learned in.
    region: Option<ScreenRegion>,
    /// `(x0, y0, x1, y1)` in frame pixels.
    area: (usize, usize, usize, usize),
    luma: Vec<u8>,
    /// `(x0, y0, x1, y1)` of the tooltip's tables in frame pixels.
    pub(super) tooltip: (i32, i32, i32, i32),
}

impl Panel {
    /// Mean brightness difference, of 255, up to which it is the same picture.
    /// In 66 real captures the heading differed by at most 0.02, by 11 when
    /// shifted one pixel, and other places by 21 or more.
    const SAME: u64 = 8;

    /// The panel in `frame`, of which `text` is a read that found `tooltip`.
    pub(super) fn learn(
        region: Option<ScreenRegion>,
        frame: &ScreenshotData,
        text: &FrameText,
        tooltip: (i32, i32, i32, i32),
    ) -> Option<Self> {
        let word = names::want_heading(text)?;
        let clip = |v: i32, max: usize| (v.max(0) as usize).min(max);
        let area = (
            clip(word.x - word.h, frame.width),
            clip(word.y - word.h, frame.height),
            clip(word.x + word.w + word.h, frame.width),
            clip(word.bottom() + word.h, frame.height),
        );
        (area.0 < area.2 && area.1 < area.3).then(|| Self {
            region,
            area,
            luma: Pixels::luma(frame, area).collect(),
            tooltip,
        })
    }

    /// Whether the panel is visible in `frame`.
    pub(super) fn shows(&self, frame: &ScreenshotData) -> bool {
        let (x0, y0, x1, y1) = self.area;
        if x0 >= x1 || y0 >= y1 || x1 > frame.width || y1 > frame.height {
            return false;
        }
        let diff: u64 = Pixels::luma(frame, self.area)
            .zip(&self.luma)
            .map(|(a, b)| a.abs_diff(*b) as u64)
            .sum();
        self.luma.len() == (x1 - x0) * (y1 - y0) && diff <= Self::SAME * self.luma.len() as u64
    }

    fn path(out_dir: &Path) -> PathBuf {
        out_dir.join("panel.json")
    }

    /// The panel saved in `out_dir`, if it was learned in `region`.
    pub(super) fn load(out_dir: &Path, region: Option<ScreenRegion>) -> Option<Self> {
        let json = std::fs::read(Self::path(out_dir)).ok()?;
        let panel: Self = serde_json::from_slice(&json).ok()?;
        (panel.region == region).then_some(panel)
    }

    pub(super) fn save(&self, out_dir: &Path) -> anyhow::Result<()> {
        let path = Self::path(out_dir);
        std::fs::write(&path, serde_json::to_string(self)?)
            .with_context(|| format!("saving {}", path.display()))
    }
}
