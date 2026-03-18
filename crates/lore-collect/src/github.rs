//! GitHub code collector for CAD source files.
//!
//! Searches GitHub for OpenSCAD (.scad) and CadQuery (Python with cadquery
//! imports) files, downloads raw content, and inserts them as raw articles.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{debug, info, instrument, warn};

use crate::{CollectStats, Collector};

const SEARCH_API: &str = "https://api.github.com/search/code";
const RAW_BASE: &str = "https://raw.githubusercontent.com";
const USER_AGENT: &str = "lore-collect/0.1 (github-cad-collector)";

/// Per-page limit for GitHub search results (max 100).
const PER_PAGE: u32 = 100;

/// Sleep when fewer than this many requests remain.
const RATE_LIMIT_FLOOR: u32 = 5;

/// Queries to run against the GitHub code search API.
const QUERIES: &[(&str, &str)] = &[
    ("openscad", "extension:scad language:OpenSCAD"),
    ("cadquery", "\"import cadquery\" language:Python"),
    ("cadquery-from", "\"from cadquery\" language:Python"),
];

// ── GitHub API response types ──────────────────────────────────────

#[derive(Debug, Deserialize)]
struct SearchResponse {
    total_count: u64,
    #[serde(default)]
    incomplete_results: bool,
    items: Vec<SearchItem>,
}

#[derive(Debug, Deserialize)]
struct SearchItem {
    name: String,
    path: String,
    html_url: String,
    repository: Repository,
}

#[derive(Debug, Deserialize)]
struct Repository {
    full_name: String,
    default_branch: Option<String>,
}

// ── Collector ──────────────────────────────────────────────────────

pub struct GithubCollector {
    /// GitHub personal access token (from GITHUB_TOKEN env var).
    pub token: Option<String>,
}

impl Default for GithubCollector {
    fn default() -> Self {
        Self {
            token: std::env::var("GITHUB_TOKEN").ok(),
        }
    }
}

impl Collector for GithubCollector {
    fn name(&self) -> &str {
        "github"
    }

    #[instrument(skip(self, db), fields(collector = "github", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(10_000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();

        info!(
            "collecting up to {max_articles} CAD files from GitHub (authenticated: {})",
            self.token.is_some()
        );

        conn.execute_batch("BEGIN")?;

