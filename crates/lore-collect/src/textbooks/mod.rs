//! Open textbooks (OpenStax CNXML, Wikibooks) into a standalone LoreDb, one
//! article per section, with a `textbook_sections` side table holding the
//! book / chapter / section structure, order, subject, level and license.

pub mod mathml;
pub mod openstax_cnxml;
pub mod wikibooks;

use std::collections::HashSet;

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Serialize;

/// One section of a book, ready to insert.
pub struct Section {
    /// "openstax" or "wikibooks".
    pub source: &'static str,
    pub book: String,
    pub chapter: String,
    pub section: String,
    /// Order within the book (sortable, not dense).
    pub ord: i64,
    pub subject: String,
    /// intro | intermediate | advanced
    pub level: String,
    pub license: String,
    pub url: String,
    /// Stable unique key within the source (module path / page title).
    pub key: String,
    /// Markdown body, LaTeX kept as `$…$` / `$$…$$`.
    pub body: String,
}

#[derive(Default, Debug, Serialize)]
pub struct BuildStats {
    pub books: u64,
    pub sections: u64,
    pub math_ok: u64,
    pub math_failed: u64,
    pub stubs_skipped: u64,
    pub missing_modules: u64,
    pub parse_errors: u64,
    pub skipped_books: Vec<String>,
    pub uncurated: Vec<String>,
}

pub fn ensure_schema(db: &lore_db::LoreDb) -> Result<()> {
    db.conn().execute_batch(
        "CREATE TABLE IF NOT EXISTS textbook_sections (
            slug     TEXT PRIMARY KEY REFERENCES articles(slug),
            source   TEXT NOT NULL,
            book     TEXT NOT NULL,
            chapter  TEXT NOT NULL,
            section  TEXT NOT NULL,
            ord      INTEGER NOT NULL,
            subject  TEXT NOT NULL,
            level    TEXT NOT NULL,
            license  TEXT NOT NULL,
            url      TEXT NOT NULL,
            src_key  TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_textbook_book ON textbook_sections(source, book, ord);",
    )?;
    Ok(())
}

/// Inserts sections, choosing unique slugs, committing every `batch` rows.
pub struct Writer<'a> {
    db: &'a lore_db::LoreDb,
    used: HashSet<String>,
    pending: usize,
}

impl<'a> Writer<'a> {
    pub fn new(db: &'a lore_db::LoreDb) -> Result<Self> {
        ensure_schema(db)?;
        let mut used = HashSet::new();
        let mut st = db.conn().prepare("SELECT slug FROM articles")?;
        for s in st.query_map([], |r| r.get::<_, String>(0))? {
            used.insert(s?);
        }
        drop(st);
        db.begin_transaction()?;
        Ok(Self { db, used, pending: 0 })
    }

    pub fn write(&mut self, s: Section, stats: &mut BuildStats) -> Result<()> {
        if s.body.trim().is_empty() {
            stats.stubs_skipped += 1;
            return Ok(());
        }
        // Section titles repeat ("Introduction", "Key Terms"): qualify with the book.
        let title = if s.section == s.book { s.book.clone() } else { format!("{} ({})", s.section, s.book) };
        let base = Article::slugify(&format!("{} {}", s.book, s.section));
        let mut slug = base.clone();
        let mut n = 2;
        while !self.used.insert(slug.clone()) {
            slug = format!("{base}-{n}");
            n += 1;
        }
        let source = match s.source {
            "openstax" => Source::Openstax,
            other => Source::Other(other.to_string()),
        };
        let tokens = (s.body.len() / 4) as u32;
        let article = Article {
            slug: slug.clone(),
            title,
            body: s.body.trim().to_string(),
            stage: Stage::Raw,
            source,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![s.subject.clone()],
            quality: None,
            tokens: Some(tokens),
            created_at: Utc::now(),
        };
        self.db.upsert_article(&article)?;
        self.db.set_license(&slug, &s.license)?;
        self.db.conn().execute(
            "INSERT OR REPLACE INTO textbook_sections
             (slug, source, book, chapter, section, ord, subject, level, license, url, src_key)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            rusqlite::params![slug, s.source, s.book, s.chapter, s.section, s.ord, s.subject, s.level, s.license, s.url, s.key],
        )?;
        stats.sections += 1;
        self.pending += 1;
        if self.pending >= 2000 {
            self.db.commit()?;
            self.db.begin_transaction()?;
            self.pending = 0;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        self.db.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_article_and_side_row() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        let mut stats = BuildStats::default();
        let mut w = Writer::new(&db).unwrap();
        for _ in 0..2 {
            w.write(
                Section {
                    source: "wikibooks",
                    book: "Calculus".into(),
                    chapter: "Limits".into(),
                    section: "Introduction".into(),
                    ord: 1,
                    subject: "mathematics".into(),
                    level: "intro".into(),
                    license: "CC-BY-SA-4.0".into(),
                    url: "https://en.wikibooks.org/wiki/Calculus/Limits".into(),
                    key: "Calculus/Limits".into(),
                    body: "A limit $\\lim_{x\\to 0} f(x)$.".into(),
                },
                &mut stats,
            )
            .unwrap();
        }
        w.finish().unwrap();
        assert_eq!(stats.sections, 2);
        let a = db.get_article("calculus-introduction-2").unwrap().unwrap();
        assert_eq!(a.source.to_string(), "wikibooks");
        assert_eq!(db.license_of("calculus-introduction").unwrap().as_deref(), Some("CC-BY-SA-4.0"));
        let n: i64 = db.conn().query_row("SELECT count(*) FROM textbook_sections", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
    }
}
