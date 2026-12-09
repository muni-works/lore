//! Wikipedia dump collector.
//!
//! Parses a MediaWiki XML dump (e.g. enwiki-latest-pages-articles.xml),
//! extracts STEM articles, strips wikitext markup, and inserts them.

use std::io::BufRead;
use std::path::PathBuf;

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use tracing::{info, instrument};

use crate::clean;
use crate::{CollectStats, Collector};

/// Collects articles from a Wikipedia XML dump file.
pub struct WikipediaCollector {
    pub dump_path: PathBuf,
}

impl Default for WikipediaCollector {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        Self {
            dump_path: PathBuf::from(home)
                .join(".gaia/corpus/enwiki-latest-pages-articles.xml"),
        }
    }
}

impl WikipediaCollector {
    pub fn new(path: PathBuf) -> Self {
        Self { dump_path: path }
    }
}

impl Collector for WikipediaCollector {
    fn name(&self) -> &str {
        "wikipedia"
    }

    #[instrument(skip(self, db), fields(collector = "wikipedia", path = %self.dump_path.display(), limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        info!("opening Wikipedia dump at {}", self.dump_path.display());

        let file = std::fs::File::open(&self.dump_path)?;
        let reader = std::io::BufReader::with_capacity(8 * 1024 * 1024, file);

        parse_and_insert(reader, db, limit)
    }
}

/// STEM category keywords — articles must match at least one to be included.
const STEM_INDICATORS: &[&str] = &[
    // Sciences
    "physics", "chemistry", "biology", "mathematics", "astronomy",
    "geology", "ecology", "biochem", "neuroscience", "genetics",
    // Engineering
    "engineering", "mechanical", "electrical", "civil", "chemical",
    "aerospace", "nuclear", "biomedical",
    // CS / Math
    "algorithm", "computation", "theorem", "equation",
    "topology", "algebra", "calculus", "statistics",
    // Technology
    "semiconductor", "transistor", "laser", "quantum",
    "thermodynamic", "electromagnetic", "relativity",
    // Applied
    "material science", "metallurg", "polymer", "catalyst",
    "spectroscop", "crystallograph", "nanotechnol",
];

/// Categories that indicate NON-STEM articles (for filtering).
const NON_STEM_CATEGORIES: &[&str] = &[
    "living people", "births", "deaths", "albums", "songs",
    "films", "television", "sports", "football", "soccer",
    "basketball", "baseball", "fictional", "novels", "video game",
    "political", "military history", "religious",
];

pub(crate) fn is_stem_article(title: &str, text: &str) -> bool {
    let lower_title = title.to_lowercase();
    // Take first ~2000 bytes but on a char boundary
    let end = text.len().min(2000);
    let end = text.floor_char_boundary(end);
    let sample = &text[..end];
    let lower_sample = sample.to_lowercase();

    // Check title and body for STEM indicators
    let has_stem = STEM_INDICATORS.iter().any(|kw| {
        lower_title.contains(kw) || lower_sample.contains(kw)
    });

    if !has_stem {
        // Also check for category tags in the wikitext
        let has_stem_category = lower_sample.contains("[[category:") && STEM_INDICATORS.iter().any(|kw| {
            lower_sample.contains(&format!("[[category:{}", kw))
        });
        if !has_stem_category {
            return false;
        }
    }

    // Exclude non-STEM
    let is_non_stem = NON_STEM_CATEGORIES.iter().any(|kw| {
        lower_title.contains(kw) || lower_sample.contains(kw)
    });

    !is_non_stem
}

