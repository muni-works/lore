//! Citation-friendly views of an article: stable section and passage ids with
//! character offsets into the stored body, so an agent can quote exactly what
//! it read and point back at it.
//!
//! Offsets count Unicode scalar values (`char`s) in the raw stored body, end
//! exclusive. Ids are positional within a section (`history.p3`), so they hold
//! as long as the body does; `rev` is a short hash of the body to tell when it
//! changed.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::OptionalExtension;
use serde::Serialize;

use crate::{Level, Lore};

/// Passages shorter than this (chars) are folded into the one before them, so a
/// display equation or a one-line lead-in stays with its paragraph.
const MIN_PASSAGE: usize = 160;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Passage {
    /// `<section id>.p<n>`, n from 1.
    pub id: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Section {
    /// `lead` for the text before the first heading, else the slugified heading
    /// (`-2`, `-3`… on repeats).
    pub id: String,
    /// Heading text; None for the lead.
    pub title: Option<String>,
    /// 1 for the lead, 2 for top-level headings, deeper below.
    pub level: u8,
    /// Span of the whole section, heading and subsections included. Its own
    /// `passages` are those before its first subsection.
    pub start: usize,
    pub end: usize,
    pub passages: Vec<Passage>,
}

/// Short, stable hash of a body (FNV-1a 64, hex) to version passage ids.
pub fn body_rev(body: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in body.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")[..12].to_string()
}

/// The chars `start..end` of `s` (clamped).
pub fn slice_chars(s: &str, start: usize, end: usize) -> &str {
    let mut idx = s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len()));
    let b0 = idx.by_ref().nth(start).unwrap_or(s.len());
    let b1 = if end > start { idx.nth(end - start - 1).unwrap_or(s.len()) } else { b0 };
    &s[b0..b1]
}

fn section_slug(t: &str) -> String {
    let s: String = t
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "section".into() } else { s }
}

/// Split a body into sections and passages.
///
/// Headings are markdown `#` lines, or bare lines equal to the next entry of
/// `headings` (Wikipedia keeps section titles as plain lines; the list comes
/// from links.db and is matched in order).
pub fn outline(body: &str, headings: &[(u8, String)]) -> Vec<Section> {
    // lines with char offsets
    let mut lines: Vec<(usize, usize, &str)> = Vec::new(); // start, end (excl. newline), text
    let mut pos = 0;
    for l in body.split('\n') {
        let n = l.chars().count();
        lines.push((pos, pos + n, l));
        pos += n + 1;
    }
    let total = body.chars().count();

    let mut next_h = 0;
    let mut sections: Vec<Section> = vec![Section {
        id: "lead".into(),
        title: None,
        level: 1,
        start: 0,
        end: total,
        passages: vec![],
    }];
    // paragraph spans per section, before merging
    let mut paras: Vec<Vec<(usize, usize)>> = vec![vec![]];
    let mut cur: Option<(usize, usize)> = None;
    let flush = |cur: &mut Option<(usize, usize)>, paras: &mut Vec<Vec<(usize, usize)>>| {
        if let Some(p) = cur.take() {
            paras.last_mut().unwrap().push(p);
        }
    };

    for &(s, e, text) in &lines {
        let t = text.trim();
        let hashes = t.chars().take_while(|&c| c == '#').count();
        let md = (hashes > 0 && t[hashes..].starts_with(' ')).then(|| {
            let lvl = t.chars().take_while(|&c| c == '#').count();
            (lvl.min(6) as u8, t.trim_start_matches('#').trim().to_string())
        });
        let wiki = (md.is_none() && next_h < headings.len() && !t.is_empty())
            .then(|| {
                // skip forward to a heading that matches, tolerating ones missing from the body
                headings[next_h..].iter().take(4).position(|(_, h)| h.trim() == t).map(|k| {
                    next_h += k + 1;
                    headings[next_h - 1].clone()
                })
            })
            .flatten();
        if let Some((lvl, title)) = md.or(wiki).filter(|(_, title)| !title.is_empty()) {
            flush(&mut cur, &mut paras);
            // an md H1 at the very top is the title, not a section
            let is_title = lvl == 1 && sections.len() == 1 && paras[0].is_empty();
            if !is_title {
                sections.last_mut().unwrap().end = s;
                sections.push(Section {
                    id: section_slug(&title),
                    title: Some(title),
                    level: lvl.max(2),
                    start: s,
                    end: total,
                    passages: vec![],
                });
                paras.push(vec![]);
            }
            continue;
        }
        if t.is_empty() {
            flush(&mut cur, &mut paras);
        } else {
            // span of the trimmed text, so passages never start or end in whitespace
            let ts = s + (text.chars().count() - text.trim_start().chars().count());
            let te = e - (text.chars().count() - text.trim_end().chars().count());
            cur = Some(match cur {
                Some((a, _)) => (a, te),
                None => (ts, te),
            });
        }
    }
    flush(&mut cur, &mut paras);

    // unique ids
    let mut seen: HashMap<String, usize> = HashMap::new();
    for sec in sections.iter_mut() {
        let n = seen.entry(sec.id.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            sec.id = format!("{}-{n}", sec.id);
        }
    }

    for (sec, ps) in sections.iter_mut().zip(paras) {
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (a, b) in ps {
            match merged.last_mut() {
                Some(last) if last.1 - last.0 < MIN_PASSAGE || b - a < MIN_PASSAGE => last.1 = b,
                _ => merged.push((a, b)),
            }
        }
        sec.passages = merged
            .into_iter()
            .enumerate()
            .map(|(i, (start, end))| Passage { id: format!("{}.p{}", sec.id, i + 1), start, end })
            .collect();
    }
    // a section spans its subsections: it ends where the next heading of the
    // same or a higher level starts
    for i in 1..sections.len() {
        let lvl = sections[i].level;
        sections[i].end = sections[i + 1..].iter().find(|s| s.level <= lvl).map_or(total, |s| s.start);
    }
    // drop an empty lead (body starts with a heading)
    if sections.len() > 1 && sections[0].passages.is_empty() {
        sections.remove(0);
    }
    sections
}

