//! Re-strip Wikipedia article bodies in place, from the dump, with the current
//! [`crate::wikitext`] stripper.
//!
//! Meant to run against a *copy* of lore.db: it rewrites `body`, `tokens` and
//! resets `domains` to `[]` (for `lore filter classify` to redo) on rows with
//! `source = 'wikipedia'`. Slugs, titles, stages and every other source are
//! untouched, so side-db *keys* (slug, rowid) stay valid. links.db anchors and
//! images.db paragraph positions are derived from body text: rebuild those.
//!
//! Pages are matched to rows the way links-build matches them: by slug, first
//! dump page whose slug is free *and* whose text opens like the stored body wins.

use std::collections::HashSet;
use std::io::BufRead;
use std::io::Write as _;

use anyhow::Result;
use rusqlite::{params, Connection};

#[derive(Debug, Default)]
pub struct RebodyStats {
    pub pages_scanned: u64,
    pub wiki_rows: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub too_short: u64,
    pub panics: u64,
    /// Dump pages whose slug matched a row but whose text opens differently
    /// from the stored body (another page with the same slug; left alone).
    pub dissimilar: u64,
    /// Wikipedia rows no dump page claimed (body left as is).
    pub unmatched: u64,
    pub complete: bool,
}

/// Stream the dump and rewrite matching bodies in `conn` (an opened copy of lore.db).
/// The FTS update trigger is dropped for the pass; rebuild FTS afterwards
/// (`INSERT INTO articles_fts(articles_fts) VALUES('rebuild')`).
/// With `sample` set, nothing is written to `conn`: each new body is written to
/// `sample` as a JSON line `{slug, body}` instead (for before/after checks).
pub fn rebody(
    reader: impl BufRead,
    conn: &Connection,
    limit_pages: Option<u64>,
    mut sample: Option<&mut dyn std::io::Write>,
) -> Result<RebodyStats> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut st = RebodyStats::default();
    eprintln!("loading wikipedia slugs");
    let mut slugs: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT slug FROM articles INDEXED BY idx_articles_source WHERE source = 'wikipedia'")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            slugs.insert(r.get(0)?);
        }
    }
    st.wiki_rows = slugs.len() as u64;
    eprintln!("  {} slugs", slugs.len());

    if sample.is_none() {
        conn.execute_batch("DROP TRIGGER IF EXISTS articles_au; PRAGMA synchronous = OFF; PRAGMA cache_size = -262144")?;
    }
    conn.execute_batch("BEGIN")?;
    let mut get = conn.prepare("SELECT body FROM articles WHERE slug = ?1")?;
    let mut upd = conn.prepare(
        "UPDATE articles SET body = ?2, tokens = ?3, domains = '[]' WHERE slug = ?1 AND source = 'wikipedia'",
    )?;

    let mut claimed: HashSet<String> = HashSet::new();
    let mut xml = Reader::from_reader(reader);
    let mut buf = Vec::with_capacity(1 << 16);
    let (mut in_page, mut in_title, mut in_ns, mut in_text) = (false, false, false, false);
    let (mut title, mut ns, mut text) = (String::new(), String::new(), String::new());
    let mut redirect = false;
    let mut want = false;
    let mut slug = String::new();
    let t0 = std::time::Instant::now();
    let mut pending = 0u32;
    let mut commits = 0u64;

    loop {
        match xml.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"page" => {
                    in_page = true;
                    title.clear();
                    ns.clear();
                    text.clear();
                    redirect = false;
                    want = false;
                }
                b"title" if in_page => in_title = true,
                b"ns" if in_page => in_ns = true,
                b"text" if in_page => {
                    in_text = true;
                    if ns == "0" && !redirect {
                        slug = crate::clean::make_slug(&title, 80);
                        want = !slug.is_empty() && slugs.contains(&slug) && !claimed.contains(&slug);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) if in_page && e.name().as_ref() == b"redirect" => redirect = true,
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"title" => in_title = false,
                b"ns" => in_ns = false,
                b"text" => in_text = false,
                b"page" if in_page => {
                    in_page = false;
                    st.pages_scanned += 1;
                    if st.pages_scanned % 500_000 == 0 {
                        eprintln!(
                            "  {} pages | {} updated | {} unchanged | {:.0} pages/s",
                            st.pages_scanned, st.updated, st.unchanged,
                            st.pages_scanned as f64 / t0.elapsed().as_secs_f64()
                        );
                    }
                    if want && !text.starts_with("#REDIRECT") && !text.starts_with("#redirect") {
                        let stripped = std::panic::catch_unwind(|| crate::clean::clean_text(&crate::wikitext::strip(&text)));
                        let Ok(body) = stripped else {
                            st.panics += 1;
                            buf.clear();
                            continue;
                        };
                        if body.len() < 200 {
                            st.too_short += 1;
                        } else {
                            let old: Option<String> = get.query_row(params![slug], |r| r.get(0)).ok();
                            // Several dump pages can share a slug and stored titles were
                            // re-cased, so neither identifies the page a row came from.
                            // Its old body does: the new text must open like the old.
                            if !old.as_deref().is_some_and(|o| same_page(o, &body)) {
                                st.dissimilar += 1;
                                buf.clear();
                                continue;
                            }
                            claimed.insert(slug.clone());
                            if let Some(out) = sample.as_mut() {
                                writeln!(out, "{}", serde_json::json!({"slug": slug, "body": body}))?;
                                st.updated += 1;
                            } else if old.as_deref() == Some(body.as_str()) {
                                st.unchanged += 1;
                            } else {
                                let tokens = (body.len() / 4) as i64;
                                upd.execute(params![slug, body, tokens])?;
                                st.updated += 1;
                                pending += 1;
                                if pending >= 5000 {
                                    conn.execute_batch("COMMIT")?;
                                    commits += 1;
                                    if commits % 4 == 0 {
                                        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
                                    }
                                    conn.execute_batch("BEGIN")?;
                                    pending = 0;
                                }
                            }
                        }
                    }
                    if limit_pages.is_some_and(|l| st.pages_scanned >= l) {
                        break;
                    }
                }
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_title {
                    if let Ok(t) = e.unescape() {
                        title.push_str(&t);
                    }
                } else if in_ns {
                    if let Ok(t) = e.unescape() {
                        ns.push_str(&t);
                    }
                } else if in_text && want {
                    if let Ok(t) = e.unescape() {
                        text.push_str(&t);
                    }
                }
            }
            Ok(Event::Eof) => {
                st.complete = true;
                break;
            }
            Err(e) => tracing::warn!("XML parse error at {}: {e}", xml.error_position()),
            _ => {}
        }
        buf.clear();
    }
    st.unmatched = st.wiki_rows.saturating_sub(claimed.len() as u64);
    if st.complete {
        let missed: Vec<&String> = slugs.iter().filter(|s| !claimed.contains(*s)).take(20).collect();
        eprintln!("  unmatched sample: {missed:?}");
    }
    drop(get);
    drop(upd);
    conn.execute_batch("COMMIT")?;
    Ok(st)
}

