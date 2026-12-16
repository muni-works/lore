//! Flat, append-only vector store for corpus-scale semantic search.
//!
//! Layout of a store directory:
//! - `meta.json`   `{ "dims": 512, "model": "..." }`
//! - `ids.u32`     article rowid per vector, ascending (append order)
//! - `bits.bin`    sign bits, `dims / 8` bytes per vector (coarse scan)
//! - `i8.bin`      int8 components, `dims` bytes per vector (rescoring)
//! - `scale.f32`   per-vector dequant scale
//!
//! Search: hamming scan over `bits.bin` (≈64 B/vector at 512 dims) in
//! parallel, then rescore the best candidates with the int8 vectors.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use memmap2::Mmap;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Meta {
    pub dims: usize,
    pub model: String,
}

fn quantize(v: &[f32]) -> (Vec<u8>, Vec<i8>, f32) {
    let mut bits = vec![0u8; v.len() / 8];
    for (i, x) in v.iter().enumerate() {
        if *x > 0.0 {
            bits[i / 8] |= 1 << (i % 8);
        }
    }
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs())).max(1e-12);
    let s = max / 127.0;
    let q = v.iter().map(|x| (x / s).round().clamp(-127.0, 127.0) as i8).collect();
    (bits, q, s)
}

// ------------------------------------------------------------------
// Writer
// ------------------------------------------------------------------

pub struct VecWriter {
    dims: usize,
    ids: BufWriter<File>,
    bits: BufWriter<File>,
    i8s: BufWriter<File>,
    scales: BufWriter<File>,
    count: u64,
    last_id: Option<u32>,
}