const STOP: &[&str] = &[
    "the", "and", "for", "are", "was", "were", "with", "that", "this", "from", "what", "which", "who",
    "how", "why", "when", "where", "does", "did", "has", "have", "had", "its", "into", "about", "not",
    "but", "can", "his", "her", "their", "they", "them", "than", "then", "there", "these", "those",
];

fn terms(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 && !STOP.contains(w))
        .map(str::to_string)
        .collect()
}

/// Rank passages of `body` against `query` by lexical overlap: each query term
/// found in a passage scores by how rare it is across the article's passages.
/// Returns (section index, passage index, score), best first, score > 0 only.
pub fn rank_passages(body: &str, sections: &[Section], query: &str, n: usize) -> Vec<(usize, usize, f32)> {
    let q: HashSet<String> = terms(query).into_iter().collect();
    if q.is_empty() {
        return vec![];
    }
    let mut bags: Vec<(usize, usize, HashSet<String>)> = Vec::new();
    for (si, s) in sections.iter().enumerate() {
        for (pi, p) in s.passages.iter().enumerate() {
            let mut t: HashSet<String> = terms(slice_chars(body, p.start, p.end)).into_iter().collect();
            if let Some(title) = &s.title {
                t.extend(terms(title));
            }
            t.retain(|w| q.contains(w));
            bags.push((si, pi, t));
        }
    }
    let df = |w: &String| bags.iter().filter(|b| b.2.contains(w)).count() as f32;
    let nb = bags.len() as f32;
    let idf: HashMap<&String, f32> = q.iter().map(|w| (w, (1.0 + nb / (1.0 + df(w))).ln())).collect();
    let mut out: Vec<(usize, usize, f32)> = bags
        .iter()
        .map(|(si, pi, t)| (*si, *pi, t.iter().map(|w| idf[w]).sum::<f32>()))
        .filter(|x| x.2 > 0.0)
        .collect();
    out.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    out.truncate(n);
    out
}

// ------------------------------------------------------------------
// Lore: cited article views
// ------------------------------------------------------------------

/// Base URL for canonical links: `LORE_PUBLIC_URL`, else this machine at
/// `LORE_PORT` (3000 if unset), which is where `lore serve` listens.
pub fn public_url() -> String {
    let var = |k: &str| std::env::var(k).ok().filter(|s| !s.trim().is_empty());
    public_url_from(var("LORE_PUBLIC_URL"), var("LORE_PORT"))
}

