//! Collector for MIT OpenCourseWare.
//!
//! Discovers courses via the sitemap index, then fetches the course
//! description and sub-pages (syllabus, lecture notes, assignments)
//! for selected STEM departments.

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use tracing::{debug, info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const SITEMAP_INDEX: &str = "https://ocw.mit.edu/sitemap.xml";
const RATE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Department prefixes to collect (course number prefix in the URL slug).
/// These correspond to engineering, science, and math departments.
const DEPT_PREFIXES: &[&str] = &[
    "1-",  // Civil and Environmental Engineering
    "2-",  // Mechanical Engineering
    "3-",  // Materials Science and Engineering
    "6-",  // Electrical Engineering and Computer Science
    "8-",  // Physics
    "16-", // Aeronautics and Astronautics
    "18-", // Mathematics
    "22-", // Nuclear Science and Engineering
];

/// Sub-pages to try fetching for each course (relative to course URL).
const SUB_PAGES: &[&str] = &[
    "",                  // course home (description)
    "pages/syllabus/",
    "pages/lecture-notes/",
    "pages/assignments/",
];

/// Collects MIT OpenCourseWare course content from selected STEM departments.
pub struct OcwCollector {
    client: reqwest::blocking::Client,
}

impl Default for OcwCollector {
    fn default() -> Self {
        Self {
            client: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .user_agent("lore-collect/0.1 (educational corpus builder)")
                .build()
                .expect("failed to build HTTP client"),
        }
    }
}

impl Collector for OcwCollector {
    fn name(&self) -> &str {
        "ocw"
    }

    #[instrument(skip(self, db), fields(collector = "ocw", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let max_articles = limit.unwrap_or(usize::MAX);
        let mut stats = CollectStats::default();

        // Step 1: discover course URLs from the sitemap index
        info!("fetching MIT OCW sitemap index");
        let course_urls = self.discover_courses()?;
        info!("discovered {} STEM courses from sitemap", course_urls.len());

        // Step 2: for each course, fetch sub-pages and create articles
        let conn = db.conn();
        conn.execute_batch("BEGIN")?;

        for (i, course_url) in course_urls.iter().enumerate() {
            if stats.inserted >= max_articles {
                break;
            }

            match self.collect_course(db, course_url, &mut stats, max_articles) {
                Ok(()) => {}
                Err(e) => {
                    debug!("error collecting {course_url}: {e}");
                    stats.errors += 1;
                }
            }

            // Commit every 50 courses
            if (i + 1) % 50 == 0 {
                conn.execute_batch("COMMIT")?;
                conn.execute_batch("BEGIN")?;
                info!(
                    "ocw progress: {}/{} courses, {} inserted, {} skipped, {} errors",
                    i + 1,
                    course_urls.len(),
                    stats.inserted,
                    stats.skipped,
                    stats.errors,
                );
            }
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "ocw collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

impl OcwCollector {
    /// Parse the sitemap index to find course URLs in our target departments.
    fn discover_courses(&self) -> Result<Vec<String>> {
        let resp = self
            .client
            .get(SITEMAP_INDEX)
            .send()
            .context("failed to fetch sitemap index")?;

        let text = resp.text()?;
        let mut course_urls = Vec::new();

        // Each <sitemap><loc>https://ocw.mit.edu/courses/{slug}/sitemap.xml</loc></sitemap>
        // Extract course URLs from sitemap entries
        for line in text.lines() {
            let line = line.trim();
            if !line.starts_with("<loc>") {
                continue;
            }
            let url = match extract_between(line, "<loc>", "</loc>") {
                Some(u) => u,
                None => continue,
            };

            // We want: https://ocw.mit.edu/courses/{slug}/sitemap.xml
            if !url.contains("/courses/") {
                continue;
            }

            // Extract the course slug from the sitemap URL
            let slug = match url
                .strip_prefix("https://ocw.mit.edu/courses/")
                .and_then(|rest| rest.strip_suffix("/sitemap.xml"))
            {
                Some(s) => s,
                None => continue,
            };

            // Filter to our target departments
            if DEPT_PREFIXES.iter().any(|prefix| slug.starts_with(prefix)) {
                let course_url = format!("https://ocw.mit.edu/courses/{slug}/");
                course_urls.push(course_url);
            }
        }

        Ok(course_urls)
    }

    /// Fetch sub-pages for a single course and insert articles.
    fn collect_course(
        &self,
        db: &lore_db::LoreDb,
        course_url: &str,
        stats: &mut CollectStats,
        max: usize,
    ) -> Result<()> {
        // Extract course slug from URL: https://ocw.mit.edu/courses/{slug}/
        let course_slug = course_url
            .strip_prefix("https://ocw.mit.edu/courses/")
            .and_then(|s| s.strip_suffix('/'))
            .unwrap_or("unknown");

        // Extract course number prefix (e.g. "6-006" from "6-006-introduction-to-algorithms-spring-2020")
        let course_number = extract_course_number(course_slug);

        for sub_page in SUB_PAGES {
            if stats.inserted >= max {
                break;
            }

            let page_url = format!("{course_url}{sub_page}");
            let page_kind = if sub_page.is_empty() {
                "home"
            } else {
                sub_page
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("page")
            };

            // Build article slug: ocw-{course-number}-{page-kind}
            let article_slug = format!("ocw-{course_number}-{page_kind}");
            let article_slug = clean::make_slug(&article_slug, 80);
            if article_slug.is_empty() {
                stats.skipped += 1;
                continue;
            }

            // Skip if already collected
            if db.article_exists(&article_slug).unwrap_or(true) {
                stats.skipped += 1;
                continue;
            }

            // Fetch page
            std::thread::sleep(RATE_LIMIT);

            let resp = match self.client.get(&page_url).send() {
                Ok(r) => r,
                Err(e) => {
                    debug!("failed to fetch {page_url}: {e}");
                    stats.errors += 1;
                    continue;
                }
            };

            if !resp.status().is_success() {
                // Many courses don't have all sub-pages; that's fine
                debug!("{page_url} returned {}", resp.status());
                stats.skipped += 1;
                continue;
            }

            let html = resp.text()?;
            let body = extract_main_content(&html);
            let body = clean::clean_text(&body);

            if body.len() < 200 {
                stats.skipped += 1;
                continue;
            }

            // Build title from course slug
            let course_title = title_from_slug(course_slug);
            let title = if page_kind == "home" {
                course_title.clone()
            } else {
                format!("{course_title}: {}", title_case(page_kind))
            };

            let tokens = (body.len() / 4) as u32;

            let article = Article {
                slug: article_slug,
                title,
                body,
                stage: Stage::Raw,
                source: Source::Ocw,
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
                    debug!("insert error for {}: {e}", article.title);
                    stats.errors += 1;
                }
            }
        }

        Ok(())
    }
}

/// Extract the course number from a slug like "6-006-introduction-to-algorithms-spring-2020".
/// Returns e.g. "6-006".
fn extract_course_number(slug: &str) -> &str {
    // Course slugs start with "{dept}-{number}-..." where dept and number are digits.
    // Find the end of the numeric prefix: scan past first group of digits, hyphen,
    // then second group of digits.
    let bytes = slug.as_bytes();
    let mut i = 0;

    // First group: digits (department number)
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    // Hyphen
    if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
    }
    // Second group: digits (course number) — may include letters like "sc"
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric()) {
        i += 1;
    }

    if i > 0 && i <= slug.len() {
        &slug[..i]
    } else {
        slug
    }
}