impl VecWriter {
    /// Open (or create) a store for appending. Truncates any partially written
    /// tail so all files agree on the vector count.
    pub fn open(dir: &Path, meta: &Meta) -> Result<Self> {
        if meta.dims % 8 != 0 {
            bail!("dims must be a multiple of 8");
        }
        std::fs::create_dir_all(dir)?;
        let mp = dir.join("meta.json");
        if mp.exists() {
            let existing: Meta = serde_json::from_slice(&std::fs::read(&mp)?)?;
            if existing != *meta {
                bail!("store at {} has {existing:?}, asked for {meta:?}", dir.display());
            }
        } else {
            std::fs::write(&mp, serde_json::to_vec_pretty(meta)?)?;
        }
        let d = meta.dims as u64;
        let files = [
            ("ids.u32", 4u64),
            ("bits.bin", d / 8),
            ("i8.bin", d),
            ("scale.f32", 4),
        ];
        let count = files
            .iter()
            .map(|(n, w)| std::fs::metadata(dir.join(n)).map(|m| m.len() / w).unwrap_or(0))
            .min()
            .unwrap_or(0);
        let open = |n: &str, w: u64| -> Result<BufWriter<File>> {
            let f = OpenOptions::new().create(true).append(true).open(dir.join(n))?;
            f.set_len(count * w)?;
            Ok(BufWriter::with_capacity(1 << 20, f))
        };
        let last_id = if count > 0 {
            let b = std::fs::read(dir.join("ids.u32"))?;
            let o = ((count - 1) * 4) as usize;
            Some(u32::from_le_bytes(b[o..o + 4].try_into()?))
        } else {
            None
        };
        Ok(Self {
            dims: meta.dims,
            ids: open("ids.u32", 4)?,
            bits: open("bits.bin", d / 8)?,
            i8s: open("i8.bin", d)?,
            scales: open("scale.f32", 4)?,
            count,
            last_id,
        })
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    /// Highest rowid written so far (resume point).
    pub fn last_id(&self) -> Option<u32> {
        self.last_id
    }

    /// Append one batch. ids must be ascending and above `last_id`.
    pub fn append(&mut self, ids: &[u32], vecs: &[Vec<f32>]) -> Result<()> {
        for (id, v) in ids.iter().zip(vecs) {
            if v.len() != self.dims {
                bail!("vector has {} dims, store has {}", v.len(), self.dims);
            }
            if self.last_id.is_some_and(|l| *id <= l) {
                bail!("ids must be ascending ({id} after {:?})", self.last_id);
            }
            let (b, q, s) = quantize(v);
            self.ids.write_all(&id.to_le_bytes())?;
            self.bits.write_all(&b)?;
            self.i8s.write_all(bytemuck_i8(&q))?;
            self.scales.write_all(&s.to_le_bytes())?;
            self.last_id = Some(*id);
            self.count += 1;
        }
        // flush the id file last so a crash never records an id without data
        self.bits.flush()?;
        self.i8s.flush()?;
        self.scales.flush()?;
        self.ids.flush()?;
        Ok(())
    }
}

fn bytemuck_i8(v: &[i8]) -> &[u8] {
    // SAFETY: i8 and u8 have identical size and alignment.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len()) }
}

// ------------------------------------------------------------------
// Reader
// ------------------------------------------------------------------

pub struct VecIndex {
    pub meta: Meta,
    pub dir: PathBuf,
    ids: Mmap,
    bits: Mmap,
    i8s: Mmap,
    scales: Mmap,
    n: usize,
}

impl VecIndex {
    pub fn open(dir: &Path) -> Result<Self> {
        let meta: Meta = serde_json::from_slice(
            &std::fs::read(dir.join("meta.json")).context("no meta.json in vector store")?,
        )?;
        let map = |n: &str| -> Result<Mmap> {
            let f = File::open(dir.join(n)).with_context(|| format!("open {n}"))?;
            // SAFETY: files are append-only; we only read within `n` vectors.
            Ok(unsafe { Mmap::map(&f)? })
        };
        let (ids, bits, i8s, scales) = (map("ids.u32")?, map("bits.bin")?, map("i8.bin")?, map("scale.f32")?);
        let d = meta.dims;
        let n = [ids.len() / 4, bits.len() / (d / 8), i8s.len() / d, scales.len() / 4]
            .into_iter()
            .min()
            .unwrap_or(0);
        Ok(Self { meta, dir: dir.to_path_buf(), ids, bits, i8s, scales, n })
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    fn id(&self, i: usize) -> u32 {
        u32::from_le_bytes(self.ids[i * 4..i * 4 + 4].try_into().unwrap())
    }

    /// Position of a rowid in the store (ids are ascending).
    pub fn position(&self, rowid: u32) -> Option<usize> {
        let (mut lo, mut hi) = (0usize, self.n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.id(mid).cmp(&rowid) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    /// Dequantized vector at a position.
    pub fn vector(&self, i: usize) -> Vec<f32> {
        let d = self.meta.dims;
        let s = f32::from_le_bytes(self.scales[i * 4..i * 4 + 4].try_into().unwrap());
        self.i8s[i * d..(i + 1) * d].iter().map(|b| (*b as i8) as f32 * s).collect()
    }

    /// Nearest neighbours of `q` (unit-length, `dims` long) as (rowid, cosine).
    pub fn search(&self, q: &[f32], k: usize, candidates: usize) -> Vec<(u32, f32)> {
        let d = self.meta.dims;
        if q.len() != d || self.n == 0 {
            return vec![];
        }
        let (qb, _, _) = quantize(q);
        let words = d / 64;
        let qw: Vec<u64> = (0..words)
            .map(|w| u64::from_le_bytes(qb[w * 8..w * 8 + 8].try_into().unwrap()))
            .collect();
        let stride = d / 8;
        let cand = candidates.max(k);

        // coarse: parallel hamming scan, each chunk keeps its own best `cand`
        let chunk = 1 << 16;
        let mut coarse: Vec<(u32, usize)> = (0..self.n.div_ceil(chunk))
            .into_par_iter()
            .flat_map_iter(|c| {
                let start = c * chunk;
                let end = (start + chunk).min(self.n);
                let mut best: Vec<(u32, usize)> = Vec::with_capacity(cand + 1);
                let mut worst = u32::MAX;
                for i in start..end {
                    let row = &self.bits[i * stride..(i + 1) * stride];
                    let mut dist = 0u32;
                    for (w, qv) in qw.iter().enumerate() {
                        let x = u64::from_le_bytes(row[w * 8..w * 8 + 8].try_into().unwrap());
                        dist += (x ^ qv).count_ones();
                    }
                    if best.len() < cand || dist < worst {
                        best.push((dist, i));
                        if best.len() > cand * 2 {
                            best.select_nth_unstable(cand - 1);
                            best.truncate(cand);
                            worst = best.iter().map(|b| b.0).max().unwrap_or(u32::MAX);
                        }
                    }
                }
                best
            })
            .collect();
        if coarse.len() > cand {
            coarse.select_nth_unstable(cand - 1);
            coarse.truncate(cand);
        }

        // fine: rescore with int8 vectors
        let mut scored: Vec<(u32, f32)> = coarse
            .into_iter()
            .map(|(_, i)| {
                let s = f32::from_le_bytes(self.scales[i * 4..i * 4 + 4].try_into().unwrap());
                let row = &self.i8s[i * d..(i + 1) * d];
                let dot: f32 = row.iter().zip(q).map(|(b, x)| (*b as i8) as f32 * x).sum();
                (self.id(i), dot * s)
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(k);
        scored
    }
}

/// Copy some rows of the store at `src` into a new store at `dst`, byte for
/// byte (no requantising), with each kept row's id rewritten. `remap` maps an
/// old rowid to its new one, or to `None` to leave the row out; the new ids
/// must come out ascending. `dst` must not hold a store yet. Returns how many
/// rows were copied.
pub fn copy_subset(src: &Path, dst: &Path, mut remap: impl FnMut(u32) -> Option<u32>) -> Result<u64> {
    let idx = VecIndex::open(src)?;
    let d = idx.meta.dims;
    std::fs::create_dir_all(dst)?;
    if dst.join("ids.u32").exists() {
        bail!("{} already holds a vector store", dst.display());
    }
    std::fs::write(dst.join("meta.json"), serde_json::to_vec_pretty(&idx.meta)?)?;
    let create = |n: &str| -> Result<BufWriter<File>> {
        Ok(BufWriter::with_capacity(1 << 20, File::create(dst.join(n)).with_context(|| format!("create {n}"))?))
    };
    let (mut ids, mut bits, mut i8s, mut scales) = (create("ids.u32")?, create("bits.bin")?, create("i8.bin")?, create("scale.f32")?);
    let (stride, mut n, mut last) = (d / 8, 0u64, None::<u32>);
    for i in 0..idx.n {
        let Some(new) = remap(idx.id(i)) else { continue };
        if last.is_some_and(|l| new <= l) {
            bail!("remapped ids must be ascending ({new} after {last:?})");
        }
        ids.write_all(&new.to_le_bytes())?;
        bits.write_all(&idx.bits[i * stride..(i + 1) * stride])?;
        i8s.write_all(&idx.i8s[i * d..(i + 1) * d])?;
        scales.write_all(&idx.scales[i * 4..i * 4 + 4])?;
        last = Some(new);
        n += 1;
    }
    for mut w in [bits, i8s, scales, ids] {
        w.flush()?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_subset_keeps_bytes_and_remaps_ids() {
        let base = std::env::temp_dir().join(format!("lore-vec-subset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (src, dst) = (base.join("src"), base.join("dst"));
        let meta = Meta { dims: 64, model: "t".into() };
        let ids: Vec<u32> = (1..=100).collect();
        let vecs: Vec<Vec<f32>> = ids.iter().map(|i| unit(*i as u64, 64)).collect();
        VecWriter::open(&src, &meta).unwrap().append(&ids, &vecs).unwrap();
        // keep the even rowids, renumbered 1, 2, 3...
        let n = copy_subset(&src, &dst, |id| (id % 2 == 0).then_some(id / 2)).unwrap();
        assert_eq!(n, 50);
        let (a, b) = (VecIndex::open(&src).unwrap(), VecIndex::open(&dst).unwrap());
        assert_eq!(b.len(), 50);
        assert_eq!(b.meta, a.meta);
        for new in 1..=50u32 {
            let (i, j) = (a.position(new * 2).unwrap(), b.position(new).unwrap());
            assert_eq!(a.vector(i), b.vector(j));
            assert_eq!(a.bits[i * 8..(i + 1) * 8], b.bits[j * 8..(j + 1) * 8]);
        }
        assert!(copy_subset(&src, &dst, Some).is_err(), "refuses to overwrite a store");
        assert!(copy_subset(&src, &base.join("bad"), |id| Some(1000 - id)).is_err(), "ids must ascend");
        std::fs::remove_dir_all(&base).unwrap();
    }

    fn unit(seed: u64, d: usize) -> Vec<f32> {
        let mut x = seed.wrapping_mul(0x9E3779B97F4A7C15) | 1;
        let v: Vec<f32> = (0..d)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % 2000) as f32 / 1000.0 - 1.0
            })
            .collect();
        let n = v.iter().map(|a| a * a).sum::<f32>().sqrt();
        v.into_iter().map(|a| a / n).collect()
    }

    #[test]
    fn roundtrip_and_search() {
        let dir = std::env::temp_dir().join(format!("lore-vec-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let meta = Meta { dims: 128, model: "t".into() };
        {
            let mut w = VecWriter::open(&dir, &meta).unwrap();
            let ids: Vec<u32> = (1..=500).map(|i| i * 3).collect();
            let vecs: Vec<Vec<f32>> = ids.iter().map(|i| unit(*i as u64, 128)).collect();
            w.append(&ids[..250], &vecs[..250]).unwrap();
            w.append(&ids[250..], &vecs[250..]).unwrap();
        }
        // reopen resumes
        let w = VecWriter::open(&dir, &meta).unwrap();
        assert_eq!(w.count(), 500);
        assert_eq!(w.last_id(), Some(1500));
        drop(w);

        let idx = VecIndex::open(&dir).unwrap();
        assert_eq!(idx.len(), 500);
        assert_eq!(idx.position(300), Some(99));
        assert_eq!(idx.position(301), None);
        let q = unit(42 * 3, 128);
        let hits = idx.search(&q, 5, 50);
        assert_eq!(hits[0].0, 126);
        assert!(hits[0].1 > 0.98);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