fn public_url_from(public: Option<String>, port: Option<String>) -> String {
    match public {
        Some(url) => url.trim().trim_end_matches('/').to_string(),
        None => format!("http://localhost:{}", port.as_deref().map_or("3000", str::trim)),
    }
}

pub fn article_url(slug: &str) -> String {
    format!("{}/article/{slug}", public_url())
}

/// An article with everything needed to cite it.
#[derive(Clone, Debug, Serialize)]
pub struct Cited {
    pub slug: String,
    /// The original article's slug (differs for reading-level rewrites).
    pub base: String,
    pub title: String,
    pub source: String,
    /// SPDX id, or `LicenseRef-*`.
    pub license: String,
    pub qid: Option<String>,
    /// Canonical URL on this server.
    pub url: String,
    /// Where the text came from upstream, when known (Wikipedia, arXiv, OEIS).
    pub source_url: Option<String>,
    /// Reading level of this text (original, core, intro, intermediate, expert).
    pub level: String,
    /// Other levels available: (level, slug).
    pub levels: Vec<(String, String)>,
    /// Hash of the body; passage ids and offsets are valid for this rev.
    pub rev: String,
    /// Body length in chars.
    pub chars: usize,
    pub sections: Vec<Section>,
    /// The stored row (body, stage, quality…); not serialized here.
    #[serde(skip)]
    pub article: lore_core::Article,
}

impl Cited {
    pub fn body(&self) -> &str {
        &self.article.body
    }

    /// Find a section by id, or the section holding a passage id (`history.p2`).
    pub fn find(&self, id: &str) -> Option<(&Section, Option<&Passage>)> {
        let sec_id = id.rsplit_once(".p").filter(|(_, n)| n.parse::<usize>().is_ok()).map(|(s, _)| s);
        if let Some(s) = self.sections.iter().find(|s| s.id == id) {
            return Some((s, None));
        }
        let s = self.sections.iter().find(|s| Some(s.id.as_str()) == sec_id)?;
        let p = s.passages.iter().find(|p| p.id == id)?;
        Some((s, Some(p)))
    }
}

fn upstream_url(source: &str, slug: &str, enwiki: Option<&str>) -> Option<String> {
    match source {
        // lore's titles are normalised; the real page name comes from Wikidata
        "wikipedia" => enwiki.map(|t| format!("https://en.wikipedia.org/wiki/{}", t.replace(' ', "_"))),
        "oeis" => Some(format!("https://oeis.org/{}", slug.to_uppercase())),
        "patent" if slug.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("https://patents.google.com/patent/US{slug}"))
        }
        "openalex" => Some(format!("https://openalex.org/{}", slug.to_uppercase())),
        _ => None,
    }
}

impl Lore {
    /// An article (optionally at a reading level) with sections, passages,
    /// license, QID and URLs. Section headings of rewrites come from their own
    /// body; originals also use links.db's heading list.
    pub fn cited(&self, slug: &str, level: Option<Level>) -> Result<Option<Cited>> {
        let Some(v) = self.get_article(slug, level)? else { return Ok(None) };
        let a = v.article.clone();
        let a = &a;
        let source = a.source.to_string();
        let headings = if a.slug == v.base { self.sections(&a.slug).unwrap_or_default() } else { vec![] };
        let sections = outline(&a.body, &headings);
        let license = self
            .with_db(|db| db.license_of(&a.slug))
            .ok()
            .flatten()
            .or_else(|| {
                let tb = self.textbooks.as_ref()?;
                tb.db.lock().unwrap_or_else(|e| e.into_inner()).license_of(&a.slug).ok().flatten()
            })
            .unwrap_or_else(|| lore_core::default_license(&source).to_string());
        let facts = self.facts(&v.base);
        let qid = facts.as_ref().map(|f| f.qid.clone());
        let enwiki = facts.as_ref().and_then(|f| f.enwiki.clone());
        Ok(Some(Cited {
            slug: a.slug.clone(),
            base: v.base.clone(),
            title: v.display_title.clone(),
            source_url: upstream_url(&source, &v.base, enwiki.as_deref()),
            source,
            license,
            qid,
            url: article_url(&a.slug),
            level: v.current.label().to_lowercase(),
            levels: v.levels.iter().map(|(l, s)| (l.label().to_lowercase(), s.clone())).collect(),
            rev: body_rev(&a.body),
            chars: a.body.chars().count(),
            sections,
            article: v.article,
        }))
    }
}

