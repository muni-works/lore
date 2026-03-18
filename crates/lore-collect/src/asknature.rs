//! AskNature (Biomimicry Institute) collector.
//!
//! Fetches biological strategy profiles from AskNature. Uses the WordPress
//! REST API to enumerate strategies, then scrapes individual strategy pages
//! for full content (the API does not expose body text).

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{debug, info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const API_BASE: &str = "https://asknature.org/wp-json/wp/v2";
const SITE_BASE: &str = "https://asknature.org";
const PAGE_SIZE: u32 = 100;
const RATE_LIMIT_MS: u64 = 2000;

/// A strategy entry from the WordPress REST API (listing only).
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct WpStrategy {
    id: u64,
    slug: String,
    title: WpRendered,
}

#[derive(Debug, Deserialize)]
struct WpRendered {
    rendered: String,
}

pub struct AskNatureCollector;

impl Default for AskNatureCollector {
    fn default() -> Self {
        Self
    }
}

impl Collector for AskNatureCollector {
    fn name(&self) -> &str {
        "asknature"
    }

    #[instrument(skip(self, db), fields(collector = "asknature", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(2000);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .user_agent("lore-collector/0.1 (biomimicry research)")
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();

        info!("collecting up to {max_articles} biological strategies from AskNature");

        // Phase 1: enumerate all strategies via WP REST API
        let strategies = self.fetch_strategy_index(&client, max_articles)?;
        info!("found {} strategies in index", strategies.len());

        conn.execute_batch("BEGIN")?;

        // Phase 2: fetch each strategy page and extract content
        for (i, entry) in strategies.iter().enumerate() {
            if stats.inserted >= max_articles {
                break;
            }

            let slug = format!("asknature-{}", entry.slug);

            // Skip if already in DB
            if db.article_exists(&slug).unwrap_or(true) {
                stats.skipped += 1;
                continue;
            }

            let title = html_decode(&entry.title.rendered);
            if title.is_empty() {
                stats.skipped += 1;
                continue;
            }

            match self.fetch_strategy_content(&client, &entry.slug) {
                Ok(body) => {
                    let body = clean::clean_text(&body);
                    if body.len() < 100 {
                        debug!("skipping {slug}: body too short ({} bytes)", body.len());
                        stats.skipped += 1;
                    } else {
                        let tokens = (body.len() / 4) as u32;
                        let article = Article {
                            slug,
                            title,
                            body,
                            stage: Stage::Raw,
                            source: Source::AskNature,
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
                            }
                            Err(e) => {
                                debug!("insert error for {}: {e}", article.slug);
                                stats.errors += 1;
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!("failed to fetch strategy {}: {e}", entry.slug);
                    stats.errors += 1;
                }
            }

            // Commit every 50 articles
            if (i + 1) % 50 == 0 {
                conn.execute_batch("COMMIT")?;
                conn.execute_batch("BEGIN")?;
                info!(
                    "progress: {}/{} ({} inserted, {} skipped, {} errors)",
                    i + 1,
                    strategies.len(),
                    stats.inserted,
                    stats.skipped,
                    stats.errors
                );
            }

            // Rate limit
            std::thread::sleep(std::time::Duration::from_millis(RATE_LIMIT_MS));
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "asknature collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl AskNatureCollector {
    /// Fetch the full strategy index from the WordPress REST API.
    /// Paginates through all pages (100 per page) until exhausted.
    fn fetch_strategy_index(
        &self,
        client: &reqwest::blocking::Client,
        max: usize,
    ) -> Result<Vec<WpStrategy>> {
        let mut all = Vec::new();
        let mut page: u32 = 1;

        loop {
            if all.len() >= max {
                break;
            }

            let url = format!(
                "{API_BASE}/strategy?per_page={PAGE_SIZE}&page={page}&_fields=id,slug,title"
            );

            debug!("fetching strategy index page {page}");
            let resp = client.get(&url).send().context("fetching strategy index")?;

            if resp.status() == reqwest::StatusCode::BAD_REQUEST {
                // WP returns 400 when page exceeds total pages
                break;
            }

            if !resp.status().is_success() {
                warn!("API returned {} for strategy index page {page}", resp.status());
                break;
            }

            let entries: Vec<WpStrategy> = resp.json().context("parsing strategy index")?;
            if entries.is_empty() {
                break;
            }

            let count = entries.len();
            all.extend(entries);
            info!("fetched page {page}: {count} strategies (total: {})", all.len());

            if (count as u32) < PAGE_SIZE {
                // Last page
                break;
            }

            page += 1;

            // Rate limit between index pages too
            std::thread::sleep(std::time::Duration::from_millis(RATE_LIMIT_MS));
        }

        Ok(all)
    }

    /// Fetch a single strategy page and extract the text content.
    fn fetch_strategy_content(
        &self,
        client: &reqwest::blocking::Client,
        slug: &str,
    ) -> Result<String> {
        let url = format!("{SITE_BASE}/strategy/{slug}/");
        let resp = client.get(&url).send().context("fetching strategy page")?;

        if !resp.status().is_success() {
            anyhow::bail!("HTTP {} for {url}", resp.status());
        }

        let html = resp.text().context("reading strategy page body")?;
        let body = extract_strategy_text(&html);

        if body.is_empty() {
            anyhow::bail!("no content extracted from {url}");
        }

        Ok(body)
    }
}

/// Extract the main textual content from a strategy page's HTML.
///
/// AskNature uses WordPress with Gutenberg blocks. The strategy text lives
/// in `<p>` and heading tags within the main content area. We strip all HTML
/// tags and decode common entities to produce clean text.
fn extract_strategy_text(html: &str) -> String {
    // Try to isolate the main content area.
    // AskNature wraps content in <main> or <article> or <div class="entry-content">.
    let content_html = extract_content_region(html);

    // Strip script and style blocks
    let cleaned = strip_tags_between(&content_html, "script");
    let cleaned = strip_tags_between(&cleaned, "style");
    let cleaned = strip_tags_between(&cleaned, "nav");
    let cleaned = strip_tags_between(&cleaned, "header");
    let cleaned = strip_tags_between(&cleaned, "footer");

    // Convert <br>, </p>, </div>, </li>, headings to newlines for structure
    let cleaned = cleaned
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n\n")
        .replace("</div>", "\n")
        .replace("</li>", "\n")
        .replace("</h1>", "\n\n")
        .replace("</h2>", "\n\n")
        .replace("</h3>", "\n\n")
        .replace("</h4>", "\n\n");

    // Strip all remaining HTML tags
    let text = strip_all_tags(&cleaned);

    // Decode HTML entities
    let text = html_decode(&text);

    // Collapse whitespace within lines, preserve paragraph breaks
    let lines: Vec<&str> = text
        .lines()
        .map(|l| l.trim())
        .collect();

    let mut result = String::with_capacity(text.len());
    let mut blank_count = 0u32;

    for line in lines {
        if line.is_empty() {
            blank_count += 1;
            if blank_count <= 2 {
                result.push('\n');
            }
        } else {
            blank_count = 0;
            if !result.is_empty() && !result.ends_with('\n') {
                result.push('\n');
            }
            result.push_str(line);
            result.push('\n');
        }
    }

    result.trim().to_string()
}

/// Try to find the main content region of the page.
fn extract_content_region(html: &str) -> String {
    // Try <main...>...</main> first
    if let Some(region) = extract_between_tags(html, "main") {
        return region;
    }
    // Try <article...>...</article>
    if let Some(region) = extract_between_tags(html, "article") {
        return region;
    }
    // Fall back to full HTML
    html.to_string()
}

/// Extract content between the first opening and last closing of a given tag.
fn extract_between_tags(html: &str, tag: &str) -> Option<String> {
    let open_pattern = format!("<{tag}");
    let close_pattern = format!("</{tag}>");

    let start = html.find(&open_pattern)?;
    // Skip past the opening tag's >
    let after_open = html[start..].find('>')? + start + 1;
    let end = html.rfind(&close_pattern)?;

    if after_open < end {
        Some(html[after_open..end].to_string())
    } else {
        None
    }
}

/// Remove everything between <tag...> and </tag> (inclusive).
fn strip_tags_between(html: &str, tag: &str) -> String {
    let mut result = String::with_capacity(html.len());
    let mut remaining = html;
    let open = format!("<{tag}");
    let close = format!("</{tag}>");

    while let Some(start) = remaining.find(&open) {
        result.push_str(&remaining[..start]);
        if let Some(end_offset) = remaining[start..].find(&close) {
            let after_close = start + end_offset + close.len();
            // Skip past the closing >
            remaining = if after_close < remaining.len() {
                &remaining[after_close..]
            } else {
                ""
            };
        } else {
            // No closing tag found; skip to end
            remaining = "";
            break;
        }
    }
    result.push_str(remaining);
    result
}

/// Strip all HTML tags from text.
fn strip_all_tags(html: &str) -> String {
    let mut result = String::with_capacity(html.len());
    let mut in_tag = false;

    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => result.push(ch),
            _ => {}
        }
    }

    result
}

/// Decode common HTML entities.
fn html_decode(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#8217;", "\u{2019}")
        .replace("&#8216;", "\u{2018}")
        .replace("&#8220;", "\u{201C}")
        .replace("&#8221;", "\u{201D}")
        .replace("&#8211;", "\u{2013}")
        .replace("&#8212;", "\u{2014}")
        .replace("&#038;", "&")
        .replace("&nbsp;", " ")
        .replace("&#8230;", "\u{2026}")
        .replace("&rsquo;", "\u{2019}")
        .replace("&lsquo;", "\u{2018}")
        .replace("&rdquo;", "\u{201D}")
        .replace("&ldquo;", "\u{201C}")
        .replace("&ndash;", "\u{2013}")
        .replace("&mdash;", "\u{2014}")
        .replace("&hellip;", "\u{2026}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_decode_basic() {
        assert_eq!(html_decode("&amp; &lt; &gt;"), "& < >");
        assert_eq!(html_decode("spider&#8217;s web"), "spider\u{2019}s web");
    }

    #[test]
    fn strip_all_tags_basic() {
        assert_eq!(strip_all_tags("<p>Hello <b>world</b></p>"), "Hello world");
        assert_eq!(strip_all_tags("no tags here"), "no tags here");
    }

    #[test]
    fn strip_tags_between_removes_scripts() {
        let html = "before<script>alert('x')</script>after";
        assert_eq!(strip_tags_between(html, "script"), "beforeafter");
    }

    #[test]
    fn extract_between_tags_basic() {
        let html = "<div><main class=\"site\">content here</main></div>";
        assert_eq!(
            extract_between_tags(html, "main"),
            Some("content here".into())
        );
    }

    #[test]
    fn extract_strategy_text_strips_html() {
        let html = r#"<html><body><main><h2>The Strategy</h2><p>Leaves produce compounds.</p><p>These help growth.</p></main></body></html>"#;
        let text = extract_strategy_text(html);
        assert!(text.contains("The Strategy"));
        assert!(text.contains("Leaves produce compounds."));
        assert!(!text.contains("<p>"));
    }

    #[test]
    fn slug_prefix() {
        let slug = format!("asknature-{}", "lotus-effect-inspired-self-cleaning");
        assert_eq!(slug, "asknature-lotus-effect-inspired-self-cleaning");
    }
}
