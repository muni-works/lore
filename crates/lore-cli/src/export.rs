//! Streaming training-corpus export (jsonl, txt, level pairs).
//!
//! Rows are pulled one at a time from SQLite and written straight out; the
//! corpus is never held in memory.

use std::io::Write;

use lore_db::{ExportFilter, ExportRow, LoreDb};
use serde_json::json;

#[derive(Debug, Clone, Default)]
pub struct ExportOpts {
    pub filter: ExportFilter,
    /// License allow list (exact identifiers); `None` means all.
    pub licenses: Option<Vec<String>>,
    /// Fraction of roots assigned to the `val` split.
    pub val_frac: f64,
    /// Stop after this many records.
    pub limit: Option<u64>,
}

impl ExportOpts {
    fn license_ok(&self, license: &str) -> bool {
        self.licenses
            .as_ref()
            .is_none_or(|ls| ls.iter().any(|l| l == license))
    }
}

/// Split key: the root of the article's family, so an original and its
/// rewrites always land in the same split.
fn root(row: &ExportRow) -> &str {
    row.parent_slug.as_deref().unwrap_or(&row.slug)
}

/// Quality is stored as REAL but produced as f32; trim the f32 noise.
fn round_q(q: f64) -> f64 {
    (q * 1e4).round() / 1e4
}

/// Level of a rewrite: `compressed`, or the complexity of a leveled article.
/// Older leveled rows have no `complexity`; fall back to the slug suffix.
fn level_name(row: &ExportRow) -> &'static str {
    match (row.stage.as_str(), row.complexity) {
        ("compressed", _) => "compressed",
        (_, Some(1)) => "intro",
        (_, Some(2)) => "intermediate",
        (_, Some(3)) => "expert",
        _ => ["intro", "intermediate", "expert"]
            .into_iter()
            .find(|l| row.slug.ends_with(&format!("-{l}")))
            .unwrap_or("leveled"),
    }
}

/// Where a record goes: one writer, or one per split.
pub enum Sink<W: Write> {
    One(W),
    Split { train: W, val: W },
}

impl<W: Write> Sink<W> {
    fn write_line(&mut self, split: &str, v: &serde_json::Value) -> anyhow::Result<()> {
        let w = match self {
            Sink::One(w) => w,
            Sink::Split { train, val } => {
                if split == "val" {
                    val
                } else {
                    train
                }
            }
        };
        serde_json::to_writer(&mut *w, v)?;
        w.write_all(b"\n")?;
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        match self {
            Sink::One(w) => w.flush()?,
            Sink::Split { train, val } => {
                train.flush()?;
                val.flush()?;
            }
        }
        Ok(())
    }
}

/// One JSON object per article.
pub fn write_articles<W: Write>(
    db: &LoreDb,
    opts: &ExportOpts,
    sink: &mut Sink<W>,
) -> anyhow::Result<u64> {
    let mut n = 0u64;
    db.for_each_export_row(&opts.filter, |row| {
        if opts.limit.is_some_and(|l| n >= l) {
            return Ok(false);
        }
        if !opts.license_ok(&row.license) {
            return Ok(true);
        }
        let split = lore_core::split_for(root(&row), opts.val_frac);
        sink.write_line(
            split,
            &json!({
                "slug": row.slug,
                "title": row.title,
                "body": row.body,
                "stage": row.stage,
                "source": row.source,
                "license": row.license,
                "quality": row.quality.map(round_q),
                "parent_slug": row.parent_slug,
                "split": split,
            }),
        )?;
        n += 1;
        Ok(true)
    })?;
    sink.flush()?;
    Ok(n)
}

