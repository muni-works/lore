//! FineWeb-Edu collector.
//!
//! Downloads high-quality educational web text from HuggingFace's FineWeb-Edu
//! dataset via the rows API, filtering for STEM content with high edu scores.

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

/// HuggingFace dataset rows API.
const ROWS_API: &str = "https://datasets-server.huggingface.co/rows";
const DATASET: &str = "HuggingFaceFW/fineweb-edu";
const CONFIG: &str = "sample-10BT";
const SPLIT: &str = "train";

/// Minimum educational quality score (0-5 scale, 3+ is good quality).
const MIN_SCORE: f64 = 3.0;

/// STEM keywords for filtering web pages.
const STEM_KEYWORDS: &[&str] = &[
    "equation", "theorem", "algorithm", "molecule", "photon",
    "velocity", "acceleration", "wavelength", "electron", "genome",
    "thermodynamic", "electromagnetic", "semiconductor", "catalyst",
    "differential", "integral", "polynomial", "matrix", "vector",
    "quantum", "relativity", "entropy", "kinetic", "potential energy",
    "chemical reaction", "molecular", "genetic", "neural network",
    "machine learning", "computational", "engineering", "physics",
    "chemistry", "biology", "mathematics", "calculus", "statistics",
    "linear algebra", "topology", "crystallograph", "spectroscop",
    "nanotechnol", "polymer", "alloy", "circuit", "transistor",
];

/// Batch size per API request (max 100 for HF rows API).
const BATCH_SIZE: usize = 100;

/// Delay between requests in milliseconds.
const REQUEST_DELAY_MS: u64 = 3000;

#[derive(Debug, Deserialize)]
struct RowsResponse {
    rows: Vec<Row>,
}

#[derive(Debug, Deserialize)]
struct Row {
    row: RowData,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RowData {
    text: Option<String>,
    id: Option<String>,
    url: Option<String>,
    score: Option<f64>,
    int_score: Option<i64>,
    token_count: Option<i64>,
}

pub struct FinewebEduCollector {
    /// Minimum educational score (0-5).
    pub min_score: f64,
    /// Optional HuggingFace API token for higher rate limits.
    pub hf_token: Option<String>,
}

impl Default for FinewebEduCollector {
    fn default() -> Self {
        Self {
            min_score: MIN_SCORE,
            hf_token: std::env::var("HF_TOKEN").ok(),
        }
    }
}

impl Collector for FinewebEduCollector {
    fn name(&self) -> &str {
        "fineweb-edu"
    }

    #[instrument(skip(self, db), fields(collector = "fineweb-edu", limit, min_score = self.min_score))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(50_000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();
        conn.execute_batch("BEGIN")?;

        info!(
            "collecting up to {max_articles} articles from FineWeb-Edu (min score: {}, STEM filter)",
            self.min_score
        );

        let mut offset: usize = 0;
        let t0 = std::time::Instant::now();
        let mut consecutive_429 = 0u32;

