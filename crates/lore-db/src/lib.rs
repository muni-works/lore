use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, ArticleLink, Entity, LinkRelation, Stage};
use rusqlite::{params, Connection, OptionalExtension};
use tracing::instrument;

/// Filter for streaming exports.
#[derive(Debug, Clone, Default)]
pub struct ExportFilter {
    /// Stages to include; empty means all.
    pub stages: Vec<Stage>,
    /// Source allow list; `None` means all.
    pub sources: Option<Vec<String>>,
    /// Minimum quality; rows with NULL quality are excluded when set.
    pub min_quality: Option<f32>,
}

/// One article as seen by the exporter, with its effective license resolved.
#[derive(Debug, Clone)]
pub struct ExportRow {
    pub slug: String,
    pub title: String,
    pub body: String,
    pub stage: String,
    pub source: String,
    pub license: String,
    pub quality: Option<f64>,
    pub parent_slug: Option<String>,
    pub complexity: Option<i64>,
}

/// Handle to the lore SQLite database.
pub struct LoreDb {
    conn: Connection,
}

impl LoreDb {
    /// Open or create the database at the given path.
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    /// Open an existing database strictly read-only (immutable, no migration,
    /// no WAL/shm files). Safe on a read-only bind mount.
    pub fn open_readonly(path: &str) -> Result<Self> {
        use rusqlite::OpenFlags;
        let uri = format!("file:{path}?immutable=1");
        let conn = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Ok(Self { conn })
    }

