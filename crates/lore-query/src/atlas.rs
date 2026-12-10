//! The atlas: a 3D position for every embedded article, built offline by
//! `scripts/atlas/build.py` and read here.
//!
//! Five files in `LORE_ATLAS_DIR`: `atlas.json` (labels, counts), `ids.u32`
//! (article rowid per row, ascending), `xyz.u16` (three u16 per row; 0..=65535
//! spans -1..=1), `sample.bin` (the thinned set of points a page draws) and
//! `titles.txt` (source and title for the first of those, for previews).
//! An article with no row is "not placed": the build covers only what was
//! embedded when it ran.

use std::path::Path;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

#[derive(Deserialize)]
struct Meta {
    n: usize,
    points: usize,
    #[serde(default)]
    titled: usize,
    built_at: u64,
}

pub struct Atlas {
    /// `atlas.json` as written, served to the page unchanged.
    pub json: String,
    /// The points a page draws: `points` rowids (u32 LE), then their positions
    /// (3 x u16 LE each). Served unchanged.
    pub sample: Vec<u8>,
    /// `source<TAB>title` per line for the first `titled` sample points. Served unchanged.
    pub titles: String,
    /// Build time, seconds; a cache key for `json` and `sample`.
    pub built_at: u64,
    ids: Vec<u32>,
    xyz: Vec<u16>,
}

impl Atlas {
    /// `None` when `LORE_ATLAS_DIR` is unset or holds no usable atlas.
    pub fn from_env() -> Option<Self> {
        let dir = std::env::var("LORE_ATLAS_DIR").ok()?;
        match Self::open(Path::new(&dir)) {
            Ok(a) => {
                tracing::info!(placed = a.len(), "atlas loaded");
                Some(a)
            }
            Err(e) => {
                tracing::warn!("no atlas at {dir}: {e:#}");
                None
            }
        }
    }

    pub fn open(dir: &Path) -> Result<Self> {
        let read = |name: &str| std::fs::read(dir.join(name)).with_context(|| name.to_string());
        let json = String::from_utf8(read("atlas.json")?).context("atlas.json")?;
        let titles = String::from_utf8(read("titles.txt")?).context("titles.txt")?;
        Self::from_parts(json, &read("ids.u32")?, &read("xyz.u16")?, read("sample.bin")?, titles)
    }

    pub fn from_parts(json: String, ids: &[u8], xyz: &[u8], sample: Vec<u8>, titles: String) -> Result<Self> {
        let meta: Meta = serde_json::from_str(&json).context("atlas.json")?;
        ensure!(ids.len() == meta.n * 4 && xyz.len() == meta.n * 6, "atlas files disagree on row count");
        ensure!(sample.len() == meta.points * 12, "sample.bin does not hold the stated points");
        let lines = if titles.is_empty() { 0 } else { titles.split('\n').count() };
        ensure!(lines == meta.titled && meta.titled <= meta.points, "titles.txt does not hold the stated titles");
        let ids: Vec<u32> = ids.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        ensure!(ids.windows(2).all(|w| w[0] < w[1]), "ids not ascending");
        let xyz: Vec<u16> = xyz.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        Ok(Self { json, sample, titles, built_at: meta.built_at, ids, xyz })
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Where an article sits, each axis in -1..=1. `None` if it is not placed.
    pub fn position(&self, rowid: u32) -> Option<[f32; 3]> {
        let i = self.ids.binary_search(&rowid).ok()?;
        let at = |k: usize| self.xyz[i * 3 + k] as f32 / 65535.0 * 2.0 - 1.0;
        Some([at(0), at(1), at(2)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(points: &[(u32, [u16; 3])]) -> (Vec<u8>, Vec<u8>) {
        let ids = points.iter().flat_map(|p| p.0.to_le_bytes()).collect();
        let xyz = points.iter().flat_map(|p| p.1).flat_map(u16::to_le_bytes).collect();
        (ids, xyz)
    }

    #[test]
    fn position_only_for_placed_rows() {
        let (ids, xyz) = bytes(&[(3, [0, 65535, 65535]), (9, [65535, 0, 0])]);
        let json = r#"{"n":2,"points":1,"titled":1,"built_at":7,"labels":[]}"#.to_string();
        let a = Atlas::from_parts(json, &ids, &xyz, vec![0; 12], "patent\tA valve".into()).unwrap();
        assert_eq!(a.position(3), Some([-1.0, 1.0, 1.0]));
        assert_eq!(a.position(9), Some([1.0, -1.0, -1.0]));
        assert!(a.position(4).is_none());
        assert_eq!((a.len(), a.built_at), (2, 7));
    }

    #[test]
    fn rejects_files_that_disagree() {
        let (ids, xyz) = bytes(&[(3, [0, 0, 0])]);
        let json = |n, m| format!(r#"{{"n":{n},"points":{m},"titled":1,"built_at":0}}"#);
        let t = || "nasa\tA rocket".to_string();
        assert!(Atlas::from_parts(json(2, 1), &ids, &xyz, vec![0; 12], t()).is_err());
        assert!(Atlas::from_parts(json(1, 2), &ids, &xyz, vec![0; 12], t()).is_err());
        assert!(Atlas::from_parts(json(1, 1), &ids, &xyz, vec![0; 12], "a\tb\nc\td".into()).is_err());
        assert!(Atlas::from_parts(json(1, 1), &ids, &xyz, vec![0; 12], t()).is_ok());
    }
}