/// One JSON object per (original, rewrite) pair. Quality/source/license
/// filters apply to the original; stage filters do not apply.
pub fn write_pairs<W: Write>(
    db: &LoreDb,
    opts: &ExportOpts,
    sink: &mut Sink<W>,
) -> anyhow::Result<u64> {
    let mut n = 0u64;
    let f = &opts.filter;
    db.for_each_level_pair(|orig, rw| {
        if opts.limit.is_some_and(|l| n >= l) {
            return Ok(false);
        }
        if !opts.license_ok(&orig.license)
            || f.sources
                .as_ref()
                .is_some_and(|s| !s.contains(&orig.source))
            || f.min_quality
                .is_some_and(|q| orig.quality.is_none_or(|oq| oq < q as f64))
        {
            return Ok(true);
        }
        let split = lore_core::split_for(&orig.slug, opts.val_frac);
        sink.write_line(
            split,
            &json!({
                "level": level_name(&rw),
                "license": orig.license,
                "source": orig.source,
                "split": split,
                "original": {
                    "slug": orig.slug,
                    "title": orig.title,
                    "body": orig.body,
                    "quality": orig.quality.map(round_q),
                },
                "rewritten": {
                    "slug": rw.slug,
                    "title": rw.title,
                    "body": rw.body,
                    "stage": rw.stage,
                    "quality": rw.quality.map(round_q),
                },
            }),
        )?;
        n += 1;
        Ok(true)
    })?;
    sink.flush()?;
    Ok(n)
}

/// Plain text: `--- slug ---` header then body.
pub fn write_txt<W: Write>(db: &LoreDb, opts: &ExportOpts, w: &mut W) -> anyhow::Result<u64> {
    let mut n = 0u64;
    db.for_each_export_row(&opts.filter, |row| {
        if opts.limit.is_some_and(|l| n >= l) {
            return Ok(false);
        }
        if !opts.license_ok(&row.license) {
            return Ok(true);
        }
        writeln!(w, "--- {} ---\n{}\n", row.slug, row.body)?;
        n += 1;
        Ok(true)
    })?;
    w.flush()?;
    Ok(n)
}

/// Open the output sink. With `split_files`, `out.jsonl` becomes
/// `out.train.jsonl` + `out.val.jsonl`.
pub fn open_sink(
    output: &str,
    split_files: bool,
) -> anyhow::Result<Sink<std::io::BufWriter<std::fs::File>>> {
    let open =
        |p: &str| -> anyhow::Result<_> { Ok(std::io::BufWriter::new(std::fs::File::create(p)?)) };
    if !split_files {
        return Ok(Sink::One(open(output)?));
    }
    let stem = output.strip_suffix(".jsonl").unwrap_or(output);
    Ok(Sink::Split {
        train: open(&format!("{stem}.train.jsonl"))?,
        val: open(&format!("{stem}.val.jsonl"))?,
    })
}