    /// Open an in-memory database (for tests).
    pub fn open_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS articles (
                slug        TEXT PRIMARY KEY,
                title       TEXT NOT NULL,
                body        TEXT NOT NULL,
                stage       TEXT NOT NULL,
                source      TEXT NOT NULL,
                parent_slug TEXT,
                parent2_slug TEXT,
                complexity  INTEGER,
                domains     TEXT NOT NULL DEFAULT '[]',
                quality     REAL,
                tokens      INTEGER,
                created_at  TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS entities (
                id          TEXT PRIMARY KEY,
                name        TEXT NOT NULL,
                domain      TEXT,
                frequency   INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS article_entities (
                article_slug TEXT NOT NULL REFERENCES articles(slug),
                entity_id    TEXT NOT NULL REFERENCES entities(id),
                PRIMARY KEY (article_slug, entity_id)
            );

            CREATE TABLE IF NOT EXISTS article_links (
                src_slug    TEXT NOT NULL REFERENCES articles(slug),
                dst_slug    TEXT NOT NULL REFERENCES articles(slug),
                relation    TEXT NOT NULL,
                PRIMARY KEY (src_slug, dst_slug, relation)
            );

            CREATE TABLE IF NOT EXISTS entity_edges (
                src_id      TEXT NOT NULL REFERENCES entities(id),
                dst_id      TEXT NOT NULL REFERENCES entities(id),
                weight      REAL NOT NULL DEFAULT 1.0,
                PRIMARY KEY (src_id, dst_id)
            );

            CREATE TABLE IF NOT EXISTS article_embeddings (
                slug        TEXT PRIMARY KEY REFERENCES articles(slug),
                embedding   BLOB NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_articles_stage ON articles(stage);
            CREATE INDEX IF NOT EXISTS idx_articles_source ON articles(source);
            CREATE INDEX IF NOT EXISTS idx_articles_quality ON articles(quality);
            CREATE INDEX IF NOT EXISTS idx_article_links_dst ON article_links(dst_slug);
            CREATE INDEX IF NOT EXISTS idx_entity_edges_dst ON entity_edges(dst_id);
            ",
        )?;

        // FTS5 index — ignore error if already exists.
        let _ = self.conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS articles_fts USING fts5(
                title, body, content=articles, content_rowid=rowid
            );",
        );

        // FTS5 sync triggers.
        self.conn.execute_batch(
            "
            CREATE TRIGGER IF NOT EXISTS articles_ai AFTER INSERT ON articles BEGIN
                INSERT INTO articles_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
            END;
            CREATE TRIGGER IF NOT EXISTS articles_ad AFTER DELETE ON articles BEGIN
                INSERT INTO articles_fts(articles_fts, rowid, title, body) VALUES('delete', old.rowid, old.title, old.body);
            END;
            CREATE TRIGGER IF NOT EXISTS articles_au AFTER UPDATE ON articles BEGIN
                INSERT INTO articles_fts(articles_fts, rowid, title, body) VALUES('delete', old.rowid, old.title, old.body);
                INSERT INTO articles_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
            END;
            ",
        )?;

        // Per-row license override (nullable; default is derived from `source`
        // in code). ADD COLUMN on a nullable column is a schema-only change.
        if !self.has_column("articles", "license")? {
            self.conn.execute_batch("ALTER TABLE articles ADD COLUMN license TEXT")?;
        }

        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let mut stmt = self.conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            if name == column {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Set the per-row license override. Call after `upsert_article`
    /// (which replaces the row and clears any override).
    pub fn set_license(&self, slug: &str, license: &str) -> Result<()> {
        self.conn
            .execute("UPDATE articles SET license = ?2 WHERE slug = ?1", params![slug, license])?;
        Ok(())
    }

    /// Effective license of one article (override, else parent's, else source default).
    pub fn license_of(&self, slug: &str) -> Result<Option<String>> {
        let lic_col = self.license_col()?;
        let sql = format!("SELECT source, {lic_col}, parent_slug FROM articles WHERE slug = ?1");
        let row: Option<(String, Option<String>, Option<String>)> = self
            .conn
            .query_row(&sql, params![slug], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let Some((source, lic, parent)) = row else { return Ok(None) };
        if lic.is_some() {
            return Ok(Some(lore_core::effective_license(&source, lic.as_deref())));
        }
        // Rewrites inherit their parent's override (synth copies `source` only).
        if let Some(p) = parent {
            if let Some((psrc, Some(plic))) = self
                .conn
                .query_row(&format!("SELECT source, {lic_col} FROM articles WHERE slug = ?1"), params![p], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .optional()?
            {
                return Ok(Some(lore_core::effective_license(&psrc, Some(&plic))));
            }
        }
        Ok(Some(lore_core::effective_license(&source, None)))
    }

    /// `license` if the column exists, else `NULL` (read-only dbs that were
    /// never migrated).
    fn license_col(&self) -> Result<&'static str> {
        Ok(if self.has_column("articles", "license")? { "license" } else { "NULL" })
    }

    /// Stream articles for export, one row at a time, in rowid order of the
    /// chosen index (no ORDER BY, no buffering). `f` returns `false` to stop.
    /// `min_quality` excludes rows with NULL quality.
    pub fn for_each_export_row(
        &self,
        filter: &ExportFilter,
        mut f: impl FnMut(ExportRow) -> Result<bool>,
    ) -> Result<()> {
        let lic_col = self.license_col()?;
        let mut clauses = Vec::new();
        let mut vals: Vec<rusqlite::types::Value> = Vec::new();
        let mut push_in = |col: &str, items: &[String], clauses: &mut Vec<String>| {
            let ph: Vec<String> = items
                .iter()
                .map(|v| {
                    vals.push(v.clone().into());
                    format!("?{}", vals.len())
                })
                .collect();
            clauses.push(format!("{col} IN ({})", ph.join(", ")));
        };
        if !filter.stages.is_empty() {
            let st: Vec<String> = filter.stages.iter().map(|s| s.as_str().to_string()).collect();
            push_in("stage", &st, &mut clauses);
        }
        if let Some(src) = &filter.sources {
            push_in("source", src, &mut clauses);
        }
        if let Some(q) = filter.min_quality {
            vals.push((q as f64).into());
            clauses.push(format!("quality >= ?{}", vals.len()));
        }
        let where_sql = if clauses.is_empty() { String::new() } else { format!("WHERE {}", clauses.join(" AND ")) };
        let sql = format!(
            "SELECT slug, title, body, stage, source, quality, parent_slug, complexity, {lic_col}
             FROM articles {where_sql}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut parent_stmt =
            self.conn.prepare(&format!("SELECT source, {lic_col} FROM articles WHERE slug = ?1"))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(vals))?;
        while let Some(r) = rows.next()? {
            let source: String = r.get(4)?;
            let parent_slug: Option<String> = r.get(6)?;
            let mut lic: Option<String> = r.get(8)?;
            let mut lic_source = source.clone();
            if lic.is_none() && lic_col != "NULL" {
                if let Some(p) = &parent_slug {
                    if let Some((psrc, plic)) = parent_stmt
                        .query_row(params![p], |pr| Ok((pr.get::<_, String>(0)?, pr.get::<_, Option<String>>(1)?)))
                        .optional()?
                    {
                        if plic.is_some() {
                            lic = plic;
                            lic_source = psrc;
                        }
                    }
                }
            }
            let row = ExportRow {
                slug: r.get(0)?,
                title: r.get(1)?,
                body: r.get(2)?,
                stage: r.get(3)?,
                license: lore_core::effective_license(&lic_source, lic.as_deref()),
                source,
                quality: r.get(5)?,
                parent_slug,
                complexity: r.get(7)?,
            };
            if !f(row)? {
                break;
            }
        }
        Ok(())
    }

    /// Stream (parent, child) pairs for compressed/leveled rewrites. Children
    /// come from the stage index; parents are fetched by primary key.
    /// Children whose parent is missing are skipped.
    pub fn for_each_level_pair(&self, mut f: impl FnMut(ExportRow, ExportRow) -> Result<bool>) -> Result<()> {
        let filter = ExportFilter {
            stages: vec![Stage::Compressed, Stage::Leveled],
            ..Default::default()
        };
        let lic_col = self.license_col()?;
        let mut parent_stmt = self.conn.prepare(&format!(
            "SELECT slug, title, body, stage, source, quality, parent_slug, complexity, {lic_col}
             FROM articles WHERE slug = ?1"
        ))?;
        let mut err: Option<anyhow::Error> = None;
        self.for_each_export_row(&filter, |child| {
            let Some(p) = child.parent_slug.clone() else { return Ok(true) };
            let parent = parent_stmt
                .query_row(params![p], |r| {
                    let source: String = r.get(4)?;
                    let lic: Option<String> = r.get(8)?;
                    Ok(ExportRow {
                        slug: r.get(0)?,
                        title: r.get(1)?,
                        body: r.get(2)?,
                        stage: r.get(3)?,
                        license: lore_core::effective_license(&source, lic.as_deref()),
                        source,
                        quality: r.get(5)?,
                        parent_slug: r.get(6)?,
                        complexity: r.get(7)?,
                    })
                })
                .optional();
            match parent {
                Ok(Some(parent)) => f(parent, child),
                Ok(None) => Ok(true),
                Err(e) => {
                    err = Some(e.into());
                    Ok(false)
                }
            }
        })?;
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Insert or replace an article.
    #[instrument(skip(self, article), fields(slug = %article.slug))]
    pub fn upsert_article(&self, article: &Article) -> Result<()> {
        let domains_json = serde_json::to_string(&article.domains)?;
        let complexity = article.complexity.map(|c| c as i32);
        self.conn.execute(
            "INSERT OR REPLACE INTO articles
             (slug, title, body, stage, source, parent_slug, parent2_slug,
              complexity, domains, quality, tokens, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                article.slug,
                article.title,
                article.body,
                article.stage.as_str(),
                article.source.to_string(),
                article.parent_slug,
                article.parent2_slug,
                complexity,
                domains_json,
                article.quality,
                article.tokens,
                article.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Get an article by slug.
    pub fn get_article(&self, slug: &str) -> Result<Option<Article>> {
        let mut stmt = self.conn.prepare(
            "SELECT slug, title, body, stage, source, parent_slug, parent2_slug,
                    complexity, domains, quality, tokens, created_at
             FROM articles WHERE slug = ?1",
        )?;

        let mut rows = stmt.query(params![slug])?;
        match rows.next()? {
            Some(row) => Ok(Some(row_to_article(row)?)),
            None => Ok(None),
        }
    }

    /// List articles by stage.
    pub fn list_by_stage(&self, stage: Stage, limit: usize, offset: usize) -> Result<Vec<Article>> {
        let mut stmt = self.conn.prepare(
            "SELECT slug, title, body, stage, source, parent_slug, parent2_slug,
                    complexity, domains, quality, tokens, created_at
             FROM articles WHERE stage = ?1
             ORDER BY created_at DESC LIMIT ?2 OFFSET ?3",
        )?;

        let mut articles = Vec::new();
        let mut rows = stmt.query(params![stage.as_str(), limit as i64, offset as i64])?;
        while let Some(row) = rows.next()? {
            articles.push(row_to_article(row)?);
        }
        Ok(articles)
    }

    /// Insert a link between articles.
    pub fn insert_link(&self, link: &ArticleLink) -> Result<()> {
        let relation = match link.relation {
            LinkRelation::Simplifies => "simplifies",
            LinkRelation::DreamsFrom => "dreams-from",
            LinkRelation::Levels => "levels",
            LinkRelation::SeeAlso => "see-also",
            LinkRelation::Cites => "cites",
        };
        self.conn.execute(
            "INSERT OR IGNORE INTO article_links (src_slug, dst_slug, relation)
             VALUES (?1, ?2, ?3)",
            params![link.src_slug, link.dst_slug, relation],
        )?;
        Ok(())
    }

    /// Get all links from an article.
    pub fn get_links(&self, slug: &str) -> Result<Vec<ArticleLink>> {
        let mut stmt = self.conn.prepare(
            "SELECT src_slug, dst_slug, relation FROM article_links
             WHERE src_slug = ?1 OR dst_slug = ?1",
        )?;
        let mut links = Vec::new();
        let mut rows = stmt.query(params![slug])?;
        while let Some(row) = rows.next()? {
            let relation_str: String = row.get(2)?;
            let relation = match relation_str.as_str() {
                "simplifies" => LinkRelation::Simplifies,
                "dreams-from" => LinkRelation::DreamsFrom,
                "levels" => LinkRelation::Levels,
                "see-also" => LinkRelation::SeeAlso,
                "cites" => LinkRelation::Cites,
                _ => continue,
            };
            links.push(ArticleLink {
                src_slug: row.get(0)?,
                dst_slug: row.get(1)?,
                relation,
            });
        }
        Ok(links)
    }

    /// Store an embedding for an article.
    #[instrument(skip(self, embedding), fields(slug, dims = embedding.len()))]
    pub fn upsert_embedding(&self, slug: &str, embedding: &[f32]) -> Result<()> {
        let bytes: Vec<u8> = embedding
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        self.conn.execute(
            "INSERT OR REPLACE INTO article_embeddings (slug, embedding)
             VALUES (?1, ?2)",
            params![slug, bytes],
        )?;
        Ok(())
    }

    /// Load an embedding for an article.
    pub fn get_embedding(&self, slug: &str) -> Result<Option<Vec<f32>>> {
        let mut stmt = self.conn.prepare(
            "SELECT embedding FROM article_embeddings WHERE slug = ?1",
        )?;
        let mut rows = stmt.query(params![slug])?;
        match rows.next()? {
            Some(row) => {
                let bytes: Vec<u8> = row.get(0)?;
                let floats: Vec<f32> = bytes
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                    .collect();
                Ok(Some(floats))
            }
            None => Ok(None),
        }
    }

    /// Full-text search.
    #[instrument(skip(self), fields(query, limit))]
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Article>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.slug, a.title, a.body, a.stage, a.source, a.parent_slug,
                    a.parent2_slug, a.complexity, a.domains, a.quality, a.tokens,
                    a.created_at
             FROM articles_fts f
             JOIN articles a ON a.rowid = f.rowid
             WHERE articles_fts MATCH ?1
             ORDER BY rank LIMIT ?2",
        )?;
        let mut articles = Vec::new();
        let mut rows = stmt.query(params![query, limit as i64])?;
        while let Some(row) = rows.next()? {
            articles.push(row_to_article(row)?);
        }
        Ok(articles)
    }

    /// Count articles, optionally filtered by stage.
    pub fn count(&self, stage: Option<Stage>) -> Result<u64> {
        let count: i64 = match stage {
            Some(s) => self.conn.query_row(
                "SELECT COUNT(*) FROM articles WHERE stage = ?1",
                params![s.as_str()],
                |row| row.get(0),
            )?,
            None => self.conn.query_row(
                "SELECT COUNT(*) FROM articles",
                [],
                |row| row.get(0),
            )?,
        };
        Ok(count as u64)
    }

    /// Count articles grouped by source, ordered by count descending.
    pub fn count_by_source(&self) -> Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT source, COUNT(*) FROM articles GROUP BY source ORDER BY COUNT(*) DESC",
        )?;
        let mut results = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let source: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            results.push((source, count as u64));
        }
        Ok(results)
    }

    /// Count articles with embeddings.
    pub fn count_embeddings(&self) -> Result<u64> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM article_embeddings",
            [],
            |row| row.get(0),
        )?;
        Ok(count as u64)
    }

