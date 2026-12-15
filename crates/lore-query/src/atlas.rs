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
    #[serde(default)]
    overview: usize,
    #[serde(default)]
    tiles: usize,
}

/// One detail tile: an octree cube (corner x, y, z and edge, in -1..=1) and its
/// point count and offset, in points, into `tiles.bin`.
#[derive(Deserialize, Clone, Copy)]
pub struct Tile(pub f32, pub f32, pub f32, pub f32, pub usize, pub usize);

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
    /// Optional (atlas v2): a bigger sample drawn first, any prefix of which is
    /// a fair sample; same record layout as `sample`.
    pub overview: Option<Vec<u8>>,
    /// Optional (atlas v2): the octree tiles holding every point not in the overview.
    pub tiles: Vec<Tile>,
    /// `tiles.json` as written, served to the page unchanged.
    pub tiles_json: String,
    /// Optional: per tile, `[[index in tile, title], ...]` for its most linked-to points, as JSON.
    pub tile_names: Vec<String>,
    tiles_path: Option<std::path::PathBuf>,
    ids: Vec<u32>,
    xyz: Vec<u16>,
}

/// The first `m` records cut into blocks of `c`, each block columnar like the whole, so a
/// reader can use every block as soon as it has landed.
pub fn blocks(buf: &[u8], n: usize, m: usize, c: usize) -> Vec<u8> {
    let (m, c) = (m.min(n), c.max(1));
    let mut out = Vec::with_capacity(m * 12);
    for a in (0..m).step_by(c) {
        let b = (a + c).min(m);
        out.extend_from_slice(&buf[a * 4..b * 4]);
        out.extend_from_slice(&buf[n * 4 + a * 6..n * 4 + b * 6]);
        out.extend_from_slice(&buf[n * 10 + a..n * 10 + b]);
        out.extend_from_slice(&buf[n * 11 + a..n * 11 + b]);
    }
    out
}

/// Columnar records (n rowids, n x 3 positions, n regions, n sources) cut to their first `m`.
pub fn prefix(buf: &[u8], n: usize, m: usize) -> Vec<u8> {
    let m = m.min(n);
    let mut out = Vec::with_capacity(m * 12);
    out.extend_from_slice(&buf[..m * 4]);
    out.extend_from_slice(&buf[n * 4..n * 4 + m * 6]);
    out.extend_from_slice(&buf[n * 10..n * 10 + m]);
    out.extend_from_slice(&buf[n * 11..n * 11 + m]);
    out
}

impl Atlas {
    /// `LORE_ATLAS_DIR`, else `atlas/` next to lore.db; `None` when it holds no usable atlas.
    pub fn from_env(db_path: &str) -> Option<Self> {
        let dir = lore_core::paths::beside_db(db_path, "LORE_ATLAS_DIR", "atlas");
        if !dir.exists() {
            tracing::info!("no atlas at {}: landing page without the map", dir.display());
            return None;
        }
        let dir = dir.display().to_string();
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
        let mut a = Self::from_parts(json, &read("ids.u32")?, &read("xyz.u16")?, read("sample.bin")?, titles)?;
        let meta: Meta = serde_json::from_str(&a.json)?;
        if meta.overview > 0 {
            let ov = read("overview.bin")?;
            ensure!(ov.len() == meta.overview * 12, "overview.bin does not hold the stated points");
            a.overview = Some(ov);
        }
        if meta.tiles > 0 {
            let raw = String::from_utf8(read("tiles.json")?).context("tiles.json")?;
            let tiles: Vec<Tile> = serde_json::from_str(&raw).context("tiles.json")?;
            let total: usize = tiles.iter().map(|t| t.4).sum();
            let path = dir.join("tiles.bin");
            ensure!(tiles.len() == meta.tiles, "tiles.json does not hold the stated tiles");
            ensure!(std::fs::metadata(&path)?.len() as usize == total * 12, "tiles.bin does not hold the tiles");
            a.tiles = tiles;
            a.tiles_json = raw;
            if let Ok(b) = std::fs::read(dir.join("tilenames.json")) {
                let v: Vec<serde_json::Value> = serde_json::from_slice(&b).context("tilenames.json")?;
                ensure!(v.len() == a.tiles.len(), "tilenames.json does not match the tiles");
                a.tile_names = v.iter().map(|x| x.to_string()).collect();
            }
            a.tiles_path = Some(path);
        }
        Ok(a)
    }

    /// The points of detail tile `t`, in the overview's record layout.
    pub fn tile(&self, t: usize) -> Result<Option<Vec<u8>>> {
        use std::io::{Read, Seek, SeekFrom};
        let (Some(path), Some(tile)) = (&self.tiles_path, self.tiles.get(t)) else { return Ok(None) };
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(tile.5 as u64 * 12))?;
        let mut buf = vec![0; tile.4 * 12];
        f.read_exact(&mut buf)?;
        Ok(Some(buf))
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
        Ok(Self { json, sample, titles, built_at: meta.built_at, overview: None, tiles: vec![], tiles_json: String::new(), tile_names: vec![], tiles_path: None, ids, xyz })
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
    fn prefix_keeps_columns() {
        // two records: ids 1, 2; positions (1,2,3), (4,5,6); regions 7, 8; sources 9, 10
        let mut b = vec![];
        for i in [1u32, 2] {
            b.extend(i.to_le_bytes());
        }
        for v in [1u16, 2, 3, 4, 5, 6] {
            b.extend(v.to_le_bytes());
        }
        b.extend([7, 8, 9, 10]);
        assert_eq!(prefix(&b, 2, 1), [1, 0, 0, 0, 1, 0, 2, 0, 3, 0, 7, 9]);
        assert_eq!(prefix(&b, 2, 5), b);
        assert_eq!(blocks(&b, 2, 2, 2), b);
        assert_eq!(blocks(&b, 2, 2, 1), [1, 0, 0, 0, 1, 0, 2, 0, 3, 0, 7, 9, 2, 0, 0, 0, 4, 0, 5, 0, 6, 0, 8, 10]);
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
