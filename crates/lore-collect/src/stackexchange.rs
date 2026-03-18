//! StackExchange collector via the public API v2.3.
//!
//! Fetches top-voted questions with accepted answers from engineering-relevant
//! SE sites and stores Q+A pairs as raw articles.

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{debug, info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const API_BASE: &str = "https://api.stackexchange.com/2.3";

/// Pause between API pages to stay under rate limits.
const PAGE_DELAY: std::time::Duration = std::time::Duration::from_millis(1000);

/// Engineering-relevant StackExchange sites to collect from.
const SITES: &[&str] = &[
    "physics",
    "math",
    "engineering",
    "electronics",
    "chemistry",
    "biology",
    "datascience",
    "robotics",
];

// ── API response types ──────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct ApiResponse {
    items: Vec<Question>,
    has_more: bool,
    #[serde(default)]
    quota_remaining: u32,
}

#[derive(Debug, Deserialize)]
struct Question {
    question_id: u64,
    title: String,
    body: Option<String>,
    accepted_answer_id: Option<u64>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AnswerResponse {
    items: Vec<Answer>,
}

#[derive(Debug, Deserialize)]
struct Answer {
    body: Option<String>,
}

// ── Collector ───────────────────────────────────────────────────────

pub struct StackExchangeCollector {
    sites: Vec<String>,
    client: reqwest::blocking::Client,
    api_key: Option<String>,
}

impl Default for StackExchangeCollector {
    fn default() -> Self {
        Self {
            sites: SITES.iter().map(|s| (*s).to_string()).collect(),
            client: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("failed to build HTTP client"),
            api_key: std::env::var("STACKEXCHANGE_KEY").ok(),
        }
    }
}

impl StackExchangeCollector {
    /// Fetch a page of top-voted questions (with body) for a site.
    fn fetch_questions(&self, site: &str, page: u32) -> Result<ApiResponse> {
        let mut url = format!(
            "{API_BASE}/questions?order=desc&sort=votes&site={site}\
             &filter=withbody&pagesize=100&page={page}"
        );
        if let Some(ref key) = self.api_key {
            url.push_str(&format!("&key={key}"));
        }

        debug!("fetching questions: {url}");
        let resp = self
            .client
            .get(&url)
            .send()
            .context("SE questions request failed")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            anyhow::bail!("SE API returned {status}: {body}");
        }

        // SE API returns gzip-compressed JSON; reqwest handles decompression.
        let data: ApiResponse = resp.json().context("failed to parse SE questions response")?;
        Ok(data)
    }

    /// Fetch a single answer by ID.
    fn fetch_answer(&self, answer_id: u64, site: &str) -> Result<Option<String>> {
        let mut url = format!(
            "{API_BASE}/answers/{answer_id}?site={site}&filter=withbody"
        );
        if let Some(ref key) = self.api_key {
            url.push_str(&format!("&key={key}"));
        }

        debug!("fetching answer {answer_id} on {site}");
        let resp = self
            .client
            .get(&url)
            .send()
            .context("SE answer request failed")?;

        if !resp.status().is_success() {
            return Ok(None);
        }

        let data: AnswerResponse = resp.json().context("failed to parse SE answer response")?;
        Ok(data.items.into_iter().next().and_then(|a| a.body))
    }
}

impl Collector for StackExchangeCollector {
    fn name(&self) -> &str {
        "stackexchange"
    }

    #[instrument(skip(self, db), fields(collector = "stackexchange", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max = limit.unwrap_or(usize::MAX);
        let mut stats = CollectStats::default();

        for site in &self.sites {
            if stats.inserted >= max {
                break;
            }

            info!("collecting top questions from {site}.stackexchange.com");
            let mut page = 1u32;

            loop {
                if stats.inserted >= max {
                    break;
                }

                let resp = match self.fetch_questions(site, page) {
                    Ok(r) => r,
                    Err(e) => {
                        warn!("error fetching {site} page {page}: {e}");
                        stats.errors += 1;
                        break;
                    }
                };

                if resp.quota_remaining < 10 {
                    warn!("SE API quota nearly exhausted ({} remaining), stopping", resp.quota_remaining);
                    break;
                }

                let conn = db.conn();
                conn.execute_batch("BEGIN")?;

                for q in &resp.items {
                    if stats.inserted >= max {
                        break;
                    }

                    // Skip questions without an accepted answer
                    let answer_id = match q.accepted_answer_id {
                        Some(id) => id,
                        None => {
                            stats.skipped += 1;
                            continue;
                        }
                    };

                    let slug = format!("se-{site}-{}", q.question_id);

                    // Skip if already collected
                    if db.article_exists(&slug).unwrap_or(true) {
                        stats.skipped += 1;
                        continue;
                    }

                    let q_body = match q.body {
                        Some(ref b) => strip_html(b),
                        None => {
                            stats.skipped += 1;
                            continue;
                        }
                    };

                    // Fetch the accepted answer
                    std::thread::sleep(PAGE_DELAY);
                    let a_body = match self.fetch_answer(answer_id, site) {
                        Ok(Some(html)) => strip_html(&html),
                        Ok(None) => {
                            stats.skipped += 1;
                            continue;
                        }
                        Err(e) => {
                            debug!("error fetching answer {answer_id}: {e}");
                            stats.errors += 1;
                            continue;
                        }
                    };

                    let body = format!("Q: {q_body}\n\nA: {a_body}");
                    let body = clean::clean_text(&body);

                    if body.len() < 100 {
                        stats.skipped += 1;
                        continue;
                    }

                    let tokens = (body.len() / 4) as u32;

                    let article = Article {
                        slug,
                        title: clean::clean_text(&q.title),
                        body,
                        stage: Stage::Raw,
                        source: Source::StackExchange,
                        parent_slug: None,
                        parent2_slug: None,
                        complexity: None,
                        domains: q.tags.clone(),
                        quality: None,
                        tokens: Some(tokens),
                        created_at: Utc::now(),
                    };

                    match db.upsert_article(&article) {
                        Ok(()) => stats.inserted += 1,
                        Err(e) => {
                            debug!("insert error for {}: {e}", q.question_id);
                            stats.errors += 1;
                        }
                    }
                }

                conn.execute_batch("COMMIT")?;

                if stats.inserted > 0 && page % 5 == 0 {
                    info!(
                        "{site} progress: page {page}, {} inserted, {} skipped",
                        stats.inserted, stats.skipped
                    );
                }

                if !resp.has_more {
                    break;
                }

                page += 1;
                std::thread::sleep(PAGE_DELAY);
            }
        }

        info!(
            "stackexchange collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

/// Strip HTML tags and decode common entities to plain text.
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;

    for ch in html.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }

    // Decode common HTML entities
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_basic() {
        assert_eq!(strip_html("<p>Hello <b>world</b></p>"), "Hello world");
    }

    #[test]
    fn strip_html_entities() {
        assert_eq!(strip_html("a &amp; b &lt; c &gt; d"), "a & b < c > d");
    }

    #[test]
    fn strip_html_nested() {
        assert_eq!(
            strip_html("<div><p>text <a href=\"#\">link</a></p></div>"),
            "text link"
        );
    }

    #[test]
    fn sites_list_complete() {
        assert_eq!(SITES.len(), 8);
        assert!(SITES.contains(&"physics"));
        assert!(SITES.contains(&"robotics"));
    }

    #[test]
    fn slug_format() {
        let slug = format!("se-{}-{}", "physics", 12345);
        assert_eq!(slug, "se-physics-12345");
    }
}