pub fn split_list(s: Option<&str>) -> Option<Vec<String>> {
    s.map(|s| {
        s.split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lore_core::{Article, Complexity, Source, Stage};

    fn art(
        slug: &str,
        stage: Stage,
        source: Source,
        parent: Option<&str>,
        q: Option<f32>,
    ) -> Article {
        Article {
            slug: slug.into(),
            title: slug.into(),
            body: format!("body of {slug}"),
            stage,
            source,
            parent_slug: parent.map(String::from),
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: q,
            tokens: None,
            created_at: Utc::now(),
        }
    }

    fn fixture() -> LoreDb {
        let db = LoreDb::open_memory().unwrap();
        db.upsert_article(&art(
            "wiki-a",
            Stage::Raw,
            Source::Wikipedia,
            None,
            Some(0.9),
        ))
        .unwrap();
        db.upsert_article(&art("nasa-b", Stage::Raw, Source::Nasa, None, Some(0.4)))
            .unwrap();
        db.upsert_article(&art("arx-c", Stage::Raw, Source::Arxiv, None, Some(0.8)))
            .unwrap();
        db.set_license("arx-c", "CC-BY-4.0").unwrap();
        db.upsert_article(&art("arx-d", Stage::Raw, Source::Arxiv, None, None))
            .unwrap();
        db.upsert_article(&art(
            "wiki-a-compressed",
            Stage::Compressed,
            Source::Wikipedia,
            Some("wiki-a"),
            None,
        ))
        .unwrap();
        let mut lv = art(
            "arx-c-intro",
            Stage::Leveled,
            Source::Arxiv,
            Some("arx-c"),
            None,
        );
        lv.complexity = Some(Complexity::Intro);
        db.upsert_article(&lv).unwrap();
        db.upsert_article(&art(
            "wiki-a-expert",
            Stage::Leveled,
            Source::Wikipedia,
            Some("wiki-a"),
            Some(0.912345678),
        ))
        .unwrap();
        db.upsert_article(&art(
            "orphan-leveled",
            Stage::Leveled,
            Source::Nasa,
            Some("missing"),
            None,
        ))
        .unwrap();
        db
    }

    fn lines(buf: Vec<u8>) -> Vec<serde_json::Value> {
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn run(db: &LoreDb, opts: &ExportOpts) -> Vec<serde_json::Value> {
        let mut sink = Sink::One(Vec::new());
        write_articles(db, opts, &mut sink).unwrap();
        let Sink::One(buf) = sink else { unreachable!() };
        lines(buf)
    }

    fn slugs(v: &[serde_json::Value]) -> Vec<String> {
        let mut s: Vec<String> = v
            .iter()
            .map(|r| r["slug"].as_str().unwrap().to_string())
            .collect();
        s.sort();
        s
    }

    #[test]
    fn exports_all_with_licenses() {
        let db = fixture();
        let out = run(&db, &ExportOpts::default());
        let by = |s: &str| out.iter().find(|r| r["slug"] == s).unwrap().clone();
        assert_eq!(out.len(), 8);
        assert_eq!(by("wiki-a-expert")["quality"], 0.9123);
        assert_eq!(by("wiki-a")["license"], "CC-BY-SA-4.0");
        assert_eq!(by("nasa-b")["license"], "LicenseRef-public-domain");
        assert_eq!(by("arx-c")["license"], "CC-BY-4.0");
        assert_eq!(by("arx-d")["license"], "LicenseRef-arxiv-unknown");
        // rewrite inherits its parent's override
        assert_eq!(by("arx-c-intro")["license"], "CC-BY-4.0");
        assert_eq!(by("arx-c-intro")["parent_slug"], "arx-c");
        for k in [
            "slug",
            "title",
            "body",
            "stage",
            "source",
            "license",
            "quality",
            "parent_slug",
            "split",
        ] {
            assert!(by("wiki-a").get(k).is_some(), "missing {k}");
        }
    }

    #[test]
    fn filters() {
        let db = fixture();
        let o = |f: ExportFilter, licenses: Option<Vec<String>>| ExportOpts {
            filter: f,
            licenses,
            ..Default::default()
        };

        let q = run(
            &db,
            &o(
                ExportFilter {
                    min_quality: Some(0.5),
                    ..Default::default()
                },
                None,
            ),
        );
        assert_eq!(slugs(&q), ["arx-c", "wiki-a", "wiki-a-expert"]);

        let st = run(
            &db,
            &o(
                ExportFilter {
                    stages: vec![Stage::Leveled],
                    ..Default::default()
                },
                None,
            ),
        );
        assert_eq!(
            slugs(&st),
            ["arx-c-intro", "orphan-leveled", "wiki-a-expert"]
        );

        let src = run(
            &db,
            &o(
                ExportFilter {
                    sources: Some(vec!["nasa".into()]),
                    ..Default::default()
                },
                None,
            ),
        );
        assert_eq!(slugs(&src), ["nasa-b", "orphan-leveled"]);

        let lic = run(
            &db,
            &o(
                ExportFilter::default(),
                Some(vec!["CC-BY-4.0".into(), "CC-BY-SA-4.0".into()]),
            ),
        );
        assert_eq!(
            slugs(&lic),
            [
                "arx-c",
                "arx-c-intro",
                "wiki-a",
                "wiki-a-compressed",
                "wiki-a-expert"
            ]
        );

        let lim = run(
            &db,
            &ExportOpts {
                limit: Some(2),
                ..Default::default()
            },
        );
        assert_eq!(lim.len(), 2);
    }

    #[test]
    fn split_is_deterministic_and_family_aligned() {
        let db = fixture();
        let opts = ExportOpts {
            val_frac: 0.5,
            ..Default::default()
        };
        let a = run(&db, &opts);
        let b = run(&db, &opts);
        assert_eq!(a, b);
        let split = |s: &str| a.iter().find(|r| r["slug"] == s).unwrap()["split"].clone();
        assert_eq!(split("arx-c"), split("arx-c-intro"));
        assert_eq!(split("wiki-a"), split("wiki-a-compressed"));

        let mut sink = Sink::Split {
            train: Vec::new(),
            val: Vec::new(),
        };
        write_articles(&db, &opts, &mut sink).unwrap();
        let Sink::Split { train, val } = sink else {
            unreachable!()
        };
        let (train, val) = (lines(train), lines(val));
        assert_eq!(train.len() + val.len(), 8);
        assert!(train.iter().all(|r| r["split"] == "train"));
        assert!(val.iter().all(|r| r["split"] == "val"));
    }

    #[test]
    fn pairs() {
        let db = fixture();
        let mut sink = Sink::One(Vec::new());
        let n = write_pairs(&db, &ExportOpts::default(), &mut sink).unwrap();
        let Sink::One(buf) = sink else { unreachable!() };
        let out = lines(buf);
        assert_eq!(n, 3); // orphan skipped
        let e = out
            .iter()
            .find(|r| r["rewritten"]["slug"] == "wiki-a-expert")
            .unwrap();
        assert_eq!(e["level"], "expert"); // from slug suffix, no complexity
        let p = out
            .iter()
            .find(|r| r["original"]["slug"] == "arx-c")
            .unwrap();
        assert_eq!(p["level"], "intro");
        assert_eq!(p["license"], "CC-BY-4.0");
        assert_eq!(p["rewritten"]["slug"], "arx-c-intro");
        assert_eq!(p["original"]["body"], "body of arx-c");
        let c = out
            .iter()
            .find(|r| r["original"]["slug"] == "wiki-a")
            .unwrap();
        assert_eq!(c["level"], "compressed");

        let mut sink = Sink::One(Vec::new());
        let opts = ExportOpts {
            licenses: Some(vec!["CC-BY-SA-4.0".into()]),
            ..Default::default()
        };
        assert_eq!(write_pairs(&db, &opts, &mut sink).unwrap(), 2);
    }

    #[test]
    fn readonly_db_without_license_column() {
        // A db created before the migration has no license column; export
        // must fall back to source defaults instead of failing.
        let dir = std::env::temp_dir().join(format!("lore-export-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.db");
        let _ = std::fs::remove_file(&path);
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE articles (slug TEXT PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL,
                  stage TEXT NOT NULL, source TEXT NOT NULL, parent_slug TEXT, parent2_slug TEXT,
                  complexity INTEGER, domains TEXT NOT NULL DEFAULT '[]', quality REAL, tokens INTEGER,
                  created_at TEXT NOT NULL);
                 INSERT INTO articles VALUES ('w','w','b','raw','wikipedia',NULL,NULL,NULL,'[]',0.5,NULL,'2024-01-01T00:00:00Z');
                 INSERT INTO articles VALUES ('w-c','w','b','compressed','wikipedia','w',NULL,NULL,'[]',NULL,NULL,'2024-01-01T00:00:00Z');",
            )
            .unwrap();
        }
        let db = LoreDb::open_readonly(path.to_str().unwrap()).unwrap();
        let out = run(&db, &ExportOpts::default());
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|r| r["license"] == "CC-BY-SA-4.0"));
        let mut sink = Sink::One(Vec::new());
        assert_eq!(
            write_pairs(&db, &ExportOpts::default(), &mut sink).unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
