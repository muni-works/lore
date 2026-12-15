//! Agent-facing JSON: citable articles, passage search, installed sources.
//! Pure functions over [`Lore`]; `server.rs` wires them to routes.

use anyhow::Result;
use lore_query::{
    cite::{slice_chars, Cited},
    Level, Lore,
};
use serde::Deserialize;
use serde_json::{json, Value};

/// Most chars a section or body slice returns in one response.
pub const MAX_CHARS: usize = 200_000;

#[derive(Debug, Default, Deserialize)]
pub struct ArticleQuery {
    /// original, core, intro, intermediate or expert.
    pub level: Option<String>,
    /// A section id (`history`) or passage id (`history.p2`): return only its text.
    pub section: Option<String>,
    /// Char offset into the selected text (paging).
    pub offset: Option<usize>,
    /// Max chars of text (default: all of it, up to [`MAX_CHARS`]).
    pub max_chars: Option<usize>,
}

#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError::Internal(e)
    }
}

pub fn parse_level(s: Option<&str>) -> Result<Option<Level>, ApiError> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => Level::parse(s).map(Some).ok_or_else(|| {
            ApiError::BadRequest(format!("unknown level {s:?}; use original, core, intro, intermediate or expert"))
        }),
    }
}

/// The selected text span: whole body, a section, or a passage, then paged.
/// Returns (start, end, end of the selection) in chars of the body.
pub fn select(c: &Cited, section: Option<&str>, offset: usize, max: usize) -> Result<(usize, usize, usize, Value), ApiError> {
    let (start, end, sel) = match section.map(str::trim).filter(|s| !s.is_empty()) {
        None => (0, c.chars, Value::Null),
        Some(id) => {
            let (s, p) = c.find(id).ok_or_else(|| {
                let ids: Vec<&str> = c.sections.iter().map(|s| s.id.as_str()).collect();
                ApiError::NotFound(format!("no section {id:?}; sections: {}", ids.join(", ")))
            })?;
            match p {
                Some(p) => (p.start, p.end, json!({ "id": p.id, "section": s.id, "title": s.title })),
                None => (s.start, s.end, json!({ "id": s.id, "title": s.title })),
            }
        }
    };
    let a = (start + offset).min(end);
    let b = (a + max.min(MAX_CHARS)).min(end);
    Ok((a, b, end, sel))
}

/// `/api/article/{slug}`: the stored row (as before) plus citation fields:
/// `url`, `source_url`, `license`, `qid`, `level`, `levels`, `rev`, `chars`,
/// `sections` (ids, char offsets, passages). With `section`, `offset` or
/// `max_chars`, `body` is that slice and `start`/`end` locate it.
pub fn article(l: &Lore, slug: &str, q: &ArticleQuery) -> Result<Value, ApiError> {
    let level = parse_level(q.level.as_deref())?;
    let c = l.cited(slug, level)?.ok_or_else(|| ApiError::NotFound("article not found".into()))?;
    let max = q.max_chars.unwrap_or(MAX_CHARS);
    let (a, b, sel_end, sel) = select(&c, q.section.as_deref(), q.offset.unwrap_or(0), max)?;
    let mut v = serde_json::to_value(&c.article).map_err(anyhow::Error::from)?;
    let extra = serde_json::to_value(&c).map_err(anyhow::Error::from)?;
    let (o, e) = (v.as_object_mut().unwrap(), extra.as_object().unwrap());
    for (k, val) in e {
        o.insert(k.clone(), val.clone());
    }
    if (a, b) != (0, c.chars) {
        o.insert("body".into(), slice_chars(c.body(), a, b).into());
    }
    o.insert("start".into(), a.into());
    o.insert("end".into(), b.into());
    o.insert("truncated".into(), (b < sel_end).into());
    if !sel.is_null() {
        o.insert("selected".into(), sel);
    }
    Ok(v)
}

#[derive(Debug, Deserialize)]
pub struct PassageQuery {
    pub q: String,
    /// Only this source (`wikipedia`, `arxiv`, `oeis`…).
    pub source: Option<String>,
    /// Articles to look in (default 5, max 20).
    pub limit: Option<usize>,
    /// Passages per article (default 2, max 5).
    pub per: Option<usize>,
}

/// `/api/passages?q=`: the best passages of the top articles, with ids and offsets.
pub fn passages(l: &Lore, q: &PassageQuery) -> Result<Value, ApiError> {
    let query = q.q.trim();
    if query.is_empty() {
        return Err(ApiError::BadRequest("q is empty".into()));
    }
    let source = q.source.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(src) = source {
        let known = l.sources()?;
        if !known.iter().any(|s| s.source == src) {
            let names: Vec<&str> = known.iter().map(|s| s.source.as_str()).collect();
            return Err(ApiError::BadRequest(format!("unknown source {src:?}; installed: {}", names.join(", "))));
        }
    }
    let (hits, semantic) = l.passage_search(
        query,
        source,
        q.limit.unwrap_or(5).clamp(1, 20),
        q.per.unwrap_or(2).clamp(1, 5),
    )?;
    Ok(json!({
        "query": query,
        "semantic": semantic,
        "retrieval": "article-level hybrid search; passages ranked lexically within each article",
        "results": hits,
    }))
}

/// `/api/sources`: what is installed, with counts and default licenses.
pub fn sources(l: &Lore) -> Result<Value, ApiError> {
    let s = l.sources()?;
    let total: u64 = s.iter().map(|x| x.articles).sum();
    Ok(json!({ "total": total, "semantic": l.semantic_enabled(), "sources": s }))
}
