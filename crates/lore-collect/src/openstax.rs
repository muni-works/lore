//! OpenStax textbook collector.
//!
//! Downloads free, peer-reviewed STEM textbooks from OpenStax via their
//! content archive API and converts to plain text articles (one per chapter).

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use serde::Deserialize;
use tracing::{info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const ARCHIVE_BASE: &str = "https://openstax.org/apps/archive";

/// Curated list of OpenStax STEM textbook UUIDs and titles.
/// These are the content IDs from the OpenStax archive.
const TEXTBOOKS: &[(&str, &str)] = &[
    // Physics
    ("d50f6e32-0fda-46ef-a362-9bd36ca7c97d", "University Physics Volume 1"),
    ("7a0f9770-1c44-4acd-9920-1cd9a99f2a1e", "University Physics Volume 2"),
    ("af275420-6050-4707-995c-57b9cc13c358", "University Physics Volume 3"),
    ("031da8d3-b525-429c-80cf-6c8ed997733a", "College Physics 2e"),
    // Chemistry
    ("85abf193-2bd2-4908-8563-90b8a7ac8df6", "Chemistry 2e"),
    ("2d941ab9-ac5b-4eb8-b21c-965b36571571", "Chemistry: Atoms First 2e"),
    // Biology
    ("8d50a0af-948b-4204-a71d-4826cba765b8", "Biology 2e"),
    ("14fb4ad7-39a1-4eee-ab6e-3ef2482e3e22", "Concepts of Biology"),
    ("5c09762c-b540-47d3-9541-dda1f44f16e5", "Microbiology"),
    ("99e127f8-f722-4907-a6b3-2d62fca135ca", "Anatomy and Physiology 2e"),
    // Mathematics
    ("9b08c294-057f-4201-9f48-5d6ad992740d", "Calculus Volume 1"),
    ("1d39a348-071f-4537-85b6-c98912458c3c", "Calculus Volume 2"),
    ("a31cd793-2571-4f19-a88d-6ad3a0f09eb4", "Calculus Volume 3"),
    ("fd53eae1-fa23-47c7-bb1b-972349835c3c", "Precalculus 2e"),
    ("394a1f07-0584-42ee-9ca5-6e8d8086708d", "Intermediate Algebra 2e"),
    ("afe4332a-c97f-4f4e-be3d-4f0e0e6c2f44", "Introductory Statistics 2e"),
    // Astronomy
    ("2e737be8-ea65-48c3-aa0a-9f35b4c6a966", "Astronomy 2e"),
];

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BookInfo {
    title: Option<String>,
    tree: Option<TreeNode>,
}

#[derive(Debug, Deserialize)]
struct TreeNode {
    id: Option<String>,
    title: Option<String>,
    contents: Option<Vec<TreeNode>>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct PageContent {
    content: Option<String>,
    title: Option<String>,
}

pub struct OpenstaxCollector;

impl Default for OpenstaxCollector {
    fn default() -> Self {
        Self
    }
}

impl Collector for OpenstaxCollector {
    fn name(&self) -> &str {
        "openstax"
    }

    #[instrument(skip(self, db), fields(collector = "openstax", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(usize::MAX);
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        let mut stats = CollectStats::default();
        let conn = db.conn();
        conn.execute_batch("BEGIN")?;

        info!("collecting OpenStax textbooks ({} books)", TEXTBOOKS.len());

        for (uuid, book_title) in TEXTBOOKS {
            if stats.inserted >= max_articles {
                break;
            }

            match self.collect_book(&client, db, uuid, book_title, &mut stats, max_articles) {
                Ok(()) => {}
                Err(e) => {
                    warn!("error collecting book {book_title}: {e}");
                    stats.errors += 1;
                }
            }

            // Commit between books
            conn.execute_batch("COMMIT")?;
            conn.execute_batch("BEGIN")?;
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "openstax collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl OpenstaxCollector {
    fn collect_book(
        &self,
        client: &reqwest::blocking::Client,
        db: &lore_db::LoreDb,
        uuid: &str,
        book_title: &str,
        stats: &mut CollectStats,
        max: usize,
    ) -> Result<()> {
        info!("fetching table of contents for {book_title}");

        // Fetch book info + table of contents
        let url = format!("{ARCHIVE_BASE}/contents/{uuid}.json");
        let resp = client.get(&url).send()?;

        if !resp.status().is_success() {
            warn!("failed to fetch book {book_title}: {}", resp.status());
            return Ok(());
        }

        let book: BookInfo = resp.json()?;
        let tree = match book.tree {
            Some(t) => t,
            None => return Ok(()),
        };

        // Collect all page IDs from the tree
        let mut pages: Vec<(String, String)> = Vec::new();
        collect_pages(&tree, book_title, &mut pages);

        info!("{book_title}: found {} pages", pages.len());

        for (page_id, chapter_title) in &pages {
            if stats.inserted >= max {
                break;
            }

            let slug = clean::make_slug(&format!("{book_title} {chapter_title}"), 80);
            if slug.is_empty() || db.article_exists(&slug).unwrap_or(true) {
                stats.skipped += 1;
                continue;
            }

            // Fetch page content
            let page_url = format!("{ARCHIVE_BASE}/contents/{page_id}.json");
            let page_resp = match client.get(&page_url).send() {
                Ok(r) => r,
                Err(e) => {
                    tracing::debug!("failed to fetch page {page_id}: {e}");
                    stats.errors += 1;
                    continue;
                }
            };

            if !page_resp.status().is_success() {
                stats.errors += 1;
                continue;
            }

            let page: PageContent = match page_resp.json() {
                Ok(p) => p,
                Err(e) => {
                    tracing::debug!("failed to parse page {page_id}: {e}");
                    stats.errors += 1;
                    continue;
                }
            };

            let html = match page.content {
                Some(c) if !c.is_empty() => c,
                _ => {
                    stats.skipped += 1;
                    continue;
                }
            };

            // Strip HTML to plain text
            let body = strip_html(&html);
            let body = clean::clean_text(&body);

            if body.len() < 200 {
                stats.skipped += 1;
                continue;
            }

            let title = format!("{book_title}: {chapter_title}");
            let tokens = (body.len() / 4) as u32;

            let article = Article {
                slug,
                title,
                body,
                stage: Stage::Raw,
                source: Source::Openstax,
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec![],
                quality: None,
                tokens: Some(tokens),
                created_at: Utc::now(),
            };

            match db.upsert_article(&article) {
                Ok(()) => stats.inserted += 1,
                Err(e) => {
                    tracing::debug!("insert error: {e}");
                    stats.errors += 1;
                }
            }

            // Be nice to OpenStax servers
            std::thread::sleep(std::time::Duration::from_millis(200));
        }

        Ok(())
    }
}

/// Recursively collect page IDs from the book tree.
fn collect_pages(node: &TreeNode, _parent_title: &str, pages: &mut Vec<(String, String)>) {
    if let Some(ref contents) = node.contents {
        for child in contents {
            let child_title = child.title.as_deref().unwrap_or("Untitled");

            if let Some(ref child_contents) = child.contents {
                // This is a unit/chapter — recurse into its sections
                if !child_contents.is_empty() {
                    collect_pages(child, child_title, pages);
                }
            } else if let Some(ref id) = child.id {
                // Leaf page — this is a section
                // page IDs in the tree may include @version, strip it
                let clean_id = id.split('@').next().unwrap_or(id);
                pages.push((clean_id.to_string(), child_title.to_string()));
            }
        }
    }
}

/// Strip HTML tags to produce plain text.
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_script = false;

    let mut chars = html.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            // Check for script/style tags
            let mut tag_name = String::new();
            while let Some(&c) = chars.peek() {
                if c == '>' || c == ' ' {
                    break;
                }
                tag_name.push(c);
                chars.next();
            }
            let tag_lower = tag_name.to_lowercase();
            if tag_lower == "script" || tag_lower == "style" {
                in_script = true;
            } else if tag_lower == "/script" || tag_lower == "/style" {
                in_script = false;
            }
            // Consume rest of tag
            if !tag_name.ends_with('>') {
                for c in chars.by_ref() {
                    if c == '>' {
                        break;
                    }
                }
            }

            // Add whitespace for block-level elements
            if matches!(
                tag_lower.as_str(),
                "p" | "/p" | "br" | "br/" | "div" | "/div" | "h1" | "h2" | "h3"
                    | "h4" | "h5" | "h6" | "li" | "tr"
            ) {
                out.push('\n');
            }
        } else if !in_script {
            // Decode common HTML entities
            if ch == '&' {
                let mut entity = String::new();
                for c in chars.by_ref() {
                    if c == ';' {
                        break;
                    }
                    entity.push(c);
                    if entity.len() > 8 {
                        break;
                    }
                }
                match entity.as_str() {
                    "amp" => out.push('&'),
                    "lt" => out.push('<'),
                    "gt" => out.push('>'),
                    "quot" => out.push('"'),
                    "apos" => out.push('\''),
                    "nbsp" => out.push(' '),
                    _ => {
                        out.push('&');
                        out.push_str(&entity);
                        out.push(';');
                    }
                }
            } else {
                out.push(ch);
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_basic() {
        assert_eq!(strip_html("<p>Hello <b>world</b></p>").trim(), "Hello world");
    }

    #[test]
    fn strip_html_entities() {
        assert_eq!(strip_html("a &amp; b &lt; c"), "a & b < c");
    }

    #[test]
    fn textbook_list_not_empty() {
        assert!(TEXTBOOKS.len() >= 10);
    }
}