/// Strip common wikitext markup to produce clean plaintext.
pub(crate) fn strip_wikitext(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            // Skip ref tags
            '<' => {
                // Consume until '>'
                let mut tag = String::new();
                for c in chars.by_ref() {
                    if c == '>' {
                        break;
                    }
                    tag.push(c);
                }
                // Skip ref, nowiki, etc
                let tag_lower = tag.to_lowercase();
                if tag_lower.starts_with("ref") || tag_lower.starts_with("/ref")
                    || tag_lower.starts_with("nowiki") || tag_lower.starts_with("/nowiki")
                    || tag_lower.starts_with("!--")
                    || tag_lower.starts_with("gallery") || tag_lower.starts_with("/gallery")
                {
                    // If it's a comment, consume until -->
                    if tag_lower.starts_with("!--") {
                        let rest: String = chars.by_ref().take_while(|&c| c != '-').collect();
                        let _ = rest;
                        // Skip past -->
                        while let Some(&c) = chars.peek() {
                            chars.next();
                            if c == '>' { break; }
                        }
                    }
                    continue;
                }
            }
            // Links: [[target|display]] → display (or target if no pipe)
            '[' if chars.peek() == Some(&'[') => {
                chars.next(); // consume second [
                let mut link = String::new();
                let mut depth = 2;
                while depth > 0 {
                    match chars.next() {
                        Some('[') => depth += 1,
                        Some(']') => depth -= 1,
                        Some(c) => {
                            if depth == 2 {
                                link.push(c);
                            }
                        }
                        None => break,
                    }
                }
                // Use text after last pipe, or whole link
                if let Some((_prefix, display)) = link.rsplit_once('|') {
                    // Skip category/file links
                    if !link.starts_with("Category:") && !link.starts_with("File:")
                        && !link.starts_with("Image:")
                    {
                        out.push_str(display);
                    }
                } else if !link.starts_with("Category:") && !link.starts_with("File:")
                    && !link.starts_with("Image:")
                {
                    out.push_str(&link);
                }
            }
            // External links: [url text] → text
            '[' => {
                let mut content = String::new();
                for c in chars.by_ref() {
                    if c == ']' { break; }
                    content.push(c);
                }
                if let Some((_url, text)) = content.split_once(' ') {
                    out.push_str(text);
                }
            }
            // Templates: {{...}} → skip
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                let mut depth = 2;
                while depth > 0 {
                    match chars.next() {
                        Some('{') => depth += 1,
                        Some('}') => depth -= 1,
                        None => break,
                        _ => {}
                    }
                }
            }
            // Bold/italic markers
            '\'' => {
                while chars.peek() == Some(&'\'') {
                    chars.next();
                }
            }
            // Section headers: == Title == → Title\n
            '=' if out.ends_with('\n') || out.is_empty() => {
                let mut level = 1;
                while chars.peek() == Some(&'=') {
                    chars.next();
                    level += 1;
                }
                let mut header = String::new();
                for c in chars.by_ref() {
                    if c == '=' { break; }
                    header.push(c);
                }
                // Consume trailing ='s and newline
                while chars.peek() == Some(&'=') { chars.next(); }
                let _ = level;
                let header = header.trim();
                if !header.is_empty() {
                    out.push_str(header);
                    out.push('\n');
                }
            }
            _ => out.push(ch),
        }
    }

    out
}

