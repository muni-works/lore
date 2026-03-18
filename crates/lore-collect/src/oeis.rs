//! Collector for the Online Encyclopedia of Integer Sequences (OEIS).
//!
//! Downloads `stripped.gz` (sequence values) and `names.gz` (sequence names)
//! from oeis.org, then inserts each sequence as a raw-stage article.

use anyhow::{Context, Result};
use chrono::Utc;
use flate2::read::GzDecoder;
use lore_core::{Article, Source, Stage};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use tracing::{debug, info, instrument, warn};

use crate::{CollectStats, Collector};

const STRIPPED_URL: &str = "https://oeis.org/stripped.gz";
const NAMES_URL: &str = "https://oeis.org/names.gz";

/// Collects integer sequences from the OEIS.
pub struct OeisCollector {
    client: reqwest::blocking::Client,
}

impl Default for OeisCollector {
    fn default() -> Self {
        Self {
            client: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .expect("failed to build HTTP client"),
        }
    }
}

impl OeisCollector {
    /// Download and decompress a .gz URL, returning lines.
    fn fetch_gz(&self, url: &str) -> Result<Vec<String>> {
        info!("downloading {url}");
        let resp = self
            .client
            .get(url)
            .send()
            .with_context(|| format!("failed to fetch {url}"))?;

        let bytes = resp.bytes().context("failed to read response body")?;
        let decoder = GzDecoder::new(&bytes[..]);
        let reader = BufReader::new(decoder);

        let mut lines = Vec::new();
        for line in reader.lines() {
            let line = line.context("failed to read gz line")?;
            lines.push(line);
        }
        Ok(lines)
    }

    /// Parse names.gz: each non-comment line is "Annnnnn name".
    fn parse_names(lines: &[String]) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for line in lines {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // Format: "A000001 Number of groups of order n."
            if let Some((id, name)) = line.split_once(' ') {
                let id = id.trim().to_string();
                let name = name.trim().to_string();
                if id.starts_with('A') && !name.is_empty() {
                    map.insert(id, name);
                }
            }
        }
        map
    }

    /// Parse stripped.gz: each non-comment line is "Annnnnn ,v1,v2,v3,...,".
    fn parse_stripped(lines: &[String]) -> HashMap<String, Vec<String>> {
        let mut map = HashMap::new();
        for line in lines {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // Format: "A000001 ,1,1,1,2,1,2,1,5,2,2,..."
            if let Some((id, values_str)) = line.split_once(' ') {
                let id = id.trim().to_string();
                if !id.starts_with('A') {
                    continue;
                }
                let values: Vec<String> = values_str
                    .trim()
                    .trim_matches(',')
                    .split(',')
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .take(20)
                    .collect();
                if !values.is_empty() {
                    map.insert(id, values);
                }
            }
        }
        map
    }
}

impl Collector for OeisCollector {
    fn name(&self) -> &str {
        "oeis"
    }

    #[instrument(skip(self, db), fields(collector = "oeis", limit))]
    fn collect(&self, db: &lore_db::LoreDb, limit: Option<usize>) -> Result<CollectStats> {
        let mut stats = CollectStats::default();

        let names_lines = self.fetch_gz(NAMES_URL)?;
        let stripped_lines = self.fetch_gz(STRIPPED_URL)?;

        let names = Self::parse_names(&names_lines);
        let sequences = Self::parse_stripped(&stripped_lines);

        info!(
            "parsed {} names and {} sequences",
            names.len(),
            sequences.len()
        );

        let conn = db.conn();
        conn.execute_batch("BEGIN")?;

        for (id, values) in &sequences {
            if let Some(max) = limit {
                if stats.inserted >= max {
                    break;
                }
            }

            let slug = id.to_lowercase();

            // Skip if already exists
            if db.article_exists(&slug).unwrap_or(false) {
                stats.skipped += 1;
                continue;
            }

            let name = names.get(id).cloned().unwrap_or_else(|| format!("OEIS {id}"));
            let values_str = values.join(", ");

            let body = format!(
                "# {name}\n\n{values_str}\n\nOEIS: {id}",
            );

            let tokens = (body.len() / 4) as u32;

            let article = Article {
                slug,
                title: name,
                body,
                stage: Stage::Raw,
                source: Source::Oeis,
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec!["mathematics".into()],
                quality: None,
                tokens: Some(tokens),
                created_at: Utc::now(),
            };

            match db.upsert_article(&article) {
                Ok(()) => stats.inserted += 1,
                Err(e) => {
                    debug!("error inserting {id}: {e}");
                    stats.errors += 1;
                }
            }

            if stats.inserted % 10_000 == 0 && stats.inserted > 0 {
                info!(
                    "oeis progress: {} inserted, {} skipped",
                    stats.inserted, stats.skipped
                );
            }
        }

        conn.execute_batch("COMMIT")?;

        info!(
            "oeis collect done: {} inserted, {} skipped, {} errors",
            stats.inserted, stats.skipped, stats.errors
        );

        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_names_basic() {
        let lines = vec![
            "# comment line".to_string(),
            "A000001 Number of groups of order n.".to_string(),
            "A000002 Number of graded posets.".to_string(),
        ];
        let names = OeisCollector::parse_names(&lines);
        assert_eq!(names.len(), 2);
        assert_eq!(names["A000001"], "Number of groups of order n.");
        assert_eq!(names["A000002"], "Number of graded posets.");
    }

    #[test]
    fn parse_stripped_basic() {
        let lines = vec![
            "# comment".to_string(),
            "A000001 ,1,1,1,2,1,2,1,5,2,2,".to_string(),
            "A000002 ,1,1,2,1,1,1,1,1,1,1,".to_string(),
        ];
        let seqs = OeisCollector::parse_stripped(&lines);
        assert_eq!(seqs.len(), 2);
        assert_eq!(seqs["A000001"], vec!["1", "1", "1", "2", "1", "2", "1", "5", "2", "2"]);
        assert_eq!(seqs["A000002"], vec!["1", "1", "2", "1", "1", "1", "1", "1", "1", "1"]);
    }

    #[test]
    fn parse_stripped_limits_to_20() {
        let values = (0..50).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let lines = vec![format!("A999999 ,{values},")];
        let seqs = OeisCollector::parse_stripped(&lines);
        assert_eq!(seqs["A999999"].len(), 20);
    }

    #[test]
    fn parse_names_skips_comments_and_empty() {
        let lines = vec![
            "".to_string(),
            "# OEIS names file".to_string(),
            "  ".to_string(),
        ];
        let names = OeisCollector::parse_names(&lines);
        assert_eq!(names.len(), 0);
    }
}