// ------------------------------------------------------------------
// Passage search
// ------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct PassageHit {
    pub id: String,
    /// Heading of the passage's section (None in the lead).
    pub section: Option<String>,
    pub start: usize,
    pub end: usize,
    pub text: String,
    /// Lexical match score within the article (0 when nothing matched and
    /// the lead stands in).
    pub score: f32,
}

#[derive(Clone, Debug, Serialize)]
pub struct PassageResult {
    pub slug: String,
    pub title: String,
    pub source: String,
    pub license: String,
    pub qid: Option<String>,
    pub url: String,
    pub rev: String,
    pub passages: Vec<PassageHit>,
}

/// Cap on one passage's text in passage search results (chars).
pub const PASSAGE_MAX: usize = 1200;

static SOURCES: std::sync::OnceLock<Vec<SourceInfo>> = std::sync::OnceLock::new();

impl Lore {
    /// [`Lore::source_counts`], computed once per process.
    pub fn sources(&self) -> Result<Vec<SourceInfo>> {
        if let Some(s) = SOURCES.get() {
            return Ok(s.clone());
        }
        let s = self.source_counts()?;
        Ok(SOURCES.get_or_init(|| s).clone())
    }

    /// Passage-level search. Retrieval is article-level (hybrid keyword +
    /// semantic over one vector per article); within each of the top
    /// `articles` hits the best `per` passages are picked lexically.
    pub fn passage_search(
        &self,
        q: &str,
        source: Option<&str>,
        articles: usize,
        per: usize,
    ) -> Result<(Vec<PassageResult>, bool)> {
        let r = match source {
            Some(s) => self.search_source(q, s, articles)?,
            None => self.search(q, articles)?,
        };
        let mut out = Vec::new();
        for h in &r.hits {
            let Some(c) = self.cited(&h.slug, None)? else { continue };
            let mut ranked = rank_passages(c.body(), &c.sections, q, per);
            if ranked.is_empty() && c.sections.first().is_some_and(|s| !s.passages.is_empty()) {
                ranked.push((0, 0, 0.0));
            }
            let passages = ranked
                .into_iter()
                .map(|(si, pi, score)| {
                    let s = &c.sections[si];
                    let p = &s.passages[pi];
                    let mut text = slice_chars(c.body(), p.start, p.end).to_string();
                    let mut end = p.end;
                    if p.end - p.start > PASSAGE_MAX {
                        text = slice_chars(c.body(), p.start, p.start + PASSAGE_MAX).to_string();
                        end = p.start + PASSAGE_MAX;
                    }
                    PassageHit { id: p.id.clone(), section: s.title.clone(), start: p.start, end, text, score }
                })
                .collect();
            out.push(PassageResult {
                slug: c.slug,
                title: c.title,
                source: c.source,
                license: c.license,
                qid: c.qid,
                url: c.url,
                rev: c.rev,
                passages,
            });
        }
        Ok((out, r.semantic))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_url_defaults_to_this_machine() {
        assert_eq!(public_url_from(None, None), "http://localhost:3000");
        assert_eq!(public_url_from(None, Some("8080".into())), "http://localhost:8080");
        assert_eq!(public_url_from(Some("https://lore.example/".into()), Some("8080".into())), "https://lore.example");
    }

    fn every_passage_slices(body: &str, secs: &[Section]) {
        for s in secs {
            assert!(s.start <= s.end && s.end <= body.chars().count());
            for p in &s.passages {
                assert!(s.start <= p.start && p.end <= s.end, "{p:?} outside {}", s.id);
                let t = slice_chars(body, p.start, p.end);
                assert_eq!(t, t.trim(), "passage {} not trimmed: {t:?}", p.id);
                assert!(!t.is_empty());
            }
        }
    }

    #[test]
    fn wiki_style_bare_headings() {
        let lead = "Entropy is a thermodynamic state variable that quantifies the probabilistic distribution of accessible microstates. It is used in many fields, from physics to information theory.";
        let hist = "The concept was introduced by Clausius in the 1850s, building on Carnot's analysis of heat engines; he named it after the Greek word for transformation, which sounds like energy.";
        let body = format!("{lead}\n\nHistory\n\n{hist}\n\n$$dS = \\frac{{\\delta Q}}{{T}}$$\n\nApplications\nThe fundamental relation of thermodynamics links internal energy, temperature, entropy, pressure and volume of a simple system; it holds for any reversible change.");
        let h = vec![(2u8, "History".to_string()), (2, "Applications".to_string())];
        let secs = outline(&body, &h);
        let ids: Vec<&str> = secs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["lead", "history", "applications"]);
        assert_eq!(secs[1].passages.len(), 1, "equation folds into its paragraph");
        assert_eq!(secs[1].passages[0].id, "history.p1");
        assert!(slice_chars(&body, secs[1].passages[0].start, secs[1].passages[0].end).ends_with("$$"));
        assert_eq!(slice_chars(&body, secs[0].passages[0].start, secs[0].passages[0].end), lead);
        every_passage_slices(&body, &secs);
    }

