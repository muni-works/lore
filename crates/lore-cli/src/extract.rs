//! `lore pack extract`: the articles of some sources (and their vectors) out
//! of a multi-source corpus, into a fresh dir that `lore pack build` can pack.
//!
//! The source corpus is only ever opened read-only (immutable). The new
//! `lore.db` gets its schema from `LoreDb::open`, then exactly one table is
//! filled, `articles`, row by row through the `source` index, with new rowids
//! 1..n in the old rowid order; the FTS index is rebuilt once at the end.
//! Entities, embedding blobs and links tables stay empty. Reading-level
//! rewrites carry their parent's `source`, so the same index finds them; one
//! is kept only when its parents are in the pack too. The vector store is the
//! matching subset of `<from>/vec`, byte for byte, with ids remapped.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use lore_db::LoreDb;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

/// The `articles` columns copied, in order (`license` last: older dbs lack it).
const COLUMNS: &[&str] = &[
    "slug", "title", "body", "stage", "source", "parent_slug", "parent2_slug", "complexity", "domains", "quality", "tokens",
    "created_at", "license",
];

/// What an extract wrote, also saved as `extract.json` in the new dir.
#[derive(Debug, Default, Serialize)]
pub struct Stats {
    pub sources: Vec<String>,
    /// Rows copied.
    pub articles: u64,
    /// Rows copied per `stage`.
    pub by_stage: BTreeMap<String, u64>,
    /// Rewrites of these sources left out because a parent is not in the pack.
    pub rewrites_dropped: u64,
    /// Vectors copied, and copied rows that had none.
    pub vectors: u64,
    pub without_vector: u64,
    pub seconds: f64,
}

