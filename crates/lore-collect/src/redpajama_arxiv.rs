//! RedPajama arXiv full-text collector.
//!
//! Downloads full paper text from the RedPajama-Data-1T arXiv subset.
//! 99 JSONL files (~810MB each, ~80GB total) hosted on data.together.xyz,
//! containing 1.5M papers (~28B tokens) already cleaned from LaTeX source.
//!
//! The file URL list is fetched from HuggingFace, then each file is
//! streamed directly from Together's CDN (no auth required).

use std::io::{BufRead, BufReader};

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

/// HuggingFace URL list for the arxiv subset of RedPajama-Data-1T.
const URLS_FILE: &str = "https://huggingface.co/datasets/togethercomputer/RedPajama-Data-1T/resolve/main/urls/arxiv.txt";

/// Minimum text length (chars) to accept a paper.
const MIN_TEXT_LEN: usize = 500;

/// Maximum text length — cap extremely long papers to avoid DB bloat.
const MAX_TEXT_LEN: usize = 200_000;

/// Commit between DB transactions every N articles.
const COMMIT_INTERVAL: usize = 1000;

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
    /// Optional HuggingFace API token (used for URL list fetch only).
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
            .timeout(std::time::Duration::from_secs(600))
            .build()?;

        info!("collecting up to {max_articles} arXiv papers from RedPajama-Data-1T");

        // Step 1: Fetch the URL list from HuggingFace
        let urls = self.fetch_url_list(&client)?;
        info!("found {} arxiv JSONL files", urls.len());

        if urls.is_empty() {
            anyhow::bail!("no arxiv URLs found in RedPajama URL list");
        }

        let mut stats = CollectStats::default();
        let t0 = std::time::Instant::now();

        // Step 2: Stream and process each file
        for (file_idx, url) in urls.iter().enumerate() {
            if stats.inserted >= max_articles {
                break;
            }

            let filename = url.rsplit('/').next().unwrap_or("unknown");
            info!(
                "processing file {}/{}: {filename}",
                file_idx + 1,
                urls.len()
            );

            match self.process_url(&client, url, db, &mut stats, max_articles) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error processing {filename}: {e}");
                    stats.errors += 1;
                    continue;
                }
            }

            let elapsed = t0.elapsed().as_secs_f64();
            let rate = stats.inserted as f64 / elapsed;
            info!(
                "progress: {} inserted, {} skipped, {} errors | {:.0}/s | file {}/{}",
                stats.inserted,
                stats.skipped,
                stats.errors,
                rate,
                file_idx + 1,
                urls.len(),
            );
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
    /// Fetch the list of JSONL file URLs from HuggingFace.
    fn fetch_url_list(&self, client: &reqwest::blocking::Client) -> Result<Vec<String>> {
        let mut req = client.get(URLS_FILE);
        if let Some(ref token) = self.hf_token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }

        let resp = req.send().context("failed to fetch URL list from HuggingFace")?;

        if !resp.status().is_success() {
            let status = resp.status();
            anyhow::bail!("HF returned {status} fetching URL list");
        }

        let text = resp.text()?;
        let urls: Vec<String> = text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && l.starts_with("http"))
            .collect();

        Ok(urls)
    }

    /// Stream a JSONL file from a URL and insert articles into the DB.
    fn process_url(
        &self,
        client: &reqwest::blocking::Client,
        url: &str,
        db: &lore_db::LoreDb,
        stats: &mut CollectStats,
        max_articles: usize,
    ) -> Result<()> {
        let resp = client
            .get(url)
            .send()
            .context("download failed")?;

        if !resp.status().is_success() {
            anyhow::bail!("HTTP {}", resp.status());
        }

        let reader = BufReader::with_capacity(4 * 1024 * 1024, resp);
        self.process_lines(reader, db, stats, max_articles)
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
        conn.execute_batch("BEGIN")?;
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

        conn.execute_batch("COMMIT")?;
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
