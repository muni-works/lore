//! Semantic Scholar (S2ORC) collector.
//!
//! Fetches paper metadata (title + abstract) from the Semantic Scholar API,
//! filtering for STEM fields of study.

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const API_BASE: &str = "https://api.semanticscholar.org/graph/v1";

/// STEM fields of study to query.
const STEM_FIELDS: &[&str] = &[
    "Physics",
    "Mathematics",
    "Computer Science",
    "Engineering",
    "Chemistry",
    "Biology",
    "Materials Science",
    "Environmental Science",
    "Geology",
    "Medicine",
];

/// Batch size for the bulk search endpoint.
const BATCH_SIZE: usize = 100;

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct SearchResponse {
    total: Option<u64>,
    data: Vec<Paper>,
    #[serde(default)]
    next: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct Paper {
    #[serde(rename = "paperId")]
    paper_id: String,
    title: Option<String>,
    #[serde(rename = "abstract")]
    abstract_text: Option<String>,
    year: Option<u32>,
    #[serde(rename = "fieldsOfStudy")]
    fields_of_study: Option<Vec<String>>,
    #[serde(rename = "citationCount")]
    citation_count: Option<u32>,
}

pub struct S2orcCollector {
    /// Optional API key for higher rate limits.
    pub api_key: Option<String>,
    /// Minimum citation count to include.
    pub min_citations: u32,
}

impl Default for S2orcCollector {
    fn default() -> Self {
        Self {
            api_key: std::env::var("S2_API_KEY").ok(),
            min_citations: 5,
        }
    }
}

impl Collector for S2orcCollector {
    fn name(&self) -> &str {
        "s2orc"
    }

    #[instrument(skip(self, db), fields(collector = "s2orc", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(50_000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();

        info!(
            "collecting up to {max_articles} papers from Semantic Scholar (min citations: {})",
            self.min_citations
        );

        conn.execute_batch("BEGIN")?;

        for field in STEM_FIELDS {
            if stats.inserted >= max_articles {
                break;
            }

            let remaining = max_articles - stats.inserted;
            match self.collect_field(&client, db, field, remaining, &mut stats) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error collecting field {field}: {e}");
                    stats.errors += 1;
                }
            }

            // Commit between fields
            conn.execute_batch("COMMIT")?;
            conn.execute_batch("BEGIN")?;

            info!(
                "field {field}: {} inserted, {} skipped, {} errors total",
                stats.inserted, stats.skipped, stats.errors
            );
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "s2orc collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl S2orcCollector {
    fn collect_field(
        &self,
        client: &reqwest::blocking::Client,
        db: &lore_db::LoreDb,
        field: &str,
        max: usize,
        stats: &mut CollectStats,
    ) -> Result<()> {
        let mut offset: u64 = 0;
        let mut field_inserted = 0usize;
        let mut consecutive_429 = 0u32;

        loop {
            if field_inserted >= max {
                break;
            }

            // S2 search API requires a non-empty query; use the field name itself
            let url = format!(
                "{API_BASE}/paper/search?query={field}&fieldsOfStudy={field}&fields=title,abstract,year,fieldsOfStudy,citationCount&offset={offset}&limit={BATCH_SIZE}&minCitationCount={}",
                self.min_citations,
            );

            let mut req = client.get(&url);
            if let Some(ref key) = self.api_key {
                req = req.header("x-api-key", key);
            }

            let resp = req.send()?;

            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                consecutive_429 += 1;
                if consecutive_429 > 5 {
                    warn!("too many consecutive rate limits for field {field}, stopping");
                    break;
                }
                let wait = if self.api_key.is_some() { 5 } else { 30 * consecutive_429 as u64 };
                info!("rate limited ({consecutive_429}/5), waiting {wait}s for {field}...");
                std::thread::sleep(std::time::Duration::from_secs(wait));
                continue;
            }
            consecutive_429 = 0;

            if !resp.status().is_success() {
                warn!("API error: {} for field {field}", resp.status());
                break;
            }

            let data: SearchResponse = resp.json()?;

            if data.data.is_empty() {
                break;
            }

            for paper in &data.data {
                if field_inserted >= max {
                    break;
                }

                let title = match &paper.title {
                    Some(t) if !t.is_empty() => t.clone(),
                    _ => {
                        stats.skipped += 1;
                        continue;
                    }
                };

                let abstract_text = match &paper.abstract_text {
                    Some(a) if a.len() >= 100 => a.clone(),
                    _ => {
                        stats.skipped += 1;
                        continue;
                    }
                };

                let slug = clean::make_slug(&title, 80);
                if slug.is_empty() || db.article_exists(&slug).unwrap_or(true) {
                    stats.skipped += 1;
                    continue;
                }

                let body = clean::clean_text(&abstract_text);
                if body.len() < 100 {
                    stats.skipped += 1;
                    continue;
                }

                let tokens = (body.len() / 4) as u32;
                let article = Article {
                    slug,
                    title,
                    body,
                    stage: Stage::Raw,
                    source: Source::S2orc,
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
                        field_inserted += 1;
                    }
                    Err(e) => {
                        tracing::debug!("insert error: {e}");
                        stats.errors += 1;
                    }
                }
            }

            // Move to next page
            match data.next {
                Some(n) => offset = n,
                None => break,
            }

            // Rate limit: without API key, S2 allows ~1 req/3s
            if self.api_key.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(3000));
            } else {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stem_fields_are_valid() {
        assert!(STEM_FIELDS.len() >= 5);
        for field in STEM_FIELDS {
            assert!(!field.is_empty());
        }
    }
}
