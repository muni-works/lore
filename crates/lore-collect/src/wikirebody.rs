//! Re-strip Wikipedia article bodies in place, from the dump, with the current
//! [`crate::wikitext`] stripper.
//!
//! Meant to run against a *copy* of lore.db: it rewrites `body`, `tokens` and
//! resets `domains` to `[]` (for `lore filter classify` to redo) on rows with
//! `source = 'wikipedia'`. Slugs, titles, stages and every other source are
//! untouched, so side dbs keyed by slug (links/images/rank/aliases) stay valid.
//!
//! Pages are matched to rows the way links-build matches them: by slug, first
//! dump page whose slug is free wins.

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
        conn.execute_batch("DROP TRIGGER IF EXISTS articles_au; PRAGMA synchronous = OFF")?;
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
                            claimed.insert(slug.clone());
                            let old: Option<String> = get.query_row(params![slug], |r| r.get(0)).ok();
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
                                    conn.execute_batch("COMMIT; BEGIN")?;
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
    drop(get);
    drop(upd);
    conn.execute_batch("COMMIT")?;
    Ok(st)
}
