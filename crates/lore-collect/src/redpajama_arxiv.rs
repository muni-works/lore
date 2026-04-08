//! RedPajama arXiv full-text collector.
//!
//! Downloads full paper text from the RedPajama-Data-1T arXiv subset on
//! HuggingFace. These are 1.5M papers (~28B tokens) already cleaned from
//! LaTeX source — no conversion needed.
//!
//! Uses the HF Hub file listing + streaming download rather than the rows API,
//! since the dataset is too large for row-level access.

use std::io::{BufRead, BufReader};

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const HF_API: &str = "https://huggingface.co/api/datasets";
const HF_RESOLVE: &str = "https://huggingface.co/datasets";
const DATASET: &str = "togethercomputer/RedPajama-Data-1T";
const SUBSET_PATH: &str = "arxiv";

/// Minimum text length (chars) to accept a paper.
const MIN_TEXT_LEN: usize = 500;

/// Maximum text length — cap extremely long papers to avoid DB bloat.
const MAX_TEXT_LEN: usize = 200_000;

/// Commit between DB transactions every N articles.
const COMMIT_INTERVAL: usize = 1000;

/// Delay between file downloads (ms).
const DOWNLOAD_DELAY_MS: u64 = 500;

#[derive(Debug, serde::Deserialize)]
#[allow(dead_code)]
struct HfTreeEntry {
    #[serde(rename = "rfilename")]
    path: Option<String>,
    #[serde(rename = "type")]
    entry_type: Option<String>,
    // Some responses use different field names
    oid: Option<String>,
    size: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
struct RedPajamaRecord {
    text: Option<String>,
    meta: Option<RedPajamaMeta>,
}

#[derive(Debug, serde::Deserialize)]
struct RedPajamaMeta {
    arxiv_id: Option<String>,
    #[allow(dead_code)]
    language: Option<String>,
}

pub struct RedPajamaArxivCollector {
    /// Optional HuggingFace API token.
    pub hf_token: Option<String>,
}

impl Default for RedPajamaArxivCollector {
    fn default() -> Self {
        Self {
            hf_token: std::env::var("HF_TOKEN").ok(),
        }
    }
}

impl Collector for RedPajamaArxivCollector {
    fn name(&self) -> &str {
        "redpajama-arxiv"
    }

    #[instrument(skip(self, db), fields(collector = "redpajama-arxiv", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(500_000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(300))
            .build()?;

        info!("collecting up to {max_articles} arXiv papers from RedPajama-Data-1T");

        // Step 1: List files in the arxiv subset
        let files = self.list_arxiv_files(&client)?;
        info!("found {} arxiv data files", files.len());

        if files.is_empty() {
            anyhow::bail!("no arxiv files found in RedPajama dataset — check HF_TOKEN");
        }

        let mut stats = CollectStats::default();
        let conn = db.conn();
        let t0 = std::time::Instant::now();

        // Step 2: Download and process each file
        for (file_idx, filename) in files.iter().enumerate() {
            if stats.inserted >= max_articles {
                break;
            }

            info!(
                "processing file {}/{}: {filename}",
                file_idx + 1,
                files.len()
            );

            conn.execute_batch("BEGIN")?;

            match self.process_file(&client, filename, db, &mut stats, max_articles) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error processing {filename}: {e}");
                    stats.errors += 1;
                    // Try to commit what we have
                    conn.execute_batch("COMMIT").ok();
                    continue;
                }
            }

            conn.execute_batch("COMMIT")?;

            let elapsed = t0.elapsed().as_secs_f64();
            let rate = stats.inserted as f64 / elapsed;
            info!(
                "progress: {} inserted, {} skipped, {} errors | {:.0}/s | file {}/{}",
                stats.inserted,
                stats.skipped,
                stats.errors,
                rate,
                file_idx + 1,
                files.len(),
            );

            // Brief delay between file downloads
            std::thread::sleep(std::time::Duration::from_millis(DOWNLOAD_DELAY_MS));
        }

        info!(
            "redpajama-arxiv collect done: {} inserted, {} skipped, {} errors in {:.0}s",
            stats.inserted,
            stats.skipped,
            stats.errors,
            t0.elapsed().as_secs_f64(),
        );

        Ok(stats)
    }
}

impl RedPajamaArxivCollector {
    /// List JSONL files in the arxiv subset of the dataset.
    fn list_arxiv_files(&self, client: &reqwest::blocking::Client) -> Result<Vec<String>> {
        let url = format!("{HF_API}/{DATASET}/tree/main/{SUBSET_PATH}");

        let mut req = client.get(&url);
        if let Some(ref token) = self.hf_token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }

        let resp = req.send().context("failed to list HF dataset files")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            anyhow::bail!("HF API returned {status}: {body}");
        }

        let entries: Vec<HfTreeEntry> = resp.json().context("failed to parse file listing")?;

        let files: Vec<String> = entries
            .into_iter()
            .filter_map(|e| {
                let path = e.path.or_else(|| e.oid.clone())?;
                let is_file = e.entry_type.as_deref() != Some("directory");
                if is_file && (path.ends_with(".jsonl") || path.ends_with(".jsonl.zst")) {
                    Some(path)
                } else {
                    None
                }
            })
            .collect();

        Ok(files)
    }

    /// Download and process a single JSONL file, inserting articles into the DB.
    fn process_file(
        &self,
        client: &reqwest::blocking::Client,
        filename: &str,
        db: &lore_db::LoreDb,
        stats: &mut CollectStats,
        max_articles: usize,
    ) -> Result<()> {
        let url = format!("{HF_RESOLVE}/{DATASET}/resolve/main/{SUBSET_PATH}/{filename}");

        let mut req = client.get(&url);
        if let Some(ref token) = self.hf_token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }

        let resp = req.send().context("download failed")?;

        if !resp.status().is_success() {
            anyhow::bail!("HTTP {}", resp.status());
        }

        if filename.ends_with(".zst") {
            // zstd-compressed JSONL
            let decoder = zstd::stream::Decoder::new(resp)?;
            let reader = BufReader::with_capacity(1024 * 1024, decoder);
            self.process_lines(reader, db, stats, max_articles)?;
        } else {
            // Plain JSONL
            let reader = BufReader::with_capacity(1024 * 1024, resp);
            self.process_lines(reader, db, stats, max_articles)?;
        }

        Ok(())
    }

    /// Process JSONL lines from a reader.
    fn process_lines<R: BufRead>(
        &self,
        reader: R,
        db: &lore_db::LoreDb,
        stats: &mut CollectStats,
        max_articles: usize,
    ) -> Result<()> {
        let conn = db.conn();
        let mut batch = 0usize;

        for line in reader.lines() {
            if stats.inserted >= max_articles {
                break;
            }

            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    tracing::debug!("line read error: {e}");
                    stats.errors += 1;
                    continue;
                }
            };

            if line.is_empty() {
                continue;
            }

            let record: RedPajamaRecord = match serde_json::from_str(&line) {
                Ok(r) => r,
                Err(e) => {
                    tracing::debug!("JSON parse error: {e}");
                    stats.errors += 1;
                    continue;
                }
            };

            let text = match record.text {
                Some(t) if t.len() >= MIN_TEXT_LEN => t,
                _ => {
                    stats.skipped += 1;
                    continue;
                }
            };

            // Truncate extremely long papers
            let text = if text.len() > MAX_TEXT_LEN {
                let end = text.floor_char_boundary(MAX_TEXT_LEN);
                &text[..end]
            } else {
                &text
            };

            // Build slug from arxiv_id or title
            let arxiv_id = record
                .meta
                .as_ref()
                .and_then(|m| m.arxiv_id.as_deref())
                .unwrap_or("");

            let title = extract_title(text);

            let slug_base = if !arxiv_id.is_empty() {
                clean::make_slug(&format!("arxiv-{arxiv_id}"), 80)
            } else {
                clean::make_slug(&title, 80)
            };

            if slug_base.is_empty() {
                stats.skipped += 1;
                continue;
            }

            // Fast dedup check
            if db.article_exists(&slug_base).unwrap_or(true) {
                stats.skipped += 1;
                continue;
            }

            let body = clean::clean_text(text);
            if body.len() < MIN_TEXT_LEN {
                stats.skipped += 1;
                continue;
            }

            let tokens = (body.len() / 4) as u32;

            let article = Article {
                slug: slug_base,
                title,
                body,
                stage: Stage::Raw,
                source: Source::Arxiv,
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec![],
                quality: None,
                tokens: Some(tokens),
                created_at: Utc::now(),
            };

            match db.upsert_article(&article) {
                Ok(()) => {
                    stats.inserted += 1;
                    batch += 1;

                    if batch % COMMIT_INTERVAL == 0 {
                        conn.execute_batch("COMMIT")?;
                        conn.execute_batch("BEGIN")?;

                        if stats.inserted % 10_000 == 0 {
                            eprintln!(
                                "  {} inserted | {} skipped | {} errors",
                                stats.inserted, stats.skipped, stats.errors,
                            );
                        }
                    }
                }
                Err(e) => {
                    tracing::debug!("insert error: {e}");
                    stats.errors += 1;
                }
            }
        }

        Ok(())
    }
}

/// Extract a title from the first meaningful line of a paper.
fn extract_title(text: &str) -> String {
    // Skip common LaTeX artifacts at the start
    let title = text
        .lines()
        .find(|l| {
            let t = l.trim();
            t.len() > 5
                && t.len() < 300
                && !t.starts_with('%')
                && !t.starts_with('\\')
                && !t.starts_with('#')
                && !t.starts_with("Abstract")
                && !t.is_empty()
        })
        .unwrap_or("Untitled");

    let trimmed = title.trim();
    if trimmed.len() > 120 {
        let end = trimmed.floor_char_boundary(117);
        format!("{}...", &trimmed[..end])
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_title_basic() {
        let text = "Attention Is All You Need\n\nAbstract\nWe propose...";
        assert_eq!(extract_title(text), "Attention Is All You Need");
    }

    #[test]
    fn extract_title_skips_latex() {
        let text = "% auto-generated\n\\documentclass{article}\nReal Title Here\nBody text.";
        assert_eq!(extract_title(text), "Real Title Here");
    }

    #[test]
    fn extract_title_truncates() {
        let long = "A".repeat(200);
        let text = format!("{long}\nBody");
        let title = extract_title(&text);
        assert!(title.len() <= 120);
        assert!(title.ends_with("..."));
    }

    #[test]
    fn record_parse() {
        let json = r#"{"text":"Hello world paper text","meta":{"arxiv_id":"2301.00001","language":"en"}}"#;
        let record: RedPajamaRecord = serde_json::from_str(json).unwrap();
        assert_eq!(record.text.unwrap(), "Hello world paper text");
        assert_eq!(record.meta.unwrap().arxiv_id.unwrap(), "2301.00001");
    }
}