/// Convert a course slug to a human-readable title.
/// "6-006-introduction-to-algorithms-spring-2020" -> "6.006 Introduction To Algorithms Spring 2020"
fn title_from_slug(slug: &str) -> String {
    let course_num = extract_course_number(slug);
    let rest = slug[course_num.len()..].trim_start_matches('-');

    // Convert course number format: "6-006" -> "6.006"
    let dotted = course_num.replacen('-', ".", 1);

    if rest.is_empty() {
        return dotted;
    }

    let words: Vec<&str> = rest.split('-').collect();
    let title_words: String = words
        .iter()
        .map(|w| title_case(w))
        .collect::<Vec<_>>()
        .join(" ");

    format!("{dotted} {title_words}")
}

/// Title-case a single word.
fn title_case(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out = String::with_capacity(word.len());
            for c in first.to_uppercase() {
                out.push(c);
            }
            for c in chars {
                out.push(c);
            }
            out
        }
    }
}

/// Extract text between two markers in a string.
fn extract_between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let s = text.find(start)? + start.len();
    let e = text[s..].find(end)?;
    Some(&text[s..s + e])
}

/// Extract main content from an OCW HTML page, stripping navigation/chrome.
/// Looks for the main content area and strips HTML tags.
fn extract_main_content(html: &str) -> String {
    // OCW pages have content inside <main> or <article> tags, or a div with id="course-content"
    // Try to find the most relevant content area
    let content = find_content_region(html);
    strip_html(&content)
}