/// Parse Wikipedia XML dump and insert STEM articles.
fn parse_and_insert(
    reader: impl BufRead,
    db: &lore_db::LoreDb,
    limit: Option<usize>,
) -> Result<CollectStats> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut xml = Reader::from_reader(reader);
    let mut buf = Vec::with_capacity(64 * 1024);

    let mut stats = CollectStats::default();
    let mut in_page = false;
    let mut in_title = false;
    let mut in_text = false;
    let mut in_ns = false;
    let mut title = String::new();
    let mut text = String::new();
    let mut ns = String::new();
    let conn = db.conn();
    conn.execute_batch("BEGIN")?;

    let t0 = std::time::Instant::now();
    let mut pages_seen = 0u64;

    loop {
        match xml.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                match e.name().as_ref() {
                    b"page" => {
                        in_page = true;
                        title.clear();
                        text.clear();
                        ns.clear();
                    }
                    b"title" if in_page => in_title = true,
                    b"text" if in_page => in_text = true,
                    b"ns" if in_page => in_ns = true,
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => {
                match e.name().as_ref() {
                    b"title" => in_title = false,
                    b"text" => in_text = false,
                    b"ns" => in_ns = false,
                    b"page" if in_page => {
                        in_page = false;
                        pages_seen += 1;

                        if pages_seen % 100_000 == 0 {
                            let elapsed = t0.elapsed().as_secs_f64();
                            let rate = pages_seen as f64 / elapsed;
                            eprintln!(
                                "  {} pages | {} STEM inserted | {} skipped | {:.0}/s",
                                pages_seen, stats.inserted, stats.skipped, rate,
                            );
                        }

                        // Only namespace 0 (main articles)
                        if ns != "0" {
                            continue;
                        }

                        // Skip redirects
                        if text.starts_with("#REDIRECT") || text.starts_with("#redirect") {
                            stats.skipped += 1;
                            continue;
                        }

                        // STEM filter
                        if !is_stem_article(&title, &text) {
                            stats.skipped += 1;
                            continue;
                        }

                        // Strip wikitext markup
                        let body = strip_wikitext(&text);
                        let body = clean::clean_text(&body);

                        if body.len() < 200 {
                            stats.skipped += 1;
                            continue;
                        }

                        let slug = clean::make_slug(&title, 80);
                        if slug.is_empty() {
                            stats.skipped += 1;
                            continue;
                        }

                        // Skip if already exists
                        if db.article_exists(&slug).unwrap_or(true) {
                            stats.skipped += 1;
                            continue;
                        }

                        let tokens = (body.len() / 4) as u32;
                        let article = Article {
                            slug,
                            title: title.clone(),
                            body,
                            stage: Stage::Raw,
                            source: Source::Wikipedia,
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
                                }
                            }
                            Err(e) => {
                                tracing::debug!("insert error for {}: {e}", article.slug);
                                stats.errors += 1;
                            }
                        }

                        if let Some(max) = limit {
                            if stats.inserted >= max {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) => {
                if in_title {
                    if let Ok(t) = e.unescape() {
                        title.push_str(&t);
                    }
                } else if in_text {
                    if let Ok(t) = e.unescape() {
                        text.push_str(&t);
                    }
                } else if in_ns {
                    if let Ok(t) = e.unescape() {
                        ns.push_str(&t);
                    }
                }
            }
            Ok(Event::CData(ref e)) => {
                if in_text {
                    if let Ok(t) = std::str::from_utf8(e.as_ref()) {
                        text.push_str(t);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                tracing::warn!("XML parse error at position {}: {e}", xml.error_position());
                stats.errors += 1;
            }
            _ => {}
        }
        buf.clear();
    }

    conn.execute_batch("COMMIT")?;

    info!(
        "wikipedia collect done: {} inserted, {} skipped, {} errors ({} pages scanned)",
        stats.inserted, stats.skipped, stats.errors, pages_seen,
    );

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stem_filter_works() {
        assert!(is_stem_article("Quantum mechanics", "Physics article about quantum mechanics"));
        assert!(is_stem_article("Euler's theorem", "A theorem in mathematics"));
        assert!(!is_stem_article("John Smith", "John Smith was born in 1950. Living people."));
        assert!(!is_stem_article("Some Movie", "This films was released in 2020"));
    }

    #[test]
    fn strip_wikitext_links() {
        assert_eq!(strip_wikitext("[[Hydrogen|hydrogen]]"), "hydrogen");
        assert_eq!(strip_wikitext("[[Physics]]"), "Physics");
    }

    #[test]
    fn strip_wikitext_templates() {
        assert_eq!(strip_wikitext("hello {{cite web|url=x}} world").trim(), "hello  world");
    }

    #[test]
    fn strip_wikitext_bold_italic() {
        assert_eq!(strip_wikitext("'''bold''' and ''italic''"), "bold and italic");
    }

    #[test]
    fn strip_wikitext_categories_skipped() {
        assert_eq!(strip_wikitext("text [[Category:Physics]]"), "text ");
    }
}