        loop {
            if stats.inserted >= max_articles {
                break;
            }

            let url = format!(
                "{ROWS_API}?dataset={DATASET}&config={CONFIG}&split={SPLIT}&offset={offset}&length={BATCH_SIZE}"
            );

            let mut req = client.get(&url);
            if let Some(ref token) = self.hf_token {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
            let resp = match req.send() {
                Ok(r) => r,
                Err(e) => {
                    warn!("request error at offset {offset}: {e}");
                    stats.errors += 1;
                    // Try next batch
                    offset += BATCH_SIZE;
                    if offset > 10_000_000 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    continue;
                }
            };

            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                consecutive_429 += 1;
                if consecutive_429 > 20 {
                    warn!("too many consecutive rate limits, stopping");
                    break;
                }
                let wait = 15 * consecutive_429 as u64;
                info!("rate limited ({consecutive_429}/20), waiting {wait}s...");
                std::thread::sleep(std::time::Duration::from_secs(wait));
                continue;
            }
            consecutive_429 = 0;

            if !resp.status().is_success() {
                warn!("HF API error: {} at offset {offset}", resp.status());
                break;
            }

            let data: RowsResponse = match resp.json() {
                Ok(d) => d,
                Err(e) => {
                    warn!("parse error at offset {offset}: {e}");
                    stats.errors += 1;
                    offset += BATCH_SIZE;
                    continue;
                }
            };

            if data.rows.is_empty() {
                break;
            }

            for row in &data.rows {
                if stats.inserted >= max_articles {
                    break;
                }

                let rd = &row.row;

                // Score filter
                let score = rd.score.or(rd.int_score.map(|s| s as f64)).unwrap_or(0.0);
                if score < self.min_score {
                    stats.skipped += 1;
                    continue;
                }

                let text = match &rd.text {
                    Some(t) if t.len() >= 200 => t.clone(),
                    _ => {
                        stats.skipped += 1;
                        continue;
                    }
                };

                // STEM keyword filter on first 2000 chars
                let end = text.len().min(2000);
                let end = text.floor_char_boundary(end);
                let sample = text[..end].to_lowercase();
                let is_stem = STEM_KEYWORDS.iter().any(|kw| sample.contains(kw));
                if !is_stem {
                    stats.skipped += 1;
                    continue;
                }

                // Generate slug from first ~60 chars or URL
                let title = extract_title(&text);
                let slug_base = if let Some(ref id) = rd.id {
                    clean::make_slug(&format!("fineweb-{id}"), 80)
                } else {
                    clean::make_slug(&format!("fineweb-{}", &title), 80)
                };

                if slug_base.is_empty() || db.article_exists(&slug_base).unwrap_or(true) {
                    stats.skipped += 1;
                    continue;
                }

                let body = clean::clean_text(&text);
                if body.len() < 200 {
                    stats.skipped += 1;
                    continue;
                }

                let tokens = rd.token_count.map(|t| t as u32).unwrap_or((body.len() / 4) as u32);

                let article = Article {
                    slug: slug_base,
                    title,
                    body,
                    stage: Stage::Raw,
                    source: Source::FinewebEdu,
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
                        if stats.inserted % 1000 == 0 {
                            conn.execute_batch("COMMIT")?;
                            conn.execute_batch("BEGIN")?;
                            let elapsed = t0.elapsed().as_secs_f64();
                            let rate = stats.inserted as f64 / elapsed;
                            eprintln!(
                                "  {} inserted | {} skipped | {:.0}/s | offset {}",
                                stats.inserted, stats.skipped, rate, offset
                            );
                        }
                    }
                    Err(e) => {
                        tracing::debug!("insert error: {e}");
                        stats.errors += 1;
                    }
                }
            }

            offset += BATCH_SIZE;

            // Respect HF rate limits
            std::thread::sleep(std::time::Duration::from_millis(REQUEST_DELAY_MS));
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "fineweb-edu collect done: {} inserted, {} skipped, {} errors (scanned {} rows)",
            stats.inserted, stats.skipped, stats.errors, offset
        );

        Ok(stats)
    }
}

/// Extract a title from the first meaningful line of text.
fn extract_title(text: &str) -> String {
    let first_line = text.lines().find(|l| {
        let trimmed = l.trim();
        trimmed.len() > 10 && trimmed.len() < 200
    });

    match first_line {
        Some(line) => {
            let trimmed = line.trim();
            if trimmed.len() > 80 {
                let end = trimmed.floor_char_boundary(77);
                format!("{}...", &trimmed[..end])
            } else {
                trimmed.to_string()
            }
        }
        None => "Untitled".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stem_keywords_not_empty() {
        assert!(STEM_KEYWORDS.len() >= 10);
    }

    #[test]
    fn extract_title_basic() {
        let text = "Introduction to Quantum Mechanics\nThis is the body text.";
        assert_eq!(extract_title(text), "Introduction to Quantum Mechanics");
    }

    #[test]
    fn extract_title_truncates() {
        let long = "A".repeat(200);
        let title = extract_title(&format!("Short\n{long}\nBody"));
        assert!(title.len() <= 80);
    }
}