/// Find the main content region in the HTML.
fn find_content_region(html: &str) -> String {
    // Try <main>...</main> first
    if let Some(content) = extract_tag_content(html, "main") {
        return content;
    }
    // Try <article>...</article>
    if let Some(content) = extract_tag_content(html, "article") {
        return content;
    }
    // Fall back to full body
    if let Some(content) = extract_tag_content(html, "body") {
        return content;
    }
    html.to_string()
}

/// Extract content between <tag...> and </tag> (first occurrence).
fn extract_tag_content(html: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");

    let start_pos = html.find(&open)?;
    let after_open = &html[start_pos + open.len()..];
    // Skip past the closing > of the opening tag
    let content_start = after_open.find('>')? + 1;
    let content = &after_open[content_start..];
    let end_pos = content.find(&close)?;

    Some(content[..end_pos].to_string())
}

/// Strip HTML tags to produce plain text.
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_script = false;

    let mut chars = html.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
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
            if !tag_name.ends_with('>') {
                for c in chars.by_ref() {
                    if c == '>' {
                        break;
                    }
                }
            }

            if matches!(
                tag_lower.as_str(),
                "p" | "/p" | "br" | "br/" | "div" | "/div" | "h1" | "h2" | "h3"
                    | "h4" | "h5" | "h6" | "li" | "tr" | "/tr"
            ) {
                out.push('\n');
            }
        } else if !in_script {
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
    fn extract_course_number_basic() {
        assert_eq!(
            extract_course_number("6-006-introduction-to-algorithms-spring-2020"),
            "6-006"
        );
        assert_eq!(
            extract_course_number("18-01sc-single-variable-calculus-fall-2010"),
            "18-01sc"
        );
        assert_eq!(
            extract_course_number("16-001-unified-engineering"),
            "16-001"
        );
    }

    #[test]
    fn title_from_slug_basic() {
        assert_eq!(
            title_from_slug("6-006-introduction-to-algorithms-spring-2020"),
            "6.006 Introduction To Algorithms Spring 2020"
        );
        assert_eq!(
            title_from_slug("18-01sc-single-variable-calculus-fall-2010"),
            "18.01sc Single Variable Calculus Fall 2010"
        );
    }

    #[test]
    fn extract_between_basic() {
        assert_eq!(
            extract_between("<loc>https://example.com</loc>", "<loc>", "</loc>"),
            Some("https://example.com")
        );
        assert_eq!(extract_between("no markers here", "<a>", "</a>"), None);
    }

    #[test]
    fn strip_html_basic() {
        assert_eq!(strip_html("<p>Hello <b>world</b></p>").trim(), "Hello world");
    }

    #[test]
    fn strip_html_entities() {
        assert_eq!(strip_html("a &amp; b &lt; c"), "a & b < c");
    }

    #[test]
    fn extract_tag_content_basic() {
        let html = r#"<html><main class="foo">Hello World</main></html>"#;
        assert_eq!(
            extract_tag_content(html, "main"),
            Some("Hello World".into())
        );
    }

    #[test]
    fn dept_prefix_filter() {
        let slug = "6-006-introduction-to-algorithms-spring-2020";
        assert!(DEPT_PREFIXES.iter().any(|p| slug.starts_with(p)));

        let slug = "21l-001-foundations-of-western-culture";
        assert!(!DEPT_PREFIXES.iter().any(|p| slug.starts_with(p)));
    }
}
