//! Collector for arXiv metadata via the OAI-PMH API.
//!
//! Fetches title + abstract for papers in configurable subject sets
//! (cs, physics, math, eess). Full paper text is not downloaded here.

use anyhow::{Context, Result};
use chrono::Utc;
use lore_core::{Article, Source, Stage};
use tracing::{debug, info, instrument, warn};

use crate::clean;
use crate::{CollectStats, Collector};

const OAI_BASE: &str = "http://export.arxiv.org/oai2";
const RATE_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Collects arXiv paper metadata (title + abstract) via the OAI-PMH API.
pub struct ArxivCollector {
    /// Subject sets to fetch (e.g. "cs", "physics", "math", "eess").
    pub sets: Vec<String>,
    /// HTTP client.
    client: reqwest::blocking::Client,
}

impl Default for ArxivCollector {
    fn default() -> Self {
        Self {
            sets: vec![
                "cs".into(),
                "physics".into(),
                "math".into(),
                "eess".into(),
            ],
            client: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("failed to build HTTP client"),
        }
    }
}

impl ArxivCollector {
    pub fn new(sets: Vec<String>) -> Self {
        Self {
            sets,
            client: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("failed to build HTTP client"),
        }
    }

    /// Fetch one page of OAI-PMH records, returning parsed records and an
    /// optional resumption token for the next page.
    #[instrument(skip(self), fields(set, has_token = token.is_some()))]
    fn fetch_page(&self, set: &str, token: Option<&str>) -> Result<(Vec<ArxivRecord>, Option<String>)> {
        let url = match token {
            Some(tok) => format!(
                "{OAI_BASE}?verb=ListRecords&resumptionToken={tok}"
            ),
            None => format!(
                "{OAI_BASE}?verb=ListRecords&metadataPrefix=arXiv&set={set}"
            ),
        };

        debug!("fetching {url}");
        let resp = self
            .client
            .get(&url)
            .send()
            .context("OAI-PMH request failed")?;

        let status = resp.status();
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        {
            // arXiv rate limit hit — back off and retry once
            warn!("arXiv returned {status}, backing off 30s");
            std::thread::sleep(std::time::Duration::from_secs(30));
            let resp = self.client.get(&url).send()?;
            let text = resp.text()?;
            return Self::parse_response(&text);
        }

        let text = resp.text()?;
        Self::parse_response(&text)
    }

    /// Minimal XML parsing of OAI-PMH response.
    /// We avoid pulling in a full XML crate by doing simple string extraction.
    fn parse_response(xml: &str) -> Result<(Vec<ArxivRecord>, Option<String>)> {
        let mut records = Vec::new();

        // Check for error
        if xml.contains("<error") {
            let msg = extract_tag(xml, "error").unwrap_or("unknown OAI-PMH error".into());
            anyhow::bail!("OAI-PMH error: {msg}");
        }

        // Extract records
        let mut rest = xml;
        while let Some(start) = rest.find("<record>") {
            let end = match rest[start..].find("</record>") {
                Some(e) => start + e + "</record>".len(),
                None => break,
            };
            let record_xml = &rest[start..end];
            rest = &rest[end..];

            if record_xml.contains("<header status=\"deleted\"") {
                continue;
            }

            let id = extract_tag(record_xml, "id").unwrap_or_default();
            let title = extract_tag(record_xml, "title").unwrap_or_default();
            let abstract_text = extract_tag(record_xml, "abstract").unwrap_or_default();
            let categories = extract_tag(record_xml, "categories").unwrap_or_default();
            let license = extract_tag(record_xml, "license").filter(|l| !l.trim().is_empty());

            if title.is_empty() || abstract_text.is_empty() {
                continue;
            }

            records.push(ArxivRecord {
                id: clean::clean_text(&id),
                title: clean::clean_text(&title),
                abstract_text: clean::clean_text(&abstract_text),
                categories: categories
                    .split_whitespace()
                    .map(String::from)
                    .collect(),
                license,
            });
        }

        // Extract resumption token
        let token = extract_tag(xml, "resumptionToken")
            .filter(|t| !t.is_empty());

        Ok((records, token))
    }
}

struct ArxivRecord {
    id: String,
    title: String,
    abstract_text: String,
    categories: Vec<String>,
    /// License URL from the OAI `arXiv` metadata, when the submitter chose one.
    license: Option<String>,
}

impl Collector for ArxivCollector {
    fn name(&self) -> &str {
        "arxiv"
    }

    #[instrument(skip(self, db), fields(collector = "arxiv", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let mut stats = CollectStats::default();