/// Extract `sources` from the corpus dir `from` (holding `lore.db`, optionally
/// `vec/`) into `out`, which must not exist yet. Builds in a sibling temp dir
/// and renames it into place when complete, so `out` existing means done.
pub fn extract(from: &Path, sources: &[String], out: &Path) -> Result<Stats> {
    let t0 = Instant::now();
    if sources.is_empty() {
        bail!("name at least one --source");
    }
    if out.exists() {
        bail!("{} already exists; extract writes a new dir", out.display());
    }
    let src_path = from.join("lore.db");
    let src = LoreDb::open_readonly(src_path.to_str().context("non-UTF-8 path")?)
        .with_context(|| format!("open {}", src_path.display()))?;
    let src = src.conn();

    let keep = rowids(src, sources)?;
    let mut stats = Stats { sources: sources.to_vec(), rewrites_dropped: keep.1, ..Default::default() };
    let keep = keep.0;
    eprintln!("extract: {} rows of {} ({} rewrites dropped)", keep.len(), sources.join(", "), stats.rewrites_dropped);

    let name = out.file_name().context("--out has no file name")?.to_string_lossy().into_owned();
    let tmp = out.with_file_name(format!(".{name}.extract-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    let db_path = tmp.join("lore.db");
    copy_articles(src, &db_path, &keep, &mut stats)?;

    let vec_src = from.join("vec");
    if vec_src.join("meta.json").exists() {
        let t = Instant::now();
        stats.vectors = lore_embed::vecstore::copy_subset(&vec_src, &tmp.join("vec"), |id| {
            keep.binary_search(&id).ok().map(|p| p as u32 + 1)
        })?;
        stats.without_vector = stats.articles - stats.vectors;
        eprintln!("extract: {} vectors ({} rows without one) in {:.0}s", stats.vectors, stats.without_vector, t.elapsed().as_secs_f64());
    }
    stats.seconds = t0.elapsed().as_secs_f64();
    fs::write(tmp.join("extract.json"), serde_json::to_vec_pretty(&stats)?)?;
    fs::rename(&tmp, out).with_context(|| format!("rename into {}", out.display()))?;
    eprintln!("extract: wrote {} in {:.0}s", out.display(), stats.seconds);
    Ok(stats)
}

/// Old rowids to copy, ascending, and how many rewrites were dropped.
fn rowids(src: &rusqlite::Connection, sources: &[String]) -> Result<(Vec<u32>, u64)> {
    let mut ids = Vec::new();
    for s in sources {
        // covering index scan: no table pages read
        let mut st = src.prepare("SELECT rowid FROM articles INDEXED BY idx_articles_source WHERE source = ?1")?;
        for r in st.query_map([s], |r| r.get::<_, i64>(0))? {
            ids.push(u32::try_from(r?).context("rowid over u32")?);
        }
    }
    ids.sort_unstable();
    ids.dedup();

    // Rewrites: the few rows with a parent. Only non-raw stages hold them, so
    // walk those through the stage index rather than every row of the source.
    let stages: Vec<String> = src
        .prepare("SELECT DISTINCT stage FROM articles INDEXED BY idx_articles_stage")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut parent_of: HashMap<u32, (Option<String>, Option<String>)> = HashMap::new();
    for stage in stages.iter().filter(|s| *s != "raw") {
        let mut st = src.prepare(
            "SELECT rowid, source, parent_slug, parent2_slug FROM articles INDEXED BY idx_articles_stage WHERE stage = ?1",
        )?;
        let mut rows = st.query([stage])?;
        while let Some(r) = rows.next()? {
            let source: String = r.get(1)?;
            if sources.contains(&source) {
                parent_of.insert(r.get::<_, i64>(0)? as u32, (r.get(2)?, r.get(3)?));
            }
        }
    }
    // a rewrite stays when every parent is a kept row (parents may be rewrites too)
    let mut by_slug = src.prepare("SELECT rowid FROM articles WHERE slug = ?1")?;
    let mut memo: HashMap<u32, bool> = HashMap::new();
    fn kept(
        id: u32,
        depth: u32,
        ids: &[u32],
        parent_of: &HashMap<u32, (Option<String>, Option<String>)>,
        by_slug: &mut rusqlite::Statement,
        memo: &mut HashMap<u32, bool>,
    ) -> Result<bool> {
        if let Some(k) = memo.get(&id) {
            return Ok(*k);
        }
        let k = if ids.binary_search(&id).is_err() || depth > 8 {
            false
        } else if let Some((p1, p2)) = parent_of.get(&id) {
            let mut ok = true;
            for p in [p1, p2].into_iter().flatten() {
                let pid = by_slug.query_row([p], |r| r.get::<_, i64>(0)).optional()?;
                ok &= match pid {
                    Some(pid) => kept(pid as u32, depth + 1, ids, parent_of, by_slug, memo)?,
                    None => false,
                };
            }
            ok
        } else {
            true
        };
        memo.insert(id, k);
        Ok(k)
    }
    let mut drop = Vec::new();
    for &id in parent_of.keys() {
        if !kept(id, 0, &ids, &parent_of, &mut by_slug, &mut memo)? && ids.binary_search(&id).is_ok() {
            drop.push(id);
        }
    }
    let dropped = drop.len() as u64;
    drop.sort_unstable();
    ids.retain(|id| drop.binary_search(id).is_err());
    Ok((ids, dropped))
}

/// Create `db` with lore's schema and copy the rows `keep` into it as rowids 1..n.
fn copy_articles(src: &rusqlite::Connection, db: &Path, keep: &[u32], stats: &mut Stats) -> Result<()> {
    let t = Instant::now();
    let path = db.to_str().context("non-UTF-8 path")?;
    drop(LoreDb::open(path)?); // the normal constructor makes the schema
    let mut dst = rusqlite::Connection::open(db)?;
    // bulk load: no per-row FTS trigger (rebuilt once below), no journal
    dst.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; DROP TRIGGER articles_ai;")?;
    let has_license = src.prepare("SELECT license FROM articles LIMIT 0").is_ok();
    let cols = if has_license { COLUMNS } else { &COLUMNS[..COLUMNS.len() - 1] };
    let mut get = src.prepare(&format!("SELECT {} FROM articles WHERE rowid = ?1", cols.join(", ")))?;
    let tx = dst.transaction()?;
    {
        let marks: Vec<String> = (2..=cols.len() + 1).map(|i| format!("?{i}")).collect();
        let mut put = tx.prepare(&format!(
            "INSERT INTO articles (rowid, {}) VALUES (?1, {})",
            cols.join(", "),
            marks.join(", ")
        ))?;
        let stage_col = cols.iter().position(|c| *c == "stage").expect("stage column");
        for (i, &old) in keep.iter().enumerate() {
            let row: Vec<rusqlite::types::Value> = get.query_row([old], |r| {
                (0..cols.len()).map(|c| r.get::<_, rusqlite::types::Value>(c)).collect()
            })?;
            if let rusqlite::types::Value::Text(s) = &row[stage_col] {
                *stats.by_stage.entry(s.clone()).or_default() += 1;
            }
            let new = (i + 1) as i64;
            put.execute(rusqlite::params_from_iter(std::iter::once(rusqlite::types::Value::Integer(new)).chain(row)))?;
            if (i + 1) % 500_000 == 0 {
                eprintln!("  {} rows ({:.0}s)", i + 1, t.elapsed().as_secs_f64());
            }
        }
    }
    tx.commit()?;
    stats.articles = keep.len() as u64;
    eprintln!("extract: copied {} rows in {:.0}s; rebuilding the FTS index", stats.articles, t.elapsed().as_secs_f64());
    dst.execute_batch("INSERT INTO articles_fts(articles_fts) VALUES('rebuild');")?;
    drop(dst);
    // reopening through LoreDb puts the insert trigger back; then leave a
    // plain rollback-journal db, as `pack build` and immutable readers want
    let d = LoreDb::open(path)?;
    let mode: String = d.conn().query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        bail!("{path}: could not leave WAL mode (got {mode})");
    }
    let n: i64 = d.conn().query_row("SELECT count(*) FROM articles", params![], |r| r.get(0))?;
    if n as u64 != stats.articles {
        bail!("{path}: wrote {n} rows, expected {}", stats.articles);
    }
    eprintln!("extract: lore.db done in {:.0}s", t.elapsed().as_secs_f64());
    Ok(())
}

/// `lore pack extract` entry point.
pub fn run(from: &str, sources: &[String], out: &str) -> Result<()> {
    let stats = extract(Path::new(from), sources, &PathBuf::from(out))?;
    println!("{}", serde_json::to_string_pretty(&stats)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lore_core::{Article, Source, Stage};
    use lore_embed::vecstore::{Meta, VecIndex, VecWriter};

    fn art(slug: &str, source: Source, stage: Stage, parent: Option<&str>) -> Article {
        Article {
            slug: slug.into(),
            title: format!("Title {slug}"),
            body: format!("body of {slug} about rockets"),
            stage,
            source,
            parent_slug: parent.map(str::to_string),
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: Some(0.5),
            tokens: Some(5),
            created_at: Utc::now(),
        }
    }

    fn unit(seed: u32) -> Vec<f32> {
        let v: Vec<f32> = (0..64).map(|i| ((seed * 31 + i * 7) % 17) as f32 - 8.0).collect();
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
        v.into_iter().map(|x| x / n).collect()
    }

    #[test]
    fn extracts_one_source_with_rewrites_and_vectors() {
        let base = std::env::temp_dir().join(format!("lore-extract-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let from = base.join("corpus");
        fs::create_dir_all(&from).unwrap();
        let db = LoreDb::open(from.join("lore.db").to_str().unwrap()).unwrap();
        // interleave sources so rowids of the pack are not contiguous
        let rows = [
            art("w1", Source::Wikipedia, Stage::Raw, None),
            art("n1", Source::Nasa, Stage::Raw, None),
            art("w2", Source::Wikipedia, Stage::Raw, None),
            art("n2", Source::Nasa, Stage::Raw, None),
            art("n1-simple", Source::Nasa, Stage::Leveled, Some("n1")),
            art("w1-simple", Source::Wikipedia, Stage::Leveled, Some("w1")),
            art("orphan-simple", Source::Nasa, Stage::Leveled, Some("w2")),
            art("n3", Source::Nasa, Stage::Raw, None),
        ];
        for a in &rows {
            db.upsert_article(a).unwrap();
        }
        db.set_license("n2", "CC0-1.0").unwrap();
        db.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        drop(db);
        // vectors for every row but n3 (rowid 8)
        let ids: Vec<u32> = (1..=7).collect();
        VecWriter::open(&from.join("vec"), &Meta { dims: 64, model: "m".into() })
            .unwrap()
            .append(&ids, &ids.iter().map(|i| unit(*i)).collect::<Vec<_>>())
            .unwrap();

        let out = base.join("nasa");
        let st = extract(&from, &["nasa".to_string()], &out).unwrap();
        assert_eq!(st.articles, 4, "n1 n2 n1-simple n3");
        assert_eq!(st.rewrites_dropped, 1, "orphan-simple's parent is wikipedia");
        assert_eq!(st.by_stage.get("raw"), Some(&3));
        assert_eq!(st.by_stage.get("leveled"), Some(&1));
        assert_eq!((st.vectors, st.without_vector), (3, 1));
        assert!(out.join("extract.json").exists());
        assert!(!out.join("lore.db-wal").exists());

        let d = LoreDb::open_readonly(out.join("lore.db").to_str().unwrap()).unwrap();
        let slugs: Vec<(i64, String)> = d
            .conn()
            .prepare("SELECT rowid, slug FROM articles ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let want = [(1, "n1"), (2, "n2"), (3, "n1-simple"), (4, "n3")];
        assert_eq!(slugs, want.iter().map(|(i, s)| (*i, s.to_string())).collect::<Vec<_>>());
        assert_eq!(d.license_of("n2").unwrap().as_deref(), Some("CC0-1.0"), "row license kept");
        assert_eq!(d.get_article("n1-simple").unwrap().unwrap().parent_slug.as_deref(), Some("n1"));
        // FTS rebuilt and keyed by the new rowids
        let hits: Vec<i64> = d
            .conn()
            .prepare("SELECT rowid FROM articles_fts WHERE articles_fts MATCH 'rockets' ORDER BY rowid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(hits, vec![1, 2, 3, 4]);
        assert_eq!(d.count_embeddings().unwrap(), 0);
        // the insert trigger is back
        let trig: i64 = d
            .conn()
            .query_row("SELECT count(*) FROM sqlite_master WHERE type='trigger' AND name='articles_ai'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(trig, 1);

        // vectors: old rowids 2, 4, 5 became 1, 2, 3 with the same bytes
        let (a, b) = (VecIndex::open(&from.join("vec")).unwrap(), VecIndex::open(&out.join("vec")).unwrap());
        assert_eq!(b.len(), 3);
        for (old, new) in [(2, 1), (4, 2), (5, 3)] {
            assert_eq!(a.vector(a.position(old).unwrap()), b.vector(b.position(new).unwrap()));
        }
        assert!(b.position(4).is_none());

        assert!(extract(&from, &["nasa".to_string()], &out).is_err(), "never overwrites");
        fs::remove_dir_all(&base).unwrap();
    }
}