        for &(label, query) in QUERIES {
            if stats.inserted >= max_articles {
                break;
            }

            let remaining = max_articles - stats.inserted;
            match self.collect_query(&client, db, label, query, remaining, &mut stats) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error collecting query {label}: {e}");
                    stats.errors += 1;
                }
            }

            // Commit between queries
            conn.execute_batch("COMMIT")?;
            conn.execute_batch("BEGIN")?;

            info!(
                "query {label}: {} inserted, {} skipped, {} errors total",
                stats.inserted, stats.skipped, stats.errors
            );
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "github collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl GithubCollector {
    fn collect_query(
        &self,
        client: &reqwest::blocking::Client,
        db: &lore_db::LoreDb,
        label: &str,
        query: &str,
        max: usize,
        stats: &mut CollectStats,
    ) -> Result<()> {
        let mut page: u32 = 1;
        let mut query_inserted = 0usize;

        loop {
            if query_inserted >= max {
                break;
            }

            // GitHub search API caps at page * per_page <= 1000
            if page * PER_PAGE > 1000 {
                info!("reached GitHub search pagination limit (1000 results) for {label}");
                break;
            }

            let url = format!(
                "{SEARCH_API}?q={}&per_page={PER_PAGE}&page={page}",
                urlencoding::encode(query),
            );

            let mut req = client.get(&url).header("User-Agent", USER_AGENT);
            if let Some(ref token) = self.token {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
            req = req.header("Accept", "application/vnd.github+json");

            let resp = req.send().context("GitHub search API request failed")?;

            // Check rate limit headers before parsing body
            self.check_rate_limit(&resp);

            if resp.status() == reqwest::StatusCode::FORBIDDEN
                || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            {
                warn!("rate limited on page {page} for {label}, stopping this query");
                // Sleep 60s and bail from this query
                std::thread::sleep(std::time::Duration::from_secs(60));
                break;
            }

            if resp.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
                warn!("GitHub returned 422 for {label}, query may be invalid");
                break;
            }

            if !resp.status().is_success() {
                warn!("GitHub API error: {} for {label}", resp.status());
                break;
            }

            let data: SearchResponse = resp.json().context("failed to parse search response")?;

            if page == 1 {
                info!(
                    "{label}: {total} total results (incomplete: {inc})",
                    total = data.total_count,
                    inc = data.incomplete_results,
                );
            }

            if data.items.is_empty() {
                break;
            }

            for item in &data.items {
                if query_inserted >= max {
                    break;
                }

                match self.process_item(client, db, item, stats) {
                    Ok(true) => query_inserted += 1,
                    Ok(false) => {} // skipped
                    Err(e) => {
                        debug!("error processing {}: {e}", item.html_url);
                        stats.errors += 1;
                    }
                }
            }

            page += 1;

            // Rate-limit delay between pages
            let delay = if self.token.is_some() { 2 } else { 6 };
            std::thread::sleep(std::time::Duration::from_secs(delay));
        }

        Ok(())
    }

    /// Process a single search result item. Returns Ok(true) if inserted.
    fn process_item(
        &self,
        client: &reqwest::blocking::Client,
        db: &lore_db::LoreDb,
        item: &SearchItem,
        stats: &mut CollectStats,
    ) -> Result<bool> {
        let (owner, repo) = item
            .repository
            .full_name
            .split_once('/')
            .context("invalid full_name")?;

        let slug = make_github_slug(owner, repo, &item.path);

        if db.article_exists(&slug).unwrap_or(true) {
            stats.skipped += 1;
            return Ok(false);
        }

        // Download raw file content
        let branch = item
            .repository
            .default_branch
            .as_deref()
            .unwrap_or("main");
        let raw_url = format!("{RAW_BASE}/{owner}/{repo}/{branch}/{}", item.path);

        let mut req = client.get(&raw_url).header("User-Agent", USER_AGENT);
        if let Some(ref token) = self.token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }

        let resp = req.send().context("raw content download failed")?;

        if !resp.status().is_success() {
            // Try with "master" branch as fallback
            let raw_url_master = format!("{RAW_BASE}/{owner}/{repo}/master/{}", item.path);
            let mut req2 = client
                .get(&raw_url_master)
                .header("User-Agent", USER_AGENT);
            if let Some(ref token) = self.token {
                req2 = req2.header("Authorization", format!("Bearer {token}"));
            }
            let resp2 = req2.send()?;
            if !resp2.status().is_success() {
                stats.skipped += 1;
                return Ok(false);
            }
            return self.insert_article(db, &slug, &item.name, owner, repo, resp2.text()?, stats);
        }

        let body = resp.text()?;
        self.insert_article(db, &slug, &item.name, owner, repo, body, stats)
    }

    fn insert_article(
        &self,
        db: &lore_db::LoreDb,
        slug: &str,
        filename: &str,
        owner: &str,
        repo: &str,
        body: String,
        stats: &mut CollectStats,
    ) -> Result<bool> {
        // Skip empty or very small files
        if body.trim().len() < 50 {
            stats.skipped += 1;
            return Ok(false);
        }

        let title = format!("{filename} ({owner}/{repo})");
        let tokens = (body.len() / 4) as u32;

        let article = Article {
            slug: slug.to_string(),
            title,
            body,
            stage: Stage::Raw,
            source: Source::Github,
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
                Ok(true)
            }
            Err(e) => {
                debug!("insert error for {slug}: {e}");
                stats.errors += 1;
                Ok(false)
            }
        }
    }

    /// Check the X-RateLimit-Remaining header and sleep if low.
    fn check_rate_limit(&self, resp: &reqwest::blocking::Response) {
        let remaining = resp
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u32>().ok());

        let reset = resp
            .headers()
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());

        if let Some(rem) = remaining {
            debug!("GitHub rate limit remaining: {rem}");

            if rem <= RATE_LIMIT_FLOOR {
                // Calculate sleep duration from reset timestamp
                let sleep_secs = reset
                    .map(|r| {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        if r > now { r - now + 1 } else { 10 }
                    })
                    .unwrap_or(60);

                info!("rate limit low ({rem} remaining), sleeping {sleep_secs}s until reset");
                std::thread::sleep(std::time::Duration::from_secs(sleep_secs));
            }
        }
    }
}

/// Build a slug like "github-{owner}-{repo}-{short_hash}".
fn make_github_slug(owner: &str, repo: &str, path: &str) -> String {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    let hash = hasher.finish();
    let short_hash = format!("{:x}", hash);
    let short_hash = &short_hash[..8.min(short_hash.len())];
    format!("github-{owner}-{repo}-{short_hash}")
}

// Inline URL-encoding helper to avoid adding a new dependency.
mod urlencoding {
    pub fn encode(input: &str) -> String {
        let mut out = String::with_capacity(input.len() * 2);
        for byte in input.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(byte as char);
                }
                _ => {
                    out.push('%');
                    out.push_str(&format!("{byte:02X}"));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_format() {
        let slug = make_github_slug("alice", "models", "src/gear.scad");
        assert!(slug.starts_with("github-alice-models-"));
        assert!(slug.len() <= 80);
    }

    #[test]
    fn slug_uniqueness() {
        let a = make_github_slug("alice", "repo", "src/a.scad");
        let b = make_github_slug("alice", "repo", "src/b.scad");
        assert_ne!(a, b);
    }

    #[test]
    fn slug_deterministic() {
        let a = make_github_slug("alice", "repo", "src/a.scad");
        let b = make_github_slug("alice", "repo", "src/a.scad");
        assert_eq!(a, b);
    }

    #[test]
    fn url_encode_basic() {
        assert_eq!(urlencoding::encode("hello world"), "hello%20world");
        assert_eq!(
            urlencoding::encode("language:OpenSCAD"),
            "language%3AOpenSCAD"
        );
    }
}