/// Opening words, lower-cased, letters/digits only, apostrophes dropped (the
/// old stripper lost them).
fn opening(s: &str) -> HashSet<String> {
    s.split_whitespace()
        .map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase())
        .filter(|w| !w.is_empty())
        .take(60)
        .collect()
}

/// Do two bodies come from the same page? Jaccard of opening word sets >= 0.4.
pub fn same_page(old: &str, new: &str) -> bool {
    let (a, b) = (opening(old), opening(new));
    if a.is_empty() || b.is_empty() {
        return a.is_empty() && b.is_empty();
    }
    let inter = a.intersection(&b).count() as f64;
    let union = a.union(&b).count() as f64;
    inter / union >= 0.4
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lore_core::{Article, Source, Stage};

    fn art(slug: &str, title: &str, body: &str) -> Article {
        Article {
            slug: slug.into(),
            title: title.into(),
            body: body.into(),
            stage: Stage::Raw,
            source: Source::Wikipedia,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec!["mechanics".into()],
            quality: None,
            tokens: Some(1),
            created_at: Utc::now(),
        }
    }

    const LONG: &str = "It is a gas giant with a mass nearly 2.5 times that of all the other planets in the Solar System combined and slightly less than one-thousandth the mass of the Sun, and much more filler text here.";

    #[test]
    fn rewrites_matching_rows_only() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        db.upsert_article(&art("jupiter", "Jupiter", &format!("Jupiter orbits at a distance of , with Earths moon. {LONG}"))).unwrap();
        // Same slug as a different dump page: must keep its body.
        db.upsert_article(&art("borscht", "BORSCHT", "BORSCHT is an acronym")).unwrap();
        let dump = format!(
            "<mediawiki>\
<page><title>Borscht</title><ns>0</ns><revision><text>Borscht is a soup. {LONG}</text></revision></page>\
<page><title>Jupiter</title><ns>0</ns><revision><text>Jupiter orbits at a distance of {{{{convert|5.2|AU}}}}, with Earth&apos;s moon. {LONG}</text></revision></page>\
<page><title>Talk:Jupiter</title><ns>1</ns><revision><text>x</text></revision></page>\
</mediawiki>"
        );
        let conn = db.conn();
        let st = rebody(dump.as_bytes(), conn, None, None).unwrap();
        assert!(st.complete);
        assert_eq!(st.updated, 1);
        assert_eq!(st.dissimilar, 1);
        assert_eq!(st.unmatched, 1);
        let (body, domains): (String, String) = conn
            .query_row("SELECT body, domains FROM articles WHERE slug='jupiter'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert!(body.starts_with("Jupiter orbits at a distance of 5.2 AU, with Earth's moon."), "{body}");
        assert_eq!(domains, "[]");
        let b: String = conn.query_row("SELECT body FROM articles WHERE slug='borscht'", [], |r| r.get(0)).unwrap();
        assert_eq!(b, "BORSCHT is an acronym");
        // Update trigger is dropped for the pass; FTS catches up via rebuild.
        let trig: i64 = conn
            .query_row("SELECT count(*) FROM sqlite_master WHERE name='articles_au'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(trig, 0);
        conn.execute_batch("INSERT INTO articles_fts(articles_fts) VALUES('rebuild')").unwrap();
        let hit: i64 = conn
            .query_row("SELECT count(*) FROM articles_fts WHERE articles_fts MATCH '\"5.2 AU\"'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(hit, 1);
    }

    #[test]
    fn same_page_check() {
        assert!(same_page("Jupiter orbits the Sun at a distance of , with Earths moon", "Jupiter orbits the Sun at a distance of 5.2 AU, with Earth's moon"));
        assert!(!same_page("BORSCHT is an acronym for the set of functions performed by a line card", "Borscht is a sour soup, made with meat stock, vegetables and seasonings"));
    }

    #[test]
    fn sample_mode_writes_nothing() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        db.upsert_article(&art("jupiter", "Jupiter", &format!("New. {LONG}"))).unwrap();
        let dump = format!("<mediawiki><page><title>Jupiter</title><ns>0</ns><revision><text>New. {LONG}</text></revision></page></mediawiki>");
        let mut out = Vec::new();
        let st = rebody(dump.as_bytes(), db.conn(), None, Some(&mut out)).unwrap();
        assert_eq!(st.updated, 1);
        assert!(String::from_utf8(out).unwrap().contains("\"slug\":\"jupiter\""));
        let b: String = db.conn().query_row("SELECT body FROM articles WHERE slug='jupiter'", [], |r| r.get(0)).unwrap();
        assert_eq!(b, format!("New. {LONG}"));
    }
}
