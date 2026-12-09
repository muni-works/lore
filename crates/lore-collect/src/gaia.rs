//! Generic corpus directory importer.
//!
//! Walks a directory tree of .txt files and imports them into lore,
//! inferring the source from the top-level subdirectory name.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Stage};
use tracing::{debug, info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

/// Imports .txt files from a corpus directory into the lore DB.
/// Source is inferred from subdirectory names (e.g. `arxiv/`, `nasa/`, `wikipedia/`).
pub struct CorpusImporter {
    pub corpus_dir: PathBuf,
}

impl Default for CorpusImporter {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        Self {
            corpus_dir: PathBuf::from(home).join(".gaia/corpus"),
        }
    }
}

impl CorpusImporter {
    pub fn new(corpus_dir: PathBuf) -> Self {
        Self { corpus_dir }
    }

    /// Walk a directory recursively, collecting .txt file paths.
    fn walk_txt_files(dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                warn!("cannot read directory {}: {e}", dir.display());
                return files;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files.extend(Self::walk_txt_files(&path));
            } else if path.extension().is_some_and(|ext| ext == "txt") {
                files.push(path);
            }
        }
        files
    }

    /// Infer the source from the first subdirectory under corpus_dir.
    fn source_for_path(&self, path: &Path) -> lore_core::Source {
        if let Ok(relative) = path.strip_prefix(&self.corpus_dir) {
            if let Some(first_component) = relative.components().next() {
                let dir_name = first_component.as_os_str().to_string_lossy();
                return clean::infer_source(&dir_name);
            }
        }
        lore_core::Source::Other("unknown".into())
    }
}

impl Collector for CorpusImporter {
    fn name(&self) -> &str {
        "import"
    }

    #[instrument(skip(self, db), fields(collector = "import", corpus_dir = %self.corpus_dir.display(), limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        info!(
            "scanning corpus at {}",
            self.corpus_dir.display()
        );

        let files = Self::walk_txt_files(&self.corpus_dir);
        info!("found {} .txt files", files.len());

        let mut stats = CollectStats::default();
        let mut batch_count = 0usize;
        let conn = db.conn();

        // Start first transaction
        conn.execute_batch("BEGIN")?;

        for path in &files {
            if let Some(max) = limit {
                if stats.inserted >= max {
                    break;
                }
            }

            match self.process_file(path, db) {
                Ok(Inserted::Yes) => {
                    stats.inserted += 1;
                    batch_count += 1;
                }
                Ok(Inserted::Skipped) => {
                    stats.skipped += 1;
                }
                Err(e) => {
                    debug!("error processing {}: {e}", path.display());
                    stats.errors += 1;
                }
            }

            if batch_count > 0 && batch_count % 1000 == 0 {
                conn.execute_batch("COMMIT")?;
                info!(
                    "progress: {} inserted, {} skipped, {} errors",
                    stats.inserted, stats.skipped, stats.errors
                );
                conn.execute_batch("BEGIN")?;
            }
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "import done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

enum Inserted {
    Yes,
    Skipped,
}

impl CorpusImporter {
    fn process_file(&self, path: &Path, db: &lore_db::LoreDb) -> Result<Inserted> {
        let metadata = std::fs::metadata(path)
            .with_context(|| format!("stat {}", path.display()))?;

        // Skip files < 100 bytes
        if metadata.len() < 100 {
            return Ok(Inserted::Skipped);
        }

        let filename = path
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();

        let title = clean::title_from_filename(&filename);
        let base_slug = clean::make_slug(&title, 80);

        if base_slug.is_empty() {
            return Ok(Inserted::Skipped);
        }

        // Check if slug already exists (fast path — avoids reading the file)
        let slug = clean::unique_slug(&base_slug, db);
        // If the slug is identical to base_slug, great. If it had to bump,
        // the base already existed. But we want to skip exact duplicates
        // by checking the base slug.
        if slug != base_slug {
            // base_slug already in DB — skip this file as a duplicate
            return Ok(Inserted::Skipped);
        }

        let raw_text = std::fs::read_to_string(path)
            .with_context(|| format!("read {}", path.display()))?;

        let body = clean::clean_text(&raw_text);
        if body.len() < 100 {
            return Ok(Inserted::Skipped);
        }

        // filename-keyed imports (OpenAlex, patents) give ID titles; the
        // body's first line is the real one. The slug stays filename-based.
        let title = lore_core::title_from_body(&title, &body).unwrap_or(title);

        let source = self.source_for_path(path);
        let tokens = (body.len() / 4) as u32; // rough approximation

        let article = Article {
            slug,
            title,
            body,
            stage: Stage::Raw,
            source,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: None,
            tokens: Some(tokens),
            created_at: Utc::now(),
        };

        db.upsert_article(&article)?;
        Ok(Inserted::Yes)
    }
}
