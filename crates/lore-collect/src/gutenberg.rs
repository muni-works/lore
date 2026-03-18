//! Project Gutenberg collector.
//!
//! Fetches science/engineering/mathematics books from Project Gutenberg
//! via the Gutendex API, downloading plain text versions.

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const API_BASE: &str = "https://gutendex.com/books/";

/// Topics to query for STEM books.
const TOPICS: &[&str] = &[
    "science",
    "technology",
    "engineering",
    "mathematics",
    "physics",
    "chemistry",
    "biology",
    "astronomy",
    "geology",
    "medicine",
];

/// Rate limit delay between requests.
const RATE_LIMIT_MS: u64 = 1000;

#[derive(Debug, Deserialize)]
struct GutendexResponse {
    #[allow(dead_code)]
    count: Option<u64>,
    next: Option<String>,
    results: Vec<GutendexBook>,
}

#[derive(Debug, Deserialize)]
struct GutendexBook {
    id: u64,
    title: String,
    formats: std::collections::HashMap<String, String>,
}

pub struct GutenbergCollector;

impl Default for GutenbergCollector {
    fn default() -> Self {
        Self
    }
}

impl Collector for GutenbergCollector {
    fn name(&self) -> &str {
        "gutenberg"
    }

    #[instrument(skip(self, db), fields(collector = "gutenberg", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(10_000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();

        info!("collecting up to {max_articles} books from Project Gutenberg");

        conn.execute_batch("BEGIN")?;

        for topic in TOPICS {
            if stats.inserted >= max_articles {
                break;
            }

            let remaining = max_articles - stats.inserted;
            match self.collect_topic(&client, db, topic, remaining, &mut stats) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error collecting topic {topic}: {e}");
                    stats.errors += 1;
                }
            }

            conn.execute_batch("COMMIT")?;
            conn.execute_batch("BEGIN")?;

            info!(
                "topic {topic}: {} inserted, {} skipped, {} errors total",
                stats.inserted, stats.skipped, stats.errors
            );
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "gutenberg collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl GutenbergCollector {
    fn collect_topic(
        &self,
        client: &reqwest::blocking::Client,
        db: &lore_db::LoreDb,
        topic: &str,
        max: usize,
        stats: &mut CollectStats,
    ) -> Result<()> {
        let mut topic_inserted = 0usize;
        let mut url = format!("{API_BASE}?topic={topic}&mime_type=text%2Fplain");

        loop {
            if topic_inserted >= max {
                break;
            }

            let resp = client.get(&url).send()?;

            if !resp.status().is_success() {
                warn!("API error: {} for topic {topic}", resp.status());
                break;
            }

            let data: GutendexResponse = resp.json()?;

            if data.results.is_empty() {
                break;
            }

            for book in &data.results {
                if topic_inserted >= max {
                    break;
                }

                let slug = format!("gutenberg-{}", book.id);

                if db.article_exists(&slug).unwrap_or(true) {
                    stats.skipped += 1;
                    continue;
                }

                // Find plain text URL: prefer "text/plain; charset=utf-8", fallback to "text/plain"
                let text_url = book
                    .formats
                    .get("text/plain; charset=utf-8")
                    .or_else(|| book.formats.get("text/plain; charset=us-ascii"))
                    .or_else(|| book.formats.get("text/plain"));

                let text_url = match text_url {
                    Some(u) => u.clone(),
                    None => {
                        stats.skipped += 1;
                        continue;
                    }
                };

                // Rate limit before downloading the full text
                std::thread::sleep(std::time::Duration::from_millis(RATE_LIMIT_MS));

                // Download the full text
                let text_resp = match client.get(&text_url).send() {
                    Ok(r) => r,
                    Err(e) => {
                        warn!("failed to download text for book {}: {e}", book.id);
                        stats.errors += 1;
                        continue;
                    }
                };

                if !text_resp.status().is_success() {
                    warn!(
                        "text download error: {} for book {}",
                        text_resp.status(),
                        book.id
                    );
                    stats.errors += 1;
                    continue;
                }

                let raw_text = match text_resp.text() {
                    Ok(t) => t,
                    Err(e) => {
                        warn!("failed to read text for book {}: {e}", book.id);
                        stats.errors += 1;
                        continue;
                    }
                };

                let body = clean::clean_text(&strip_gutenberg_header_footer(&raw_text));

                // Skip very short texts
                if body.len() < 500 {
                    stats.skipped += 1;
                    continue;
                }

                let tokens = (body.len() / 4) as u32;
                let article = Article {
                    slug,
                    title: book.title.clone(),
                    body,
                    stage: Stage::Raw,
                    source: Source::Gutenberg,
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
                        topic_inserted += 1;
                        info!("inserted book {}: {}", book.id, book.title);
                    }
                    Err(e) => {
                        tracing::debug!("insert error: {e}");
                        stats.errors += 1;
                    }
                }
            }

            // Move to next page
            match data.next {
                Some(next_url) => url = next_url,
                None => break,
            }

            // Rate limit between page fetches
            std::thread::sleep(std::time::Duration::from_millis(RATE_LIMIT_MS));
        }

        Ok(())
    }
}

/// Strip Project Gutenberg boilerplate header/footer from book text.
///
/// Gutenberg texts typically have a header ending with "*** START OF" line
/// and a footer starting with "*** END OF" line.
fn strip_gutenberg_header_footer(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();

    let start = lines
        .iter()
        .position(|l| l.contains("*** START OF"))
        .map(|i| i + 1)
        .unwrap_or(0);

    let end = lines
        .iter()
        .rposition(|l| l.contains("*** END OF"))
        .unwrap_or(lines.len());

    lines[start..end].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_are_valid() {
        assert!(TOPICS.len() >= 5);
        for topic in TOPICS {
            assert!(!topic.is_empty());
        }
    }

    #[test]
    fn strip_header_footer() {
        let text = "The Project Gutenberg eBook\n\
                     *** START OF THE PROJECT GUTENBERG EBOOK ***\n\
                     Actual content here.\n\
                     More content.\n\
                     *** END OF THE PROJECT GUTENBERG EBOOK ***\n\
                     Small print.";
        let stripped = strip_gutenberg_header_footer(text);
        assert_eq!(stripped, "Actual content here.\nMore content.");
    }

    #[test]
    fn strip_no_markers() {
        let text = "Just plain text\nwith no markers.";
        let stripped = strip_gutenberg_header_footer(text);
        assert_eq!(stripped, text);
    }

    #[test]
    fn slug_format() {
        let slug = format!("gutenberg-{}", 12345);
        assert_eq!(slug, "gutenberg-12345");
    }
}