    #[test]
    fn markdown_headings_and_title() {
        let body = "# On codes\n\nIdentifying codes model fault detection. ".to_string()
            + &"x ".repeat(100)
            + "\n\n## Results\n\nWe show things.\n\n## Results\n\nAgain.";
        let secs = outline(&body, &[]);
        let ids: Vec<&str> = secs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["lead", "results", "results-2"]);
        // a parent section spans its subsections
        let b2 = "Lead.\n\n## History\n\n### Early\n\nOld times.\n\n### Late\n\nNew times.\n\n## After\n\nEnd.";
        let s2 = outline(b2, &[]);
        let h = s2.iter().find(|s| s.id == "history").unwrap();
        assert!(slice_chars(b2, h.start, h.end).contains("New times."));
        assert!(!slice_chars(b2, h.start, h.end).contains("End."));
        assert!(h.passages.is_empty());
        assert_eq!(s2[0].end, s2[1].start, "lead ends at the first heading");
        // `#include` is text, not a heading
        let s3 = outline("Use it like this:\n#include <stdio.h>\nand go on.", &[]);
        assert_eq!(s3.len(), 1);
        every_passage_slices(&body, &secs);
    }

    #[test]
    fn offsets_are_chars_not_bytes() {
        let body = "Ünïcödé ∑ text with $\\alpha$ é".repeat(8) + "\n\nSecond ∂ paragraph " + &"é".repeat(200);
        let secs = outline(&body, &[]);
        every_passage_slices(&body, &secs);
        let p = &secs[0].passages[1];
        assert!(slice_chars(&body, p.start, p.end).starts_with("Second ∂"));
    }

    #[test]
    fn slicing_and_rev() {
        assert_eq!(slice_chars("héllo", 1, 3), "él");
        assert_eq!(slice_chars("héllo", 3, 99), "lo");
        assert_eq!(slice_chars("héllo", 9, 12), "");
        assert_eq!(body_rev("a"), body_rev("a"));
        assert_ne!(body_rev("a"), body_rev("b"));
        assert_eq!(body_rev("a").len(), 12);
    }

    #[test]
    fn passages_rank_by_rare_terms() {
        let body = format!(
            "{}\n\n{}\n\n{}",
            "Heat flows from hot bodies to cold ones; this is the everyday face of the second law. ".repeat(3),
            "Boltzmann related entropy to the number of microstates with his famous formula carved on his tomb. ".repeat(3),
            "Heat engines convert heat into work, and no engine beats the Carnot efficiency limit. ".repeat(3)
        );
        let secs = outline(&body, &[]);
        let r = rank_passages(&body, &secs, "Boltzmann microstates formula", 2);
        assert_eq!(r[0].1, 1);
        assert!(rank_passages(&body, &secs, "the and", 3).is_empty());
    }
}

// ------------------------------------------------------------------
// Source-filtered search and installed sources
// ------------------------------------------------------------------

/// One installed source: name, article count, default license.
#[derive(Clone, Debug, Serialize)]
pub struct SourceInfo {
    pub source: String,
    pub articles: u64,
    pub license: String,
}

