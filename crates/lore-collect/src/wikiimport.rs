//! Fresh import of a MediaWiki XML dump into an empty lore.db: every
//! main-namespace, non-redirect page, stripped with the same wikitext
//! stripper `rebody-wikipedia` uses. Streaming; memory is one page plus the
//! set of seen slugs. Used to build packs (e.g. `wikipedia-simple`).

use std::collections::HashSet;
use std::io::BufRead;

use anyhow::Result;
use chrono::Utc;
use lore_core::{Article, Source, Stage};

#[derive(Debug, Default)]
pub struct ImportStats {
    pub pages_scanned: u64,
    pub inserted: u64,
    pub redirects: u64,
    pub other_ns: u64,
    pub too_short: u64,
    pub dup_slug: u64,
    pub panics: u64,
    pub complete: bool,
}

/// Bodies shorter than this after stripping are stubs and are skipped.
pub const MIN_BODY: usize = 200;

pub fn import(reader: impl BufRead, db: &lore_db::LoreDb, limit_pages: Option<u64>) -> Result<ImportStats> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut st = ImportStats::default();
    let conn = db.conn();
    conn.execute_batch("PRAGMA synchronous = OFF; BEGIN")?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut xml = Reader::from_reader(reader);
    let mut buf = Vec::with_capacity(1 << 16);
    let (mut in_page, mut in_title, mut in_ns, mut in_text) = (false, false, false, false);
    let (mut title, mut ns, mut text) = (String::new(), String::new(), String::new());
    let mut redirect = false;
    let mut pending = 0u32;
    let t0 = std::time::Instant::now();

    loop {
        match xml.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"page" => {
                    in_page = true;
                    title.clear();
                    ns.clear();
                    text.clear();
                    redirect = false;
                }
                b"title" if in_page => in_title = true,
                b"ns" if in_page => in_ns = true,
                b"text" if in_page => in_text = true,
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
                    if st.pages_scanned % 100_000 == 0 {
                        eprintln!(
                            "  {} pages | {} inserted | {:.0} pages/s",
                            st.pages_scanned, st.inserted,
                            st.pages_scanned as f64 / t0.elapsed().as_secs_f64()
                        );
                    }
                    if ns != "0" {
                        st.other_ns += 1;
                    } else if redirect || text.starts_with("#REDIRECT") || text.starts_with("#redirect") {
                        st.redirects += 1;
                    } else {
                        let slug = crate::clean::make_slug(&title, 80);
                        if slug.is_empty() || seen.contains(&slug) {
                            st.dup_slug += 1;
                        } else {
                            let stripped =
                                std::panic::catch_unwind(|| crate::clean::clean_text(&crate::wikitext::strip(&text)));
                            match stripped {
                                Err(_) => st.panics += 1,
                                Ok(body) if body.len() < MIN_BODY => st.too_short += 1,
                                Ok(body) => {
                                    let a = Article {
                                        slug: slug.clone(),
                                        title: title.clone(),
                                        tokens: Some((body.len() / 4) as u32),
                                        body,
                                        stage: Stage::Raw,
                                        source: Source::Wikipedia,
                                        parent_slug: None,
                                        parent2_slug: None,
                                        complexity: None,
                                        domains: vec![],
                                        quality: None,
                                        created_at: Utc::now(),
                                    };
                                    db.upsert_article(&a)?;
                                    seen.insert(slug);
                                    st.inserted += 1;
                                    pending += 1;
                                    if pending >= 5000 {
                                        conn.execute_batch("COMMIT; BEGIN")?;
                                        pending = 0;
                                    }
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
                let dst = if in_title {
                    Some(&mut title)
                } else if in_ns {
                    Some(&mut ns)
                } else if in_text {
                    Some(&mut text)
                } else {
                    None
                };
                if let (Some(d), Ok(t)) = (dst, e.unescape()) {
                    d.push_str(&t);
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
    conn.execute_batch("COMMIT")?;
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = r#"<mediawiki><page><title>Jupiter</title><ns>0</ns><revision><text>'''Jupiter''' is the fifth [[planet]] from the [[Sun]] and the largest in the [[Solar System]]. It is a gas giant with a mass more than two and a half times that of all the other planets in the Solar System combined, but slightly less than one-thousandth the mass of the Sun.</text></revision></page>
<page><title>Jove</title><ns>0</ns><redirect title="Jupiter"/><revision><text>#REDIRECT [[Jupiter]]</text></revision></page>
<page><title>Talk:Jupiter</title><ns>1</ns><revision><text>chat chat chat</text></revision></page>
<page><title>Stub</title><ns>0</ns><revision><text>Tiny.</text></revision></page></mediawiki>"#;

    #[test]
    fn imports_articles_only() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        let st = import(DUMP.as_bytes(), &db, None).unwrap();
        assert!(st.complete);
        assert_eq!((st.inserted, st.redirects, st.other_ns, st.too_short), (1, 1, 1, 1));
        let body: String = db.conn().query_row("SELECT body FROM articles WHERE slug='jupiter'", [], |r| r.get(0)).unwrap();
        assert!(body.contains("fifth planet") && !body.contains("[["));
        let n: i64 = db.conn().query_row("SELECT count(*) FROM articles_fts WHERE articles_fts MATCH 'giant'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }
}