        for set in &self.sets {
            info!("fetching arXiv set: {set}");
            let mut token: Option<String> = None;
            let mut page = 0u32;

            loop {
                if let Some(max) = limit {
                    if stats.inserted >= max {
                        break;
                    }
                }

                let (records, next_token) =
                    match self.fetch_page(set, token.as_deref()) {
                        Ok(r) => r,
                        Err(e) => {
                            warn!("error fetching page {page} of set {set}: {e}");
                            stats.errors += 1;
                            break;
                        }
                    };

                page += 1;

                let conn = db.conn();
                conn.execute_batch("BEGIN")?;

                for record in &records {
                    if let Some(max) = limit {
                        if stats.inserted >= max {
                            break;
                        }
                    }

                    let base_slug = clean::make_slug(&record.title, 80);
                    if base_slug.is_empty() {
                        stats.skipped += 1;
                        continue;
                    }

                    let slug = clean::unique_slug(&base_slug, db);
                    if slug != base_slug {
                        // already exists — skip
                        stats.skipped += 1;
                        continue;
                    }

                    let body = format!(
                        "# {}\n\n{}\n\narXiv: {}\nCategories: {}",
                        record.title,
                        record.abstract_text,
                        record.id,
                        record.categories.join(", "),
                    );

                    let tokens = (body.len() / 4) as u32;

                    let article = Article {
                        slug,
                        title: record.title.clone(),
                        body,
                        stage: Stage::Raw,
                        source: Source::Arxiv,
                        parent_slug: None,
                        parent2_slug: None,
                        complexity: None,
                        domains: record.categories.clone(),
                        quality: None,
                        tokens: Some(tokens),
                        created_at: Utc::now(),
                    };

                    // Record the per-paper license when the metadata carries one;
                    // otherwise the row falls back to the arxiv default (unknown).
                    let license = record.license.as_deref().map(lore_core::arxiv_license_from_url);
                    let res = db.upsert_article(&article).and_then(|()| match license {
                        Some(l) => db.set_license(&article.slug, l),
                        None => Ok(()),
                    });
                    match res {
                        Ok(()) => stats.inserted += 1,
                        Err(e) => {
                            debug!("error inserting {}: {e}", record.id);
                            stats.errors += 1;
                        }
                    }
                }

                conn.execute_batch("COMMIT")?;

                if stats.inserted > 0 && page % 10 == 0 {
                    info!(
                        "arXiv {set} progress: page {page}, {} inserted, {} skipped",
                        stats.inserted, stats.skipped
                    );
                }

                match next_token {
                    Some(tok) if !tok.is_empty() => {
                        token = Some(tok);
                        // Rate limit: wait 3 seconds between requests (arXiv policy)
                        std::thread::sleep(RATE_LIMIT);
                    }
                    _ => break,
                }
            }

            if let Some(max) = limit {
                if stats.inserted >= max {
                    break;
                }
            }
        }

        info!(
            "arXiv collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

/// Extract text content between `<tag>...</tag>` (first occurrence).
fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    // Handle both <tag> and <tag attr="...">
    let open = format!("<{tag}");
    let close = format!("</{tag}>");

    let start_pos = xml.find(&open)?;
    let after_open = &xml[start_pos + open.len()..];
    let content_start = after_open.find('>')? + 1;
    let content = &after_open[content_start..];
    let end_pos = content.find(&close)?;

    Some(content[..end_pos].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_tag_basic() {
        let xml = r#"<title>Hello World</title>"#;
        assert_eq!(extract_tag(xml, "title"), Some("Hello World".into()));
    }

    #[test]
    fn extract_tag_with_attrs() {
        let xml = r#"<header status="ok"><id>1234</id></header>"#;
        assert_eq!(extract_tag(xml, "id"), Some("1234".into()));
    }

    #[test]
    fn parse_response_basic() {
        let xml = r#"<?xml version="1.0"?>
<OAI-PMH>
<ListRecords>
<record>
<header><identifier>oai:arXiv.org:2301.00001</identifier></header>
<metadata><arXiv>
<id>2301.00001</id>
<title>Test Paper Title</title>
<abstract>This is the abstract.</abstract>
<categories>cs.AI cs.LG</categories>
</arXiv></metadata>
</record>
<resumptionToken cursor="0" completeListSize="1000">token123</resumptionToken>
</ListRecords>
</OAI-PMH>"#;

        let (records, token) = ArxivCollector::parse_response(xml).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].title, "Test Paper Title");
        assert_eq!(records[0].abstract_text, "This is the abstract.");
        assert_eq!(records[0].categories, vec!["cs.AI", "cs.LG"]);
        assert_eq!(token, Some("token123".into()));
    }
}