impl Lore {
    /// Hybrid search restricted to one source. Takes the deep fused list first
    /// (cached), then tops up from a keyword search inside the source, since a
    /// minority source rarely makes the top of a Wikipedia-heavy list.
    pub fn search_source(&self, q: &str, source: &str, limit: usize) -> Result<crate::SearchResults> {
        let known = self.sources()?;
        if !known.iter().any(|s| s.source == source) {
            let names: Vec<&str> = known.iter().map(|s| s.source.as_str()).collect();
            anyhow::bail!("unknown source {source:?}; installed: {}", names.join(", "));
        }
        let page = self.search_page(q, 0, crate::DEEP)?;
        let semantic = page.semantic;
        let mut hits: Vec<crate::Hit> = page.hits.into_iter().filter(|h| h.source == source).take(limit).collect();
        if hits.len() < limit {
            let mut more = self.with_db(|db| fts_search_source(db, q, source, limit))?;
            if let Some(tb) = &self.textbooks {
                let db = tb.db.lock().unwrap_or_else(|e| e.into_inner());
                more.extend(fts_search_source(&db, q, source, limit).unwrap_or_default());
            }
            let seen: HashSet<String> = hits.iter().map(|h| h.slug.clone()).collect();
            hits.extend(more.into_iter().filter(|h| !seen.contains(&h.slug)));
            hits.truncate(limit);
        }
        Ok(crate::SearchResults { hits, semantic })
    }

    /// Article counts per source (lore.db plus textbooks), largest first.
    /// A full scan (seconds on 10M rows): call once and cache.
    pub fn source_counts(&self) -> Result<Vec<SourceInfo>> {
        let mut counts: HashMap<String, u64> = self.with_db(|db| db.count_by_source())?.into_iter().collect();
        if let Some(tb) = &self.textbooks {
            let more = tb.db.lock().unwrap_or_else(|e| e.into_inner()).count_by_source().unwrap_or_default();
            for (s, n) in more {
                *counts.entry(s).or_default() += n;
            }
        }
        let mut out: Vec<SourceInfo> = counts
            .into_iter()
            .map(|(source, articles)| SourceInfo { license: lore_core::default_license(&source).to_string(), source, articles })
            .collect();
        out.sort_by(|a, b| b.articles.cmp(&a.articles).then(a.source.cmp(&b.source)));
        Ok(out)
    }
}

/// Candidates a source-filtered keyword search ranks (first matches in rowid order).
const SOURCE_CANDIDATES: i64 = 200;
/// Matches scanned for those candidates (bounds the cost when the source has few).
const SOURCE_SCAN: i64 = 200_000;

/// Keyword search inside one source. Ranking every match of a common word
/// across 10M rows takes minutes, so this takes the first
/// [`SOURCE_CANDIDATES`] matches inside the source among the first
/// [`SOURCE_SCAN`] matches overall (rowid order) and ranks only
/// those, one point lookup each (bm25, title-weighted): a top-up, not a full
/// ranking.
fn fts_search_source(db: &lore_db::LoreDb, q: &str, source: &str, limit: usize) -> Result<Vec<crate::Hit>> {
    let Some(fq) = crate::fts_query(q) else { return Ok(vec![]) };
    let conn = db.conn();
    let ids: Vec<i64> = conn
        .prepare_cached(
            "SELECT f.rowid FROM (SELECT rowid FROM articles_fts WHERE articles_fts MATCH ?1 LIMIT ?4) f
             CROSS JOIN articles a ON a.rowid = f.rowid WHERE a.source = ?2 LIMIT ?3",
        )?
        .query_map(rusqlite::params![fq, source, SOURCE_CANDIDATES, SOURCE_SCAN], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut one = conn.prepare_cached(
        "SELECT a.slug, a.title, a.source, a.domains,
                snippet(articles_fts, 1, char(2), char(3), '…', 28), bm25(articles_fts, 8.0, 1.0)
         FROM articles_fts JOIN articles a ON a.rowid = articles_fts.rowid
         WHERE articles_fts MATCH ?1 AND articles_fts.rowid = ?2",
    )?;
    let mut scored: Vec<(f64, crate::Hit)> = Vec::with_capacity(ids.len());
    for id in ids {
        let row = one
            .query_row(rusqlite::params![fq, id], |r| {
                Ok((
                    r.get::<_, f64>(5)?,
                    crate::Hit {
                        slug: r.get(0)?,
                        title: r.get(1)?,
                        source: r.get(2)?,
                        domains: crate::parse_domains(&r.get::<_, String>(3)?),
                        snippet: r.get(4)?,
                    },
                ))
            })
            .optional()?;
        scored.extend(row);
    }
    // bm25 is lower-is-better
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut hits: Vec<crate::Hit> = scored.into_iter().take(limit).map(|(_, h)| h).collect();
    crate::fix_titles(db, &mut hits)?;
    Ok(hits)
}
