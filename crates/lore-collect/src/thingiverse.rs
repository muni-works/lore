//! Thingiverse collector.
//!
//! Fetches 3D-printable design descriptions from the Thingiverse API,
//! targeting engineering and mechanical designs.

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const API_BASE: &str = "https://api.thingiverse.com";

/// Engineering-relevant search terms.
const SEARCH_TERMS: &[&str] = &[
    "mechanical",
    "gear",
    "bearing",
    "bracket",
    "enclosure",
    "joint",
    "parametric",
    "functional",
    "engineering",
    "mechanism",
];

/// Rate limit delay between requests.
const RATE_LIMIT_MS: u64 = 1000;

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    hits: Vec<ThingHit>,
}

#[derive(Debug, Deserialize)]
struct ThingHit {
    id: u64,
    name: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ThingDetail {
    #[allow(dead_code)]
    id: u64,
    #[allow(dead_code)]
    name: Option<String>,
    description: Option<String>,
    instructions: Option<String>,
    #[allow(dead_code)]
    description_html: Option<String>,
    details: Option<String>,
}

pub struct ThingiverseCollector {
    /// Thingiverse API token (app token or OAuth token).
    pub token: Option<String>,
}

impl Default for ThingiverseCollector {
    fn default() -> Self {
        Self {
            token: std::env::var("THINGIVERSE_TOKEN").ok(),
        }
    }
}

impl Collector for ThingiverseCollector {
    fn name(&self) -> &str {
        "thingiverse"
    }

    #[instrument(skip(self, db), fields(collector = "thingiverse", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(10_000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();

        if self.token.is_none() {
            warn!("THINGIVERSE_TOKEN not set; requests may fail with 401");
        }

        info!(
            "collecting up to {max_articles} things from Thingiverse ({} search terms)",
            SEARCH_TERMS.len()
        );

        conn.execute_batch("BEGIN")?;

        for term in SEARCH_TERMS {
            if stats.inserted >= max_articles {
                break;
            }

            let remaining = max_articles - stats.inserted;
            match self.collect_term(&client, db, term, remaining, &mut stats) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error collecting term '{term}': {e}");
                    stats.errors += 1;
                }
            }

            conn.execute_batch("COMMIT")?;
            conn.execute_batch("BEGIN")?;

            info!(
                "term '{term}': {} inserted, {} skipped, {} errors total",
                stats.inserted, stats.skipped, stats.errors
            );
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "thingiverse collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl ThingiverseCollector {
    fn collect_term(
        &self,
        client: &reqwest::blocking::Client,
        db: &lore_db::LoreDb,
        term: &str,
        max: usize,
        stats: &mut CollectStats,
    ) -> Result<()> {
        let mut page: u32 = 1;
        let mut term_inserted = 0usize;

        loop {
            if term_inserted >= max {
                break;
            }

            let url = format!(
                "{API_BASE}/search/{term}?per_page=100&page={page}"
            );

            let resp = self.send_request(client, &url)?;

            if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                warn!("401 Unauthorized — set THINGIVERSE_TOKEN env var");
                break;
            }

            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                warn!("rate limited on search, waiting 10s...");
                std::thread::sleep(std::time::Duration::from_secs(10));
                continue;
            }

            if !resp.status().is_success() {
                warn!("API error: {} for term '{term}' page {page}", resp.status());
                break;
            }

            let hits: Vec<ThingHit> = match resp.json::<SearchResponse>() {
                Ok(sr) => sr.hits,
                Err(_) => {
                    // Thingiverse API sometimes returns a bare array
                    // Try re-fetching and parsing as array — but we already consumed body.
                    // Just break on parse failure.
                    warn!("failed to parse search response for '{term}' page {page}");
                    break;
                }
            };

            if hits.is_empty() {
                break;
            }

            for hit in &hits {
                if term_inserted >= max {
                    break;
                }

                let slug = format!("thingiverse-{}", hit.id);

                if db.article_exists(&slug).unwrap_or(true) {
                    stats.skipped += 1;
                    continue;
                }

                // Check if the search result has enough description inline
                let body_from_search = hit.description.as_deref().unwrap_or("");

                // Fetch full details for richer description
                let body = match self.fetch_thing_detail(client, hit.id) {
                    Ok(detail) => {
                        let mut parts = Vec::new();
                        if let Some(ref d) = detail.description {
                            if !d.is_empty() {
                                parts.push(d.as_str());
                            }
                        }
                        if let Some(ref inst) = detail.instructions {
                            if !inst.is_empty() {
                                parts.push(inst.as_str());
                            }
                        }
                        if let Some(ref det) = detail.details {
                            if !det.is_empty() {
                                parts.push(det.as_str());
                            }
                        }
                        if parts.is_empty() {
                            body_from_search.to_string()
                        } else {
                            parts.join("\n\n")
                        }
                    }
                    Err(e) => {
                        tracing::debug!("failed to fetch thing {}: {e}", hit.id);
                        body_from_search.to_string()
                    }
                };

                let title = hit.name.clone().unwrap_or_default();
                if title.is_empty() {
                    stats.skipped += 1;
                    continue;
                }

                let body = clean::clean_text(&body);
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
                    source: Source::Thingiverse,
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
                        term_inserted += 1;
                    }
                    Err(e) => {
                        tracing::debug!("insert error: {e}");
                        stats.errors += 1;
                    }
                }
            }

            page += 1;

            // Rate limit
            std::thread::sleep(std::time::Duration::from_millis(RATE_LIMIT_MS));
        }

        Ok(())
    }

    fn fetch_thing_detail(
        &self,
        client: &reqwest::blocking::Client,
        thing_id: u64,
    ) -> Result<ThingDetail> {
        let url = format!("{API_BASE}/things/{thing_id}");

        std::thread::sleep(std::time::Duration::from_millis(RATE_LIMIT_MS));

        let resp = self.send_request(client, &url)?;

        if !resp.status().is_success() {
            anyhow::bail!("API error {} for thing {thing_id}", resp.status());
        }

        let detail: ThingDetail = resp.json()?;
        Ok(detail)
    }

    fn send_request(
        &self,
        client: &reqwest::blocking::Client,
        url: &str,
    ) -> Result<reqwest::blocking::Response> {
        let mut req = client.get(url);
        if let Some(ref token) = self.token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        Ok(req.send()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_terms_are_valid() {
        assert!(SEARCH_TERMS.len() >= 5);
        for term in SEARCH_TERMS {
            assert!(!term.is_empty());
        }
    }

    #[test]
    fn slug_format() {
        let slug = format!("thingiverse-{}", 12345u64);
        assert_eq!(slug, "thingiverse-12345");
    }
}
