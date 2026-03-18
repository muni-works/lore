//! USPTO patent collector.
//!
//! Fetches patent abstracts from the PatentsView API,
//! filtered for STEM-relevant CPC classification codes.

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const API_BASE: &str = "https://api.patentsview.org/patents/query";

/// CPC section codes for STEM patents.
/// A = Human Necessities (medical/biotech), B = Operations/Transport,
/// C = Chemistry/Metallurgy, F = Mechanical Engineering,
/// G = Physics, H = Electricity
const STEM_CPC_SECTIONS: &[&str] = &["A61", "B01", "C01", "C07", "C08", "C12", "F01", "G01", "G06", "H01", "H02"];

/// Batch size per API request.
const PAGE_SIZE: usize = 100;

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct PatentsResponse {
    patents: Option<Vec<PatentRecord>>,
    count: Option<u64>,
    total_patent_count: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct PatentRecord {
    patent_number: Option<String>,
    patent_title: Option<String>,
    patent_abstract: Option<String>,
    patent_date: Option<String>,
}

pub struct PatentCollector {
    /// Year range start (inclusive).
    pub year_from: u32,
}

impl Default for PatentCollector {
    fn default() -> Self {
        Self { year_from: 2015 }
    }
}

impl Collector for PatentCollector {
    fn name(&self) -> &str {
        "patent"
    }

    #[instrument(skip(self, db), fields(collector = "patent", limit, year_from = self.year_from))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(50_000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();
        conn.execute_batch("BEGIN")?;

        info!(
            "collecting up to {max_articles} patents from PatentsView (CPC sections: {:?}, from {})",
            STEM_CPC_SECTIONS, self.year_from
        );

        for cpc in STEM_CPC_SECTIONS {
            if stats.inserted >= max_articles {
                break;
            }

            let remaining = max_articles - stats.inserted;
            match self.collect_cpc(&client, db, cpc, remaining, &mut stats) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error collecting CPC {cpc}: {e}");
                    stats.errors += 1;
                }
            }

            conn.execute_batch("COMMIT")?;
            conn.execute_batch("BEGIN")?;

            info!(
                "CPC {cpc}: {} inserted, {} skipped total",
                stats.inserted, stats.skipped
            );
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "patent collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl PatentCollector {
    fn collect_cpc(
        &self,
        client: &reqwest::blocking::Client,
        db: &lore_db::LoreDb,
        cpc: &str,
        max: usize,
        stats: &mut CollectStats,
    ) -> Result<()> {
        let mut page = 1u32;
        let mut cpc_inserted = 0usize;

        loop {
            if cpc_inserted >= max {
                break;
            }

            // PatentsView query format
            let query = serde_json::json!({
                "q": {
                    "_and": [
                        {"_begins": {"cpc_subgroup_id": cpc}},
                        {"_gte": {"patent_date": format!("{}-01-01", self.year_from)}}
                    ]
                },
                "f": ["patent_number", "patent_title", "patent_abstract", "patent_date"],
                "o": {
                    "page": page,
                    "per_page": PAGE_SIZE,
                },
            });

            let resp = client
                .post(API_BASE)
                .json(&query)
                .send()?;

            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                info!("rate limited, waiting 10s...");
                std::thread::sleep(std::time::Duration::from_secs(10));
                continue;
            }

            if !resp.status().is_success() {
                warn!("PatentsView API error: {} for CPC {cpc}", resp.status());
                break;
            }

            let data: PatentsResponse = resp.json()?;
            let patents = match data.patents {
                Some(p) if !p.is_empty() => p,
                _ => break,
            };

            let batch_len = patents.len();

            for patent in &patents {
                if cpc_inserted >= max {
                    break;
                }

                let title = match &patent.patent_title {
                    Some(t) if !t.is_empty() => t.clone(),
                    _ => {
                        stats.skipped += 1;
                        continue;
                    }
                };

                let abstract_text = match &patent.patent_abstract {
                    Some(a) if a.len() >= 50 => a.clone(),
                    _ => {
                        stats.skipped += 1;
                        continue;
                    }
                };

                let patent_num = patent.patent_number.as_deref().unwrap_or("unknown");
                let slug = clean::make_slug(&format!("patent-{patent_num}-{title}"), 80);
                if slug.is_empty() || db.article_exists(&slug).unwrap_or(true) {
                    stats.skipped += 1;
                    continue;
                }

                let body = clean::clean_text(&abstract_text);
                if body.len() < 50 {
                    stats.skipped += 1;
                    continue;
                }

                let tokens = (body.len() / 4) as u32;
                let article = Article {
                    slug,
                    title,
                    body,
                    stage: Stage::Raw,
                    source: Source::Patent,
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
                        cpc_inserted += 1;
                    }
                    Err(e) => {
                        tracing::debug!("insert error: {e}");
                        stats.errors += 1;
                    }
                }
            }

            // If we got fewer than PAGE_SIZE, we're at the end
            if batch_len < PAGE_SIZE {
                break;
            }

            page += 1;

            // Rate limit
            std::thread::sleep(std::time::Duration::from_millis(500));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpc_sections_not_empty() {
        assert!(STEM_CPC_SECTIONS.len() >= 5);
    }
}