    /// Begin a transaction (for bulk inserts).
    pub fn begin_transaction(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN")?;
        Ok(())
    }

    /// Commit the current transaction.
    pub fn commit(&self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    /// Get a random article.
    pub fn random_article(&self) -> Result<Option<Article>> {
        let mut stmt = self.conn.prepare(
            "SELECT slug, title, body, stage, source, parent_slug, parent2_slug,
                    complexity, domains, quality, tokens, created_at
             FROM articles ORDER BY RANDOM() LIMIT 1",
        )?;
        let mut rows = stmt.query([])?;
        match rows.next()? {
            Some(row) => Ok(Some(row_to_article(row)?)),
            None => Ok(None),
        }
    }

    /// Return slugs of articles that have no embedding yet.
    pub fn slugs_without_embeddings(&self, limit: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.slug FROM articles a
             LEFT JOIN article_embeddings e ON a.slug = e.slug
             WHERE e.embedding IS NULL
             LIMIT ?1",
        )?;
        let mut slugs = Vec::new();
        let mut rows = stmt.query(params![limit as i64])?;
        while let Some(row) = rows.next()? {
            slugs.push(row.get(0)?);
        }
        Ok(slugs)
    }

    /// Load all (slug, embedding) pairs for brute-force KNN.
    pub fn all_embeddings(&self) -> Result<Vec<(String, Vec<f32>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT slug, embedding FROM article_embeddings",
        )?;
        let mut results = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let slug: String = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            let floats: Vec<f32> = bytes
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                .collect();
            results.push((slug, floats));
        }
        Ok(results)
    }

    /// Iterate articles filtered by stages and optional minimum quality.
    pub fn iter_articles_by_stage(&self, stages: &[Stage], min_quality: Option<f32>) -> Result<Vec<Article>> {
        let placeholders: Vec<String> = stages.iter().enumerate().map(|(i, _)| format!("?{}", i + 1)).collect();
        let where_clause = format!("stage IN ({})", placeholders.join(", "));

        let (full_query, has_quality) = match min_quality {
            Some(_) => (
                format!(
                    "SELECT slug, title, body, stage, source, parent_slug, parent2_slug,
                            complexity, domains, quality, tokens, created_at
                     FROM articles WHERE {} AND quality >= ?{}
                     ORDER BY created_at DESC",
                    where_clause,
                    stages.len() + 1,
                ),
                true,
            ),
            None => (
                format!(
                    "SELECT slug, title, body, stage, source, parent_slug, parent2_slug,
                            complexity, domains, quality, tokens, created_at
                     FROM articles WHERE {}
                     ORDER BY created_at DESC",
                    where_clause,
                ),
                false,
            ),
        };

        let mut stmt = self.conn.prepare(&full_query)?;

        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = stages
            .iter()
            .map(|s| Box::new(s.as_str().to_string()) as Box<dyn rusqlite::types::ToSql>)
            .collect();
        if has_quality {
            param_values.push(Box::new(min_quality.unwrap()));
        }

        let params_refs: Vec<&dyn rusqlite::types::ToSql> = param_values.iter().map(|p| p.as_ref()).collect();

        let mut articles = Vec::new();
        let mut rows = stmt.query(params_refs.as_slice())?;
        while let Some(row) = rows.next()? {
            articles.push(row_to_article(row)?);
        }
        Ok(articles)
    }

    /// Fetch a batch of article bodies using rowid-based cursor pagination (fast).
    /// Returns Vec<String> of article bodies and the next rowid cursor.
    pub fn fetch_article_bodies_batch(
        &self,
        stages: &[Stage],
        min_quality: Option<f32>,
        after_rowid: i64,
        batch_size: usize,
    ) -> Result<(Vec<String>, i64)> {
        let placeholders: Vec<String> = stages
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 1))
            .collect();
        let where_clause = format!("stage IN ({})", placeholders.join(", "));

        let mut next_param = stages.len() + 1;
        let quality_clause = if min_quality.is_some() {
            let c = format!(" AND quality >= ?{next_param}");
            next_param += 1;
            c
        } else {
            String::new()
        };

        let query = format!(
            "SELECT rowid, body FROM articles WHERE {}{} AND rowid > ?{} ORDER BY rowid LIMIT ?{}",
            where_clause, quality_clause, next_param, next_param + 1,
        );

        let mut stmt = self.conn.prepare(&query)?;

        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = stages
            .iter()
            .map(|s| Box::new(s.as_str().to_string()) as Box<dyn rusqlite::types::ToSql>)
            .collect();
        if let Some(q) = min_quality {
            param_values.push(Box::new(q));
        }
        param_values.push(Box::new(after_rowid));
        param_values.push(Box::new(batch_size as i64));

        let params_refs: Vec<&dyn rusqlite::types::ToSql> =
            param_values.iter().map(|p| p.as_ref()).collect();

        let mut rows = stmt.query(params_refs.as_slice())?;
        let mut bodies = Vec::with_capacity(batch_size);
        let mut last_rowid = after_rowid;
        while let Some(row) = rows.next()? {
            last_rowid = row.get(0)?;
            let body: String = row.get(1)?;
            bodies.push(body);
        }
        Ok((bodies, last_rowid))
    }

    /// Check whether an article with the given slug exists.
    pub fn article_exists(&self, slug: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM articles WHERE slug = ?1",
            params![slug],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Upsert a named entity.
    pub fn upsert_entity(&self, entity: &Entity) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO entities (id, name, domain, frequency)
             VALUES (?1, ?2, ?3, ?4)",
            params![entity.id, entity.name, entity.domain, entity.frequency],
        )?;
        Ok(())
    }

    /// Link an article to an entity.
    pub fn insert_article_entity(&self, article_slug: &str, entity_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO article_entities (article_slug, entity_id)
             VALUES (?1, ?2)",
            params![article_slug, entity_id],
        )?;
        Ok(())
    }

    /// Get all entities associated with an article.
    pub fn get_entities_for_article(&self, slug: &str) -> Result<Vec<Entity>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.id, e.name, e.domain, e.frequency
             FROM entities e
             JOIN article_entities ae ON ae.entity_id = e.id
             WHERE ae.article_slug = ?1",
        )?;
        let mut entities = Vec::new();
        let mut rows = stmt.query(params![slug])?;
        while let Some(row) = rows.next()? {
            entities.push(Entity {
                id: row.get(0)?,
                name: row.get(1)?,
                domain: row.get(2)?,
                frequency: row.get::<_, i64>(3)? as u32,
            });
        }
        Ok(entities)
    }

    /// Upsert an entity co-occurrence edge. Weight is additive (incremented).
    pub fn upsert_entity_edge(&self, src_id: &str, dst_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO entity_edges (src_id, dst_id, weight)
             VALUES (?1, ?2, 1.0)
             ON CONFLICT(src_id, dst_id) DO UPDATE SET weight = weight + 1.0",
            params![src_id, dst_id],
        )?;
        Ok(())
    }

    /// Get co-occurring entities for a given entity, ordered by edge weight.
    pub fn get_related_entities(&self, entity_id: &str, limit: usize) -> Result<Vec<(String, f64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT dst_id, weight FROM entity_edges
             WHERE src_id = ?1
             UNION ALL
             SELECT src_id, weight FROM entity_edges
             WHERE dst_id = ?1
             ORDER BY weight DESC
             LIMIT ?2",
        )?;
        let mut results = Vec::new();
        let mut rows = stmt.query(params![entity_id, limit as i64])?;
        while let Some(row) = rows.next()? {
            results.push((row.get(0)?, row.get(1)?));
        }
        Ok(results)
    }

    /// Fetch a batch of unembedded articles (slug, title, body_prefix) using rowid cursor.
    /// Body is truncated to ~600 chars in SQL to avoid reading huge text blobs.
    /// Optional min_quality filter to skip low-quality articles.
    /// Returns the batch and the last rowid seen for pagination.
    pub fn fetch_unembedded_batch(
        &self,
        after_rowid: i64,
        batch_size: usize,
    ) -> Result<(Vec<(String, String, String)>, i64)> {
        self.fetch_unembedded_batch_filtered(after_rowid, batch_size, None)
    }

    /// Like `fetch_unembedded_batch` but with optional quality filter.
    pub fn fetch_unembedded_batch_filtered(
        &self,
        after_rowid: i64,
        batch_size: usize,
        min_quality: Option<f32>,
    ) -> Result<(Vec<(String, String, String)>, i64)> {
        let quality_clause = match min_quality {
            Some(q) => format!(" AND a.quality >= {q}"),
            None => String::new(),
        };
        let sql = format!(
            "SELECT a.rowid, a.slug, a.title, SUBSTR(a.body, 1, 600)
             FROM articles a
             LEFT JOIN article_embeddings e ON a.slug = e.slug
             WHERE e.slug IS NULL AND a.rowid > ?1{}
             ORDER BY a.rowid
             LIMIT ?2",
            quality_clause,
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query(params![after_rowid, batch_size as i64])?;
        let mut batch = Vec::with_capacity(batch_size);
        let mut last_rowid = after_rowid;
        while let Some(row) = rows.next()? {
            last_rowid = row.get(0)?;
            let slug: String = row.get(1)?;
            let title: String = row.get(2)?;
            let body: String = row.get(3)?;
            batch.push((slug, title, body));
        }
        Ok((batch, last_rowid))
    }

    /// Access the underlying connection (for extensions, transactions, etc.)
    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

fn row_to_article(row: &rusqlite::Row) -> Result<Article> {
    let stage_str: String = row.get(3)?;
    let source_str: String = row.get(4)?;
    let domains_json: String = row.get(8)?;
    let created_str: String = row.get(11)?;

    let stage = match stage_str.as_str() {
        "raw" => Stage::Raw,
        "compressed" => Stage::Compressed,
        "dreamed" => Stage::Dreamed,
        "leveled" => Stage::Leveled,
        _ => Stage::Raw,
    };

    let source = match source_str.as_str() {
        "arxiv" => lore_core::Source::Arxiv,
        "fineweb-edu" => lore_core::Source::FinewebEdu,
        "s2orc" => lore_core::Source::S2orc,
        "openstax" => lore_core::Source::Openstax,
        "patent" => lore_core::Source::Patent,
        "wikipedia" => lore_core::Source::Wikipedia,
        "stackexchange" => lore_core::Source::StackExchange,
        "nasa" => lore_core::Source::Nasa,
        "nist" => lore_core::Source::Nist,
        "materials-project" => lore_core::Source::MaterialsProject,
        "openalex" => lore_core::Source::OpenAlex,
        "oeis" => lore_core::Source::Oeis,
        "gutenberg" => lore_core::Source::Gutenberg,
        "ocw" | "mit-ocw" => lore_core::Source::Ocw,
        "asknature" => lore_core::Source::AskNature,
        "github" => lore_core::Source::Github,
        "thingiverse" => lore_core::Source::Thingiverse,
        other => lore_core::Source::Other(other.to_string()),
    };

    let complexity: Option<i32> = row.get(7)?;
    let complexity = complexity.map(|c| match c {
        1 => lore_core::Complexity::Intro,
        2 => lore_core::Complexity::Intermediate,
        _ => lore_core::Complexity::Expert,
    });

    Ok(Article {
        slug: row.get(0)?,
        title: row.get(1)?,
        body: row.get(2)?,
        stage,
        source,
        parent_slug: row.get(5)?,
        parent2_slug: row.get(6)?,
        complexity,
        domains: serde_json::from_str(&domains_json).unwrap_or_default(),
        quality: row.get(9)?,
        tokens: row.get(10)?,
        created_at: chrono::DateTime::parse_from_rfc3339(&created_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn roundtrip_article() {
        let db = LoreDb::open_memory().unwrap();
        let article = Article {
            slug: "stress-tensor-explained".into(),
            title: "Stress Tensor Explained".into(),
            body: "# Stress Tensor\n\nImagine squeezing a sponge...".into(),
            stage: Stage::Raw,
            source: lore_core::Source::Arxiv,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec!["mechanics".into(), "materials".into()],
            quality: Some(0.92),
            tokens: Some(1500),
            created_at: Utc::now(),
        };
        db.upsert_article(&article).unwrap();

        let loaded = db.get_article("stress-tensor-explained").unwrap().unwrap();
        assert_eq!(loaded.title, "Stress Tensor Explained");
        assert_eq!(loaded.stage, Stage::Raw);
        assert_eq!(loaded.domains, vec!["mechanics", "materials"]);
    }

    #[test]
    fn embedding_roundtrip() {
        let db = LoreDb::open_memory().unwrap();
        let article = Article {
            slug: "test-embed".into(),
            title: "Test".into(),
            body: "body".into(),
            stage: Stage::Raw,
            source: lore_core::Source::Other("test".into()),
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: None,
            tokens: None,
            created_at: Utc::now(),
        };
        db.upsert_article(&article).unwrap();

        let emb = vec![0.1_f32, 0.2, 0.3, 0.4];
        db.upsert_embedding("test-embed", &emb).unwrap();

        let loaded = db.get_embedding("test-embed").unwrap().unwrap();
        assert_eq!(loaded, emb);
    }

    #[test]
    fn article_links() {
        let db = LoreDb::open_memory().unwrap();
        let now = Utc::now();
        for slug in &["article-a", "article-b"] {
            db.upsert_article(&Article {
                slug: slug.to_string(),
                title: slug.to_string(),
                body: "body".into(),
                stage: Stage::Raw,
                source: lore_core::Source::Arxiv,
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec![],
                quality: None,
                tokens: None,
                created_at: now,
            })
            .unwrap();
        }

        db.insert_link(&ArticleLink {
            src_slug: "article-a".into(),
            dst_slug: "article-b".into(),
            relation: LinkRelation::Cites,
        })
        .unwrap();

        let links = db.get_links("article-a").unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dst_slug, "article-b");
    }

    #[test]
    fn count_by_stage() {
        let db = LoreDb::open_memory().unwrap();
        let now = Utc::now();
        for (slug, stage) in [("a", Stage::Raw), ("b", Stage::Raw), ("c", Stage::Dreamed)] {
            db.upsert_article(&Article {
                slug: slug.into(),
                title: slug.into(),
                body: "x".into(),
                stage,
                source: lore_core::Source::Arxiv,
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec![],
                quality: None,
                tokens: None,
                created_at: now,
            })
            .unwrap();
        }
        assert_eq!(db.count(None).unwrap(), 3);
        assert_eq!(db.count(Some(Stage::Raw)).unwrap(), 2);
        assert_eq!(db.count(Some(Stage::Dreamed)).unwrap(), 1);
    }

    fn make_article(slug: &str, stage: Stage, quality: Option<f32>) -> Article {
        Article {
            slug: slug.into(),
            title: slug.into(),
            body: format!("body of {slug}"),
            stage,
            source: lore_core::Source::Arxiv,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality,
            tokens: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn bulk_insert_transaction() {
        let db = LoreDb::open_memory().unwrap();
        db.begin_transaction().unwrap();
        for i in 0..10 {
            db.upsert_article(&make_article(&format!("bulk-{i}"), Stage::Raw, None))
                .unwrap();
        }
        db.commit().unwrap();
        assert_eq!(db.count(None).unwrap(), 10);
    }

    #[test]
    fn random_article_empty() {
        let db = LoreDb::open_memory().unwrap();
        assert!(db.random_article().unwrap().is_none());
    }

    #[test]
    fn random_article_returns_one() {
        let db = LoreDb::open_memory().unwrap();
        db.upsert_article(&make_article("only-one", Stage::Raw, None)).unwrap();
        let art = db.random_article().unwrap().unwrap();
        assert_eq!(art.slug, "only-one");
    }

    #[test]
    fn slugs_without_embeddings_works() {
        let db = LoreDb::open_memory().unwrap();
        db.upsert_article(&make_article("has-emb", Stage::Raw, None)).unwrap();
        db.upsert_article(&make_article("no-emb", Stage::Raw, None)).unwrap();
        db.upsert_embedding("has-emb", &[1.0, 2.0]).unwrap();

        let missing = db.slugs_without_embeddings(10).unwrap();
        assert_eq!(missing, vec!["no-emb"]);
    }

    #[test]
    fn all_embeddings_works() {
        let db = LoreDb::open_memory().unwrap();
        db.upsert_article(&make_article("e1", Stage::Raw, None)).unwrap();
        db.upsert_article(&make_article("e2", Stage::Raw, None)).unwrap();
        db.upsert_embedding("e1", &[1.0, 2.0]).unwrap();
        db.upsert_embedding("e2", &[3.0, 4.0]).unwrap();

        let all = db.all_embeddings().unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn iter_articles_by_stage_works() {
        let db = LoreDb::open_memory().unwrap();
        db.upsert_article(&make_article("raw1", Stage::Raw, Some(0.8))).unwrap();
        db.upsert_article(&make_article("raw2", Stage::Raw, Some(0.3))).unwrap();
        db.upsert_article(&make_article("dream1", Stage::Dreamed, Some(0.9))).unwrap();

        let all_raw = db.iter_articles_by_stage(&[Stage::Raw], None).unwrap();
        assert_eq!(all_raw.len(), 2);

        let high_quality = db.iter_articles_by_stage(&[Stage::Raw], Some(0.5)).unwrap();
        assert_eq!(high_quality.len(), 1);
        assert_eq!(high_quality[0].slug, "raw1");

        let multi = db.iter_articles_by_stage(&[Stage::Raw, Stage::Dreamed], None).unwrap();
        assert_eq!(multi.len(), 3);
    }

    #[test]
    fn article_exists_works() {
        let db = LoreDb::open_memory().unwrap();
        assert!(!db.article_exists("nope").unwrap());
        db.upsert_article(&make_article("yes", Stage::Raw, None)).unwrap();
        assert!(db.article_exists("yes").unwrap());
    }

    #[test]
    fn entity_crud() {
        let db = LoreDb::open_memory().unwrap();
        db.upsert_article(&make_article("art1", Stage::Raw, None)).unwrap();

        let entity = Entity {
            id: "e-tensor".into(),
            name: "Tensor".into(),
            domain: Some("math".into()),
            frequency: 5,
        };
        db.upsert_entity(&entity).unwrap();
        db.insert_article_entity("art1", "e-tensor").unwrap();

        let entities = db.get_entities_for_article("art1").unwrap();
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].id, "e-tensor");
        assert_eq!(entities[0].name, "Tensor");
        assert_eq!(entities[0].domain, Some("math".into()));
        assert_eq!(entities[0].frequency, 5);
    }

    #[test]
    fn fts_trigger_auto_indexes() {
        let db = LoreDb::open_memory().unwrap();
        db.upsert_article(&make_article("ftstest", Stage::Raw, None)).unwrap();

        // The trigger should have auto-populated the FTS index.
        let results = db.search("ftstest", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].slug, "ftstest");
    }

    #[test]
    fn license_override_and_migration() {
        let db = LoreDb::open_memory().unwrap();
        db.migrate().unwrap(); // idempotent
        db.upsert_article(&make_article("p", Stage::Raw, None)).unwrap();
        let mut c = make_article("c", Stage::Compressed, None);
        c.parent_slug = Some("p".into());
        db.upsert_article(&c).unwrap();
        let default = lore_core::default_license(&make_article("p", Stage::Raw, None).source.to_string());
        assert_eq!(db.license_of("p").unwrap().unwrap(), default);
        db.set_license("p", "CC0-1.0").unwrap();
        assert_eq!(db.license_of("p").unwrap().unwrap(), "CC0-1.0");
        assert_eq!(db.license_of("c").unwrap().unwrap(), "CC0-1.0");
        assert!(db.license_of("nope").unwrap().is_none());
    }
}
