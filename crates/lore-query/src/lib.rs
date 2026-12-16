//! lore-query: the shared read side of lore.
//!
//! One [`Lore`] handle owns a small pool of read-only db connections, the
//! reading-level index, and (optionally) the vector store plus the embeddings
//! client used for semantic search. The wiki reader (`lore-web`) and the MCP
//! server (`lore-mcp`) are both thin faces over it.
//!
//! Everything here is blocking (rusqlite + `reqwest::blocking`); async callers
//! should wrap calls in `spawn_blocking`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use lore_core::Article;
use lore_db::LoreDb;
use lore_embed::openai::OpenAiEmbedder;
use lore_embed::vecstore::VecIndex;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

pub mod cite;
pub mod facts;
pub mod rank;
pub mod spell;
pub use rank::Ranker;

/// Connections in the default pool.
pub const POOL: usize = 4;
/// How many related items an article shows.
pub const RELATED: usize = 8;

/// Start of a highlighted match in [`Hit::snippet`].
pub const MARK_START: char = '\u{2}';
/// End of a highlighted match in [`Hit::snippet`].
pub const MARK_END: char = '\u{3}';

// ------------------------------------------------------------------
// Levels
// ------------------------------------------------------------------

/// Reading levels, in switcher order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Original,
    Core,
    Intro,
    Intermediate,
    Expert,
}

impl Level {
    pub const ALL: [Level; 5] = [
        Level::Original,
        Level::Core,
        Level::Intro,
        Level::Intermediate,
        Level::Expert,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Level::Original => "Original",
            Level::Core => "Core",
            Level::Intro => "Intro",
            Level::Intermediate => "Intermediate",
            Level::Expert => "Expert",
        }
    }

    /// Slug suffix used by derived articles (`<parent>-<suffix>`).
    pub fn from_suffix(s: &str) -> Option<Self> {
        match s {
            "compressed" => Some(Level::Core),
            "intro" => Some(Level::Intro),
            "intermediate" => Some(Level::Intermediate),
            "expert" => Some(Level::Expert),
            _ => None,
        }
    }

    /// Parse a user-supplied level name (label, lowercase, or slug suffix).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase();
        match s.as_str() {
            "original" | "raw" => Some(Level::Original),
            "core" => Some(Level::Core),
            other => Self::from_suffix(other),
        }
    }
}

/// parent slug -> derived versions, and child slug -> parent slug.
/// Built once at startup from the (small, indexed) compressed/leveled stages,
/// because `parent_slug` has no index and a lookup scans 10M rows.
#[derive(Default, Debug)]
pub struct Levels {
    pub children: HashMap<String, Vec<(Level, String)>>,
    pub parent: HashMap<String, String>,
}

impl Levels {
    pub fn load(db: &LoreDb) -> Result<Self> {
        let mut lv = Levels::default();
        let mut stmt = db.conn().prepare(
            "SELECT slug, parent_slug FROM articles
             WHERE stage IN ('compressed','leveled') AND parent_slug IS NOT NULL",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let slug: String = r.get(0)?;
            let parent: String = r.get(1)?;
            let Some(level) = slug
                .strip_prefix(parent.as_str())
                .and_then(|s| s.strip_prefix('-'))
                .and_then(Level::from_suffix)
            else {
                continue;
            };
            lv.parent.insert(slug.clone(), parent.clone());
            lv.children.entry(parent).or_default().push((level, slug));
        }
        for v in lv.children.values_mut() {
            v.sort();
        }
        Ok(lv)
    }

    /// The original (parent) slug for any slug.
    pub fn base<'a>(&'a self, slug: &'a str) -> &'a str {
        self.parent.get(slug).map(String::as_str).unwrap_or(slug)
    }

    /// All versions of `base`, Original first. Empty when it has no derived versions.
    pub fn versions(&self, base: &str) -> Vec<(Level, String)> {
        let mut out = Vec::new();
        if let Some(kids) = self.children.get(base) {
            out.push((Level::Original, base.to_string()));
            out.extend(kids.iter().cloned());
        }
        out
    }
}

// ------------------------------------------------------------------
// Semantic
// ------------------------------------------------------------------

/// Optional semantic search: a flat vector store plus the embeddings server
/// used for queries. Configured via `LORE_VEC_DIR` and `LORE_EMBED_URL`
/// (and `LORE_EMBED_KEY`, read by the embedder).
pub struct Semantic {
    dir: PathBuf,
    index: RwLock<Option<Arc<VecIndex>>>,
    embedder: OpenAiEmbedder,
}

impl Semantic {
    /// `None` (keyword-only search) when no embeddings endpoint is configured.
    /// Vectors: `LORE_VEC_DIR`, else `vec/` next to lore.db.
    pub fn from_env(db_path: &str) -> Option<Self> {
        let Some(url) = lore_core::paths::embed_url() else {
            tracing::info!("LORE_EMBED_URL unset: semantic search off, keyword only");
            return None;
        };
        Some(Self::new(lore_core::paths::beside_db(db_path, "LORE_VEC_DIR", "vec"), &url))
    }

    pub fn new(dir: PathBuf, url: &str) -> Self {
        let index = Self::load(&dir);
        let dims = index.as_ref().map(|i| i.meta.dims).unwrap_or(512);
        let model = index
            .as_ref()
            .map(|i| i.meta.model.clone())
            .unwrap_or_else(|| "Qwen/Qwen3-Embedding-0.6B".into());
        Self {
            dir,
            index: RwLock::new(index),
            embedder: OpenAiEmbedder::new(url, &model, dims, std::time::Duration::from_secs(3)),
        }
    }

    fn load(dir: &Path) -> Option<Arc<VecIndex>> {
        match VecIndex::open(dir) {
            Ok(i) if !i.is_empty() => {
                tracing::info!(vectors = i.len(), dims = i.meta.dims, "vector store loaded");
                Some(Arc::new(i))
            }
            Ok(_) => None,
            Err(e) => {
                tracing::warn!("no vector store at {}: {e:#}", dir.display());
                None
            }
        }
    }

    fn current(&self) -> Option<Arc<VecIndex>> {
        self.index.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Re-map the store if the backfill has appended to it.
    fn refresh(&self) {
        let cur = self.current().map(|i| i.len()).unwrap_or(0);
        if let Some(new) = Self::load(&self.dir) {
            if new.len() > cur {
                *self.index.write().unwrap_or_else(|e| e.into_inner()) = Some(new);
            }
        }
    }
}

// ------------------------------------------------------------------
// Results
// ------------------------------------------------------------------

/// A search hit. `snippet` is plain text with [`MARK_START`]..[`MARK_END`]
/// around FTS matches (not HTML-escaped).
#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    pub slug: String,
    pub title: String,
    pub source: String,
    pub domains: Vec<String>,
    pub snippet: String,
}

impl Hit {
    /// Snippet with the match markers removed.
    pub fn plain_snippet(&self) -> String {
        self.snippet.replace([MARK_START, MARK_END], "")
    }
}

#[derive(Clone, Debug)]
pub struct SearchResults {
    pub hits: Vec<Hit>,
    /// True when semantic results were fused in.
    pub semantic: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Related {
    pub items: Vec<(String, String)>, // slug, title
    pub total: usize,
}

/// An article plus everything a reader needs around it.
#[derive(Debug)]
pub struct ArticleView {
    pub article: Article,
    /// The original (parent) slug.
    pub base: String,
    /// The parent's title for derived versions; the article's own otherwise.
    pub display_title: String,
    /// All versions incl. Original; empty if the article has no derived versions.
    pub levels: Vec<(Level, String)>,
    pub current: Level,
    pub related: Related,
}

// ------------------------------------------------------------------
// Lore
// ------------------------------------------------------------------

pub struct Lore {
    pool: Vec<Mutex<LoreDb>>,
    next: AtomicUsize,
    pub levels: Levels,
    /// max(rowid): instant, unlike COUNT(*) over 10M rows.
    pub total: u64,
    semantic: Option<Semantic>,
    /// The vector store alone, when there is one but no embeddings server: enough
    /// to find an article's neighbours, not to search by meaning.
    vectors: Option<Arc<VecIndex>>,
    /// Wikilinks recovered from the dump (`lore links-build`), if present.
    links_db: Option<Mutex<rusqlite::Connection>>,
    /// Wikipedia redirects as `alias slug -> lore slug` (`lore aliases-build`), if present.
    aliases_db: Option<Mutex<rusqlite::Connection>>,
    /// Article images (`lore images-build`), if present.
    images_db: Option<Mutex<rusqlite::Connection>>,
    /// Wikidata facts (`lore wikidata-build` + `wikidata-join`), if present.
    wikidata_db: Option<Mutex<rusqlite::Connection>>,
    /// Popularity prior (`lore links-rank`), if present.
    rank_db: Option<Mutex<rusqlite::Connection>>,
    /// Further read-only corpora searched beside this one: open textbooks
    /// (`lore textbooks-build`) and supplement packs, in attach order.
    supplements: Vec<Supplement>,
    /// `license.spdx` of the pack this db came from (`pack.json` beside it), if any.
    pack_license: Option<String>,
    /// Spelling corrections (`lore spell-build`), if present.
    speller: Option<spell::Speller>,
    /// Recent deep (fused) result lists, so later pages of a search are cheap.
    search_cache: Mutex<SearchCache>,
}

/// How deep a paged search goes: candidates per list, and fused results kept.
pub const DEEP: usize = 200;
/// The first results of a paged search, ranked exactly as `search(q, HEAD)`.
pub const HEAD: usize = 30;
/// Hamming candidates the vector pass rescores for a deep search.
const DEEP_RESCORE: usize = 1000;
const CACHE_CAP: usize = 64;
/// A query naming an article with at least this many in-links is never respelled.
pub const SPELL_KEEP_INDEG: u32 = 50;
/// How deep into each list to check article bodies for disambiguation pages.
const NAV_CHECK: usize = 10;
const CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// A small time-bounded LRU of fused result lists, keyed by normalized query.
#[derive(Default)]
struct SearchCache(std::collections::VecDeque<(String, std::time::Instant, Arc<SearchResults>)>);

impl SearchCache {
    fn get(&mut self, key: &str) -> Option<Arc<SearchResults>> {
        let now = std::time::Instant::now();
        self.0.retain(|(_, t, _)| now.duration_since(*t) < CACHE_TTL);
        let i = self.0.iter().position(|(k, _, _)| k == key)?;
        let e = self.0.remove(i)?;
        let r = e.2.clone();
        self.0.push_back(e);
        Some(r)
    }
    fn put(&mut self, key: String, r: Arc<SearchResults>) {
        self.0.retain(|(k, _, _)| *k != key);
        if self.0.len() >= CACHE_CAP {
            self.0.pop_front();
        }
        self.0.push_back((key, std::time::Instant::now(), r));
    }
}

/// One page of a deep search.
#[derive(Clone, Debug)]
pub struct SearchPage {
    pub hits: Vec<Hit>,
    /// Results in the whole fused list (at most [`DEEP`]).
    pub total: usize,
    pub semantic: bool,
}

/// A citation recovered from the dump (`refs` in links.db).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Citation {
    pub title: Option<String>,
    pub url: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    /// Journal / website / publisher.
    pub work: Option<String>,
    /// Readable one-line rendering; always set.
    pub text: String,
}

/// An external link from the page (mostly its "External links" section).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExtLink {
    pub url: String,
    pub text: Option<String>,
}

/// Per-page extras: lead image file name (not fetched) and infobox flag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PageMeta {
    pub image: Option<String>,
    pub infobox: bool,
}

/// Default `links.db` location: `LORE_LINKS_DB`, else next to `lore.db`.
pub fn links_db_path(db_path: &str) -> PathBuf {
    lore_core::paths::beside_db(db_path, "LORE_LINKS_DB", "links.db")
}

/// Default `rank.db` location: `LORE_RANK_DB`, else next to `lore.db`.
/// Default `aliases.db` location: `LORE_ALIASES_DB`, else next to `lore.db`.
pub fn aliases_db_path(db_path: &str) -> PathBuf {
    lore_core::paths::beside_db(db_path, "LORE_ALIASES_DB", "aliases.db")
}

/// Default `images.db` location: `LORE_IMAGES_DB`, else next to `lore.db`.
pub fn images_db_path(db_path: &str) -> PathBuf {
    lore_core::paths::beside_db(db_path, "LORE_IMAGES_DB", "images.db")
}

/// One image of a Wikipedia article (`images.db`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleImage {
    /// Wikimedia file name, no namespace, spaces not underscores.
    pub file: String,
    pub caption: String,
    /// Heading id it sits under (`lore_core::section_id`); "" = the lead.
    pub section: String,
    /// It precedes this paragraph of the section.
    pub para: u32,
    /// `thumb`, `gallery` or `infobox`.
    pub kind: String,
}

/// Default `spell.db` location: `LORE_SPELL_DB`, else next to `lore.db`.
pub fn spell_db_path(db_path: &str) -> PathBuf {
    lore_core::paths::beside_db(db_path, "LORE_SPELL_DB", "spell.db")
}

/// Default `textbooks.db` location: `LORE_TEXTBOOKS_DB`, else next to `lore.db`.
pub fn textbooks_db_path(db_path: &str) -> PathBuf {
    lore_core::paths::beside_db(db_path, "LORE_TEXTBOOKS_DB", "textbooks.db")
}

/// Default textbook vector store: `LORE_TEXTBOOKS_VEC`, else `textbooks-vec/` next to `lore.db`.
pub fn textbooks_vec_path(db_path: &str) -> PathBuf {
    lore_core::paths::beside_db(db_path, "LORE_TEXTBOOKS_VEC", "textbooks-vec")
}

/// Supplement pack dirs to serve beside the primary db: `LORE_SUPPLEMENTS`, a
/// path list like `PATH` (`:`-separated on Unix). Each dir holds a `lore.db`
/// and optionally `vec/`. `lore serve` sets it from the installed packs.
pub fn supplement_dirs() -> Vec<PathBuf> {
    std::env::var_os("LORE_SUPPLEMENTS")
        .map(|v| std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).collect())
        .unwrap_or_default()
}

/// A supplement corpus (textbooks, or a supplement pack): its own db (LoreDb
/// schema) and optional vectors, keyed by that db's rowids. Read-only;
/// articles absent from lore.db fall back here.
pub struct Supplement {
    db: Mutex<LoreDb>,
    vec: Option<Arc<VecIndex>>,
    /// `license.spdx` of its pack (`pack.json` beside the db), if any.
    pack_license: Option<String>,
}

/// `license.spdx` from the `pack.json` beside `db`, if there is one.
pub fn pack_license(db: &Path) -> Option<String> {
    let m: serde_json::Value = serde_json::from_slice(&std::fs::read(db.with_file_name("pack.json")).ok()?).ok()?;
    m["license"]["spdx"].as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// The license of `slug` in `db`: the row's own (or its parent's) override,
/// else the pack's license, else the source default. None if `db` lacks it.
fn license_in(db: &LoreDb, pack: Option<&str>, slug: &str) -> Result<Option<String>> {
    let Some(effective) = db.license_of(slug)? else { return Ok(None) };
    if let Some(pack) = pack {
        let source: String = db.conn().query_row("SELECT source FROM articles WHERE slug = ?1", [slug], |r| r.get(0))?;
        // lore-db folds "no override" into the source default; read that as no override
        if effective == lore_core::default_license(&source) {
            return Ok(Some(pack.to_string()));
        }
    }
    Ok(Some(effective))
}

/// Supplement hits weigh a little under lore's own in the final fusion, so a
/// supplement's best article lands among the first results, not on top of them.
const TEXTBOOK_WEIGHT: f32 = 0.92;

/// Reciprocal-rank merge of lore's fused list with one supplement list (weighted),
/// keeping `pinned` first and deduping by slug and lowercase title.
pub fn merge_textbook_hits(main: Vec<Hit>, books: Vec<Hit>, pinned: Option<&str>, limit: usize) -> Vec<Hit> {
    merge_supplement_hits(main, vec![books], pinned, limit)
}

/// Reciprocal-rank merge of lore's fused list with any number of supplement
/// lists, each weighted [`TEXTBOOK_WEIGHT`], keeping `pinned` first and
/// deduping by slug and lowercase title (the earlier list wins).
pub fn merge_supplement_hits(main: Vec<Hit>, lists: Vec<Vec<Hit>>, pinned: Option<&str>, limit: usize) -> Vec<Hit> {
    if lists.iter().all(Vec::is_empty) {
        return main;
    }
    const K: f32 = 60.0;
    let mut scored: Vec<(f32, Hit)> = Vec::with_capacity(main.len() + lists.iter().map(Vec::len).sum::<usize>());
    for (w, list) in std::iter::once((1.0, main)).chain(lists.into_iter().map(|l| (TEXTBOOK_WEIGHT, l))) {
        for (rank, h) in list.into_iter().enumerate() {
            let pin = pinned == Some(h.slug.as_str()) && w == 1.0;
            let sc = if pin { f32::MAX } else { w / (K + rank as f32 + 1.0) };
            scored.push((sc, h));
        }
    }
    // stable: on equal scores the main list, then earlier supplements, win the dedupe
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut seen = HashSet::new();
    let mut titles = HashSet::new();
    scored
        .into_iter()
        .map(|(_, h)| h)
        .filter(|h| seen.insert(h.slug.clone()) && titles.insert(h.title.to_lowercase()))
        .take(limit)
        .collect()
}

pub fn rank_db_path(db_path: &str) -> PathBuf {
    lore_core::paths::beside_db(db_path, "LORE_RANK_DB", "rank.db")
}

impl Lore {
    /// Open the db at `path` read-only, build the level index, and configure
    /// semantic search from the environment.
    pub fn open(path: &str) -> Result<Self> {
        anyhow::ensure!(
            Path::new(path).exists(),
            "no lore.db at {path}: set LORE_DATA_DIR (or --db / LORE_DB), or fetch a pack with `lore pull <pack>`"
        );
        let pool = (0..POOL)
            .map(|_| LoreDb::open_readonly(path))
            .collect::<Result<Vec<_>>>()?;
        let mut lore = Self::from_pool(pool, Semantic::from_env(path))?.with_pack_license(pack_license(Path::new(path))).with_links(&links_db_path(path)).with_rank(&rank_db_path(path))
            .with_aliases(&aliases_db_path(path))
            .with_images(&images_db_path(path))
            .with_spell(&spell_db_path(path))
            .with_supplement(&textbooks_db_path(path), &textbooks_vec_path(path))
            .with_wikidata(&facts::wikidata_db_path(path));
        for dir in supplement_dirs() {
            lore = lore.with_supplement(&dir.join("lore.db"), &dir.join("vec"));
        }
        if lore.semantic.is_none() {
            let dir = lore_core::paths::beside_db(path, "LORE_VEC_DIR", "vec");
            if dir.join("meta.json").exists() {
                lore.vectors = Semantic::load(&dir);
            }
        }
        tracing::info!(
            parents = lore.levels.children.len(),
            total = lore.total,
            semantic = lore.semantic.is_some(),
            "lore opened"
        );
        Ok(lore)
    }

    /// Build from already-open connections (e.g. one `LoreDb::open_memory()` in tests).
    pub fn from_pool(pool: Vec<LoreDb>, semantic: Option<Semantic>) -> Result<Self> {
        anyhow::ensure!(!pool.is_empty(), "empty db pool");
        let levels = Levels::load(&pool[0])?;
        let total: i64 = pool[0]
            .conn()
            .query_row("SELECT COALESCE(MAX(rowid),0) FROM articles", [], |r| r.get(0))?;
        Ok(Self {
            pool: pool.into_iter().map(Mutex::new).collect(),
            next: AtomicUsize::new(0),
            levels,
            total: total as u64,
            semantic,
            vectors: None,
            links_db: None,
            aliases_db: None,
            images_db: None,
            wikidata_db: None,
            search_cache: Mutex::default(),
            rank_db: None,
            speller: None,
            supplements: Vec::new(),
            pack_license: None,
        })
    }

    /// Attach a `links.db` (opened read-only). A missing or unreadable file
    /// leaves links off: [`Lore::links`] and [`Lore::backlinks`] return empty.
    pub fn with_links(mut self, path: &Path) -> Self {
        if !path.exists() {
            return self;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match rusqlite::Connection::open_with_flags(path, flags) {
            Ok(c) => {
                tracing::info!("links db: {}", path.display());
                self.links_db = Some(Mutex::new(c));
            }
            Err(e) => tracing::warn!("links db {} unusable: {e}", path.display()),
        }
        self
    }

    /// Attach a `rank.db` (read-only). Missing → no popularity prior.
    pub fn with_rank(mut self, path: &Path) -> Self {
        if !path.exists() {
            return self;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match rusqlite::Connection::open_with_flags(path, flags) {
            Ok(c) => {
                tracing::info!("rank db: {}", path.display());
                self.rank_db = Some(Mutex::new(c));
            }
            Err(e) => tracing::warn!("rank db {} unusable: {e}", path.display()),
        }
        self
    }

    /// Attach a supplement corpus (a `textbooks.db` or a supplement pack's
    /// `lore.db`) and its vector store, both read-only, searched beside this
    /// one. A missing db is skipped; a missing vector store leaves it
    /// keyword-only. Call once per supplement; earlier ones win slug clashes.
    pub fn with_supplement(mut self, db: &Path, vec: &Path) -> Self {
        if !db.exists() {
            return self;
        }
        let Some(p) = db.to_str() else { return self };
        match LoreDb::open_readonly(p) {
            Ok(d) => {
                let vec = Semantic::load(vec);
                tracing::info!(vectors = vec.as_ref().map(|v| v.len()).unwrap_or(0), "supplement db: {}", db.display());
                self.supplements.push(Supplement { db: Mutex::new(d), vec, pack_license: pack_license(db) });
            }
            Err(e) => tracing::warn!("supplement db {} unusable: {e:#}", db.display()),
        }
        self
    }

    /// How many supplement corpora are attached.
    pub fn supplements(&self) -> usize {
        self.supplements.len()
    }

    /// Each supplement's hits for `q`, in attach order: FTS fused with vector
    /// hits (when `qv` is given).
    fn supplement_hits(&self, q: &str, qv: Option<&[f32]>, limit: usize) -> Vec<Vec<Hit>> {
        self.supplements
            .iter()
            .map(|sup| {
                let db = sup.db.lock().unwrap_or_else(|e| e.into_inner());
                let fts = fts_search(&db, q, limit).unwrap_or_else(|e| {
                    tracing::debug!("supplement fts: {e:#}");
                    vec![]
                });
                let vec_hits = match (qv, &sup.vec) {
                    (Some(qv), Some(idx)) => {
                        let ids: Vec<u32> = idx.search(qv, limit, 200.max(limit)).into_iter().map(|(id, _)| id).collect();
                        hits_by_rowid(&db, &ids).unwrap_or_default()
                    }
                    _ => vec![],
                };
                fuse(fts, vec_hits, None, limit)
            })
            .collect()
    }

    /// Set the license of the pack the primary db came from (`Lore::open`
    /// reads it from `pack.json` beside the db).
    pub fn with_pack_license(mut self, spdx: Option<String>) -> Self {
        self.pack_license = spdx;
        self
    }

    /// Run `f` on each supplement db in attach order until it returns `Some`.
    fn in_supplements<T>(&self, mut f: impl FnMut(&LoreDb) -> Result<Option<T>>) -> Result<Option<T>> {
        for sup in &self.supplements {
            if let Some(t) = f(&sup.db.lock().unwrap_or_else(|e| e.into_inner()))? {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }

    /// The license of the article `slug`, from the db (pack) that holds it:
    /// the row's override (or its parent's), else that pack's `license.spdx`,
    /// else the source default. lore.db first, then each supplement. None if
    /// no db has it.
    pub fn license_of(&self, slug: &str) -> Result<Option<String>> {
        if let Some(l) = self.with_db(|db| license_in(db, self.pack_license.as_deref(), slug))? {
            return Ok(Some(l));
        }
        for sup in &self.supplements {
            let db = sup.db.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(l) = license_in(&db, sup.pack_license.as_deref(), slug)? {
                return Ok(Some(l));
            }
        }
        Ok(None)
    }

    /// Attach a `spell.db` (read-only). Missing → no spelling corrections.
    pub fn with_spell(mut self, path: &Path) -> Self {
        if !path.exists() {
            return self;
        }
        match spell::Speller::open(path) {
            Ok(s) => {
                tracing::info!(words = s.len(), "spell db: {}", path.display());
                self.speller = Some(s);
            }
            Err(e) => tracing::warn!("spell db {} unusable: {e}", path.display()),
        }
        self
    }

    /// A corrected query for `q` when its words look misspelled ("chemestry" ->
    /// "chemistry"), unless `q` is itself the title of a well-linked article
    /// (in-degree >= [`SPELL_KEEP_INDEG`]). None without spell.db.
    pub fn did_you_mean(&self, q: &str) -> Option<String> {
        let sp = self.speller.as_ref()?;
        let t = std::time::Instant::now();
        let r = self.respell(sp, q);
        tracing::debug!(us = t.elapsed().as_micros() as u64, corrected = r.is_some(), "did_you_mean");
        r
    }

    fn respell(&self, sp: &spell::Speller, q: &str) -> Option<String> {
        // documents containing `term`, counting no further than `cap`
        let df = |term: &str, cap: i64| -> i64 {
            self.with_db(|db| {
                Ok(db
                    .conn()
                    .prepare_cached(
                        "SELECT count(*) FROM (SELECT rowid FROM articles_fts WHERE articles_fts MATCH ?1 LIMIT ?2)",
                    )?
                    .query_row(params![format!("\"{term}\""), cap], |r| r.get::<_, i64>(0))?)
            })
            .unwrap_or(i64::MAX)
        };
        let fixed = sp.correct(q, &df)?;
        let own = slugify(q);
        if self.indeg([own.as_str()]).values().any(|&n| n >= SPELL_KEEP_INDEG) {
            return None;
        }
        Some(fixed)
    }

    /// In-link counts for `slugs` (absent → not in the map). One primary-key
    /// lookup each; empty when there's no rank.db.
    pub fn indeg<'a>(&self, slugs: impl IntoIterator<Item = &'a str>) -> HashMap<String, u32> {
        let mut out = HashMap::new();
        let Some(m) = &self.rank_db else { return out };
        let c = m.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut stmt) = c.prepare_cached("SELECT n FROM indeg WHERE dst = ?1") else {
            return out;
        };
        for s in slugs {
            if let Ok(Some(n)) = stmt.query_row(params![s], |r| r.get::<_, i64>(0)).optional() {
                out.insert(s.to_string(), n as u32);
            }
        }
        out
    }

    fn ranker(&self, q: &str, lists: &[&[Hit]]) -> Ranker {
        let slugs = lists.iter().flat_map(|l| l.iter().map(|h| h.slug.as_str()));
        let nav = self.disambiguation_pages(lists.iter().flat_map(|l| l.iter().take(NAV_CHECK).map(|h| h.slug.as_str())));
        Ranker::new(q, self.indeg(slugs)).with_nav(nav)
    }

    /// Of these slugs, the ones whose opening reads like a disambiguation page.
    /// Primary-key lookups of the first few hundred bytes; errors count as "no".
    fn disambiguation_pages<'a>(&self, slugs: impl Iterator<Item = &'a str>) -> HashSet<String> {
        let slugs: Vec<&str> = slugs.collect();
        self.with_db(|db| {
            let mut stmt = db.conn().prepare_cached("SELECT substr(body, 1, 300) FROM articles WHERE slug = ?1")?;
            let mut out = HashSet::new();
            for s in slugs {
                let head: Option<String> = stmt.query_row(params![s], |r| r.get(0)).optional()?;
                if head.is_some_and(|h| rank::is_disambiguation_text(&h)) {
                    out.insert(s.to_string());
                }
            }
            Ok(out)
        })
        .unwrap_or_default()
    }

    /// Attach an `aliases.db` (read-only). Missing or unreadable leaves aliases off.
    pub fn with_aliases(mut self, path: &Path) -> Self {
        if !path.exists() {
            return self;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match rusqlite::Connection::open_with_flags(path, flags) {
            Ok(c) => {
                tracing::info!("aliases db: {}", path.display());
                self.aliases_db = Some(Mutex::new(c));
            }
            Err(e) => tracing::warn!("aliases db {} unusable: {e}", path.display()),
        }
        self
    }

    /// Attach a `wikidata.db` (read-only). Missing or unreadable: [`Lore::facts`] is None.
    pub fn with_wikidata(mut self, path: &Path) -> Self {
        if !path.exists() {
            return self;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match rusqlite::Connection::open_with_flags(path, flags) {
            Ok(c) => {
                tracing::info!("wikidata db: {}", path.display());
                self.wikidata_db = Some(Mutex::new(c));
            }
            Err(e) => tracing::warn!("wikidata db {} unusable: {e}", path.display()),
        }
        self
    }

    /// Wikidata QID and facts of the original article (any level resolves to it).
    /// No db, no table or no QID: None.
    pub fn facts(&self, slug: &str) -> Option<facts::Facts> {
        let c = self.wikidata_db.as_ref()?;
        let base = self.levels.base(slug).to_string();
        let c = c.lock().unwrap_or_else(|e| e.into_inner());
        facts::facts(&c, &base).unwrap_or_else(|e| {
            tracing::debug!("facts lookup: {e}");
            None
        })
    }

    /// Attach an `images.db` (read-only). Missing or unreadable: [`Lore::images`] is empty.
    pub fn with_images(mut self, path: &Path) -> Self {
        if !path.exists() {
            return self;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match rusqlite::Connection::open_with_flags(path, flags) {
            Ok(c) => {
                tracing::info!("images db: {}", path.display());
                self.images_db = Some(Mutex::new(c));
            }
            Err(e) => tracing::warn!("images db {} unusable: {e}", path.display()),
        }
        self
    }

    /// Images of the original Wikipedia article, in page order (one indexed query).
    /// Any version resolves to the original. No db, table or rows: empty.
    pub fn images(&self, slug: &str) -> Result<Vec<ArticleImage>> {
        let Some(c) = &self.images_db else { return Ok(vec![]) };
        let base = self.levels.base(slug).to_string();
        let c = c.lock().unwrap_or_else(|e| e.into_inner());
        let rows = c
            .prepare_cached("SELECT file, caption, section, para, kind FROM images WHERE slug = ?1 ORDER BY ord")
            .and_then(|mut st| {
                st.query_map(params![base], |r| {
                    Ok(ArticleImage {
                        file: r.get(0)?,
                        caption: r.get(1)?,
                        section: r.get(2)?,
                        para: r.get::<_, i64>(3)?.max(0) as u32,
                        kind: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            });
        match rows {
            Ok(v) => Ok(v),
            Err(e) => {
                tracing::debug!("images lookup: {e}");
                Ok(vec![])
            }
        }
    }

    /// The lore slug a redirect slug points at (`usa` -> `united-states`).
    /// No db, no table, or no row: `None`.
    pub fn alias(&self, key: &str) -> Option<String> {
        let c = self.aliases_db.as_ref()?;
        let c = c.lock().unwrap_or_else(|e| e.into_inner());
        c.prepare_cached("SELECT slug FROM aliases WHERE alias_slug = ?1")
            .and_then(|mut st| st.query_row(params![key], |r| r.get(0)).optional())
            .unwrap_or_else(|e| {
                tracing::debug!("alias lookup failed: {e}");
                None
            })
    }

    /// Slugs to try, in order, for the exact-match pin of query `q`: its own
    /// slug, the redirect it names, then singular forms and their redirects.
    pub fn pin_candidates(&self, q: &str) -> Vec<String> {
        let base = slugify(q);
        if base.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        for s in std::iter::once(base.clone()).chain(singulars(&base)) {
            let a = self.alias(&s);
            for c in std::iter::once(s).chain(a) {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        out
    }

    /// Whether `q` names an article: its slug, a redirect, or a singular form exists.
    fn names_article(&self, q: &str) -> Result<bool> {
        let cands = self.pin_candidates(q);
        self.with_db(|db| {
            for c in &cands {
                if slug_exists(db, c)? {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    /// For a slug with no article: the article a redirect or singular form
    /// names, if one exists.
    pub fn canonical_slug(&self, slug: &str) -> Result<Option<String>> {
        let mut cands = self.pin_candidates(slug);
        cands.retain(|c| c != slug);
        self.with_db(|db| {
            for c in cands {
                let hit: Option<String> = db
                    .conn()
                    .query_row("SELECT slug FROM articles WHERE slug = ?1", params![c], |r| r.get(0))
                    .optional()?;
                if hit.is_some() {
                    return Ok(hit);
                }
            }
            Ok(None)
        })
    }

    pub fn links_enabled(&self) -> bool {
        self.links_db.is_some()
    }

    /// Outgoing wikilinks of an article (any version resolves to the original):
    /// `(anchor, destination slug)` in order of first appearance, deduplicated.
    /// The anchor is text that occurs in the original body.
    pub fn links(&self, slug: &str) -> Result<Vec<(String, String)>> {
        let Some(c) = &self.links_db else { return Ok(vec![]) };
        let base = self.levels.base(slug);
        let c = c.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = c.prepare_cached("SELECT anchor, dst FROM links WHERE src = ?1 ORDER BY ord")?;
        let rows = stmt.query_map(params![base], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Run a query on links.db; a missing file or table (older build) is empty.
    fn on_links<T: Default>(&self, f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>) -> Result<T> {
        let Some(c) = &self.links_db else { return Ok(T::default()) };
        let c = c.lock().unwrap_or_else(|e| e.into_inner());
        match f(&c) {
            Ok(v) => Ok(v),
            Err(rusqlite::Error::SqliteFailure(_, Some(m))) if m.starts_with("no such table") => Ok(T::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Citations of an article (original version), in document order.
    pub fn refs(&self, slug: &str) -> Result<Vec<Citation>> {
        let base = self.levels.base(slug).to_string();
        self.on_links(|c| {
            c.prepare_cached(
                "SELECT title, url, author, date, work, text FROM refs WHERE src = ?1 ORDER BY ord",
            )?
            .query_map(params![base], |r| {
                Ok(Citation {
                    title: r.get(0)?,
                    url: r.get(1)?,
                    author: r.get(2)?,
                    date: r.get(3)?,
                    work: r.get(4)?,
                    text: r.get(5)?,
                })
            })?
            .collect()
        })
    }

    /// External links of an article (original version), in document order.
    pub fn external_links(&self, slug: &str) -> Result<Vec<ExtLink>> {
        let base = self.levels.base(slug).to_string();
        self.on_links(|c| {
            c.prepare_cached("SELECT url, text FROM ext_links WHERE src = ?1 ORDER BY ord")?
                .query_map(params![base], |r| Ok(ExtLink { url: r.get(0)?, text: r.get(1)? }))?
                .collect()
        })
    }

    /// Wikipedia categories of an article, in page order.
    pub fn categories(&self, slug: &str) -> Result<Vec<String>> {
        let base = self.levels.base(slug).to_string();
        self.on_links(|c| {
            c.prepare_cached("SELECT name FROM categories WHERE src = ?1 ORDER BY ord")?
                .query_map(params![base], |r| r.get(0))?
                .collect()
        })
    }

    /// Section headings of the original page: (level, title), level 2 = top level.
    /// Titles match the heading text left in the body.
    pub fn sections(&self, slug: &str) -> Result<Vec<(u8, String)>> {
        let base = self.levels.base(slug).to_string();
        self.on_links(|c| {
            c.prepare_cached("SELECT level, title FROM sections WHERE src = ?1 ORDER BY ord")?
                .query_map(params![base], |r| Ok((r.get::<_, i64>(0)? as u8, r.get(1)?)))?
                .collect()
        })
    }

    /// Lead image and infobox flag, if the page was in the dump.
    pub fn page_meta(&self, slug: &str) -> Result<Option<PageMeta>> {
        let base = self.levels.base(slug).to_string();
        self.on_links(|c| {
            c.prepare_cached("SELECT image, infobox FROM page_meta WHERE slug = ?1")?
                .query_row(params![base], |r| Ok(PageMeta { image: r.get(0)?, infobox: r.get::<_, i64>(1)? != 0 }))
                .optional()
        })
    }

    /// Articles that link here: `(slug, title)`, at most `limit`, plus the total count.
    pub fn backlinks(&self, slug: &str, limit: usize) -> Result<(Vec<(String, String)>, usize)> {
        let Some(c) = &self.links_db else { return Ok((vec![], 0)) };
        let base = self.levels.base(slug);
        let (srcs, total) = {
            let c = c.lock().unwrap_or_else(|e| e.into_inner());
            let total: i64 = c
                .prepare_cached("SELECT COUNT(DISTINCT src) FROM links WHERE dst = ?1")?
                .query_row(params![base], |r| r.get(0))?;
            let mut stmt = c.prepare_cached(
                "SELECT DISTINCT src FROM links WHERE dst = ?1 ORDER BY src LIMIT ?2",
            )?;
            let srcs: Vec<String> = stmt
                .query_map(params![base, limit as i64], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            (srcs, total as usize)
        };
        let items = self.with_db(|db| {
            srcs.into_iter()
                .map(|s| {
                    let t: Option<String> = db
                        .conn()
                        .query_row("SELECT title FROM articles WHERE slug = ?1", params![s], |r| r.get(0))
                        .optional()?;
                    Ok((s, t.unwrap_or_default()))
                })
                .collect()
        })?;
        Ok((items, total))
    }

    /// Up to `scan` distinct articles that link to `slug`, in index order (not ranked).
    /// Bounded, unlike [`Lore::backlinks`]' count: hub pages have 100k+ in-links.
    pub fn backlink_sample(&self, slug: &str, scan: usize) -> Result<Vec<String>> {
        let base = self.levels.base(slug).to_string();
        self.on_links(|c| {
            let first: Vec<String> = c
                .prepare_cached("SELECT DISTINCT src FROM links WHERE dst = ?1 LIMIT ?2")?
                .query_map(params![base, scan as i64], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if first.len() < scan {
                return Ok(first);
            }
            // more than fit: spread the sample across the alphabet rather than taking
            // only the first names (index order is by src)
            let per = (scan / 13).max(1) as i64;
            let mut stmt = c.prepare_cached("SELECT DISTINCT src FROM links WHERE dst = ?1 AND src >= ?2 LIMIT ?3")?;
            let mut out = vec![];
            let mut seen = HashSet::new();
            for p in ["0", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z"] {
                for s in stmt.query_map(params![base, p, per], |r| r.get::<_, String>(0))? {
                    let s = s?;
                    if seen.insert(s.clone()) {
                        out.push(s);
                    }
                }
            }
            Ok(out)
        })
    }

    /// Which of `srcs` link to `slug`: one indexed query per chunk.
    pub fn which_link_to(&self, slug: &str, srcs: &[String]) -> Result<HashSet<String>> {
        let base = self.levels.base(slug).to_string();
        let mut out = HashSet::new();
        for chunk in srcs.chunks(400) {
            let qs = vec!["?"; chunk.len()].join(",");
            let sql = format!("SELECT DISTINCT src FROM links WHERE dst = ? AND src IN ({qs})");
            let found: Vec<String> = self.on_links(|c| {
                let mut stmt = c.prepare(&sql)?;
                let args = std::iter::once(&base).chain(chunk.iter());
                let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| r.get(0))?;
                rows.collect()
            })?;
            out.extend(found);
        }
        Ok(out)
    }

    /// `slug -> (rowid, title)` for those of `slugs` that are stored; one query per chunk.
    pub fn titles(&self, slugs: &[String]) -> Result<HashMap<String, (u32, String)>> {
        let mut out = HashMap::new();
        if slugs.is_empty() {
            return Ok(out);
        }
        self.with_db(|db| {
            for chunk in slugs.chunks(400) {
                let qs = vec!["?"; chunk.len()].join(",");
                let mut stmt = db
                    .conn()
                    .prepare(&format!("SELECT slug, rowid, title FROM articles WHERE slug IN ({qs})"))?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u32, r.get::<_, String>(2)?))
                })?;
                for row in rows {
                    let (s, id, t) = row?;
                    out.insert(s, (id, t));
                }
            }
            Ok(())
        })?;
        Ok(out)
    }

    pub fn semantic_enabled(&self) -> bool {
        self.semantic.is_some()
    }

    /// Re-map the vector store if it grew. Cheap; call periodically.
    pub fn refresh(&self) {
        if let Some(s) = &self.semantic {
            s.refresh();
        }
    }

    pub fn with_db<T>(&self, f: impl FnOnce(&LoreDb) -> Result<T>) -> Result<T> {
        let i = self.next.fetch_add(1, Ordering::Relaxed) % self.pool.len();
        let db = self.pool[i].lock().unwrap_or_else(|e| e.into_inner());
        f(&db)
    }

    /// Hybrid search: FTS (exact slug, titles, then bodies) fused with vector
    /// hits by reciprocal rank fusion. Falls back to FTS alone if semantic is
    /// off or the embeddings server is unreachable.
    pub fn search(&self, q: &str, limit: usize) -> Result<SearchResults> {
        let mut r = self.search_with(q, &[(limit, 400)])?;
        Ok(r.pop().unwrap_or(SearchResults { hits: vec![], semantic: false }))
    }

    /// `limit` results of a search starting at `offset`, cut from one deep fused
    /// list ([`DEEP`] per list) that is cached for a while, so paging is cheap.
    pub fn search_page(&self, q: &str, offset: usize, limit: usize) -> Result<SearchPage> {
        let key = q.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let cached = self.search_cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key);
        let all = match cached {
            Some(r) => r,
            None => {
                // the head keeps exactly the ranking a plain `search(q, HEAD)` gives (deeper
                // pools let long-tail neighbours outscore head articles); the deep list
                // only fills the pages after it
                let mut lists = self.search_with(q, &[(HEAD, 400), (DEEP, DEEP_RESCORE)])?.into_iter();
                let (mut head, deep) = (lists.next().unwrap(), lists.next().unwrap());
                let mut seen: HashSet<String> = head.hits.iter().map(|h| h.slug.clone()).collect();
                let mut titles: HashSet<String> = head.hits.iter().map(|h| h.title.to_lowercase()).collect();
                head.hits.extend(
                    deep.hits
                        .into_iter()
                        .filter(|h| seen.insert(h.slug.clone()) && titles.insert(h.title.to_lowercase())),
                );
                let r = Arc::new(head);
                // an FTS-only fallback (embeddings down) is not kept, so the next try can fuse
                if r.semantic || self.semantic.is_none() {
                    self.search_cache.lock().unwrap_or_else(|e| e.into_inner()).put(key, r.clone());
                }
                r
            }
        };
        Ok(SearchPage {
            hits: all.hits.iter().skip(offset).take(limit).cloned().collect(),
            total: all.hits.len(),
            semantic: all.semantic,
        })
    }

    /// One fused list per `(limit, rescore)` depth, sharing one query embedding
    /// and one keyword pass (the shallower FTS lists are prefixes of the deepest).
    fn search_with(&self, q: &str, depths: &[(usize, usize)]) -> Result<Vec<SearchResults>> {
        let deepest = depths.iter().map(|d| d.0).max().unwrap_or(0);
        // keyword side sees a what/how question stripped to its topic when that names an
        // article ("what is inflation" -> Inflation, "what are mitochondria" via the plural);
        // a partial strip ("heart pump blood") pulls it toward narrow titles, so that stays
        // whole, as does a title that reads like a question ("What Is Life?"). The embedding
        // always gets the full question.
        let full = q;
        let mut kq = keyword_form(q);
        if kq != full && (self.names_article(full)? || !self.names_article(&kq)?) {
            kq = full.to_string();
        }
        let q = kq.as_str();
        let cands = self.pin_candidates(q);
        let fts = self.with_db(|db| fts_search_pinned(db, q, deepest, &cands))?;
        let cut = |n: usize| fts.iter().take(n).cloned().collect::<Vec<_>>();
        // an exact-title match that is really a disambiguation page ("Python may refer
        // to:") is not pinned; the ranker's NAV prior then lets the real topics through
        let pinned = fts
            .first()
            .filter(|h| cands.contains(&h.slug))
            .map(|h| h.slug.clone())
            .filter(|p| self.disambiguation_pages(std::iter::once(p.as_str())).is_empty());
        let fts_only = || {
            Ok(depths
                .iter()
                .map(|&(n, _)| {
                    let head = cut(n);
                    let ranker = self.ranker(q, &[&head]);
                    let hits = fuse_ranked(&ranker, head, vec![], pinned.as_deref(), n);
                    let books = self.supplement_hits(q, None, n);
                    SearchResults { hits: merge_supplement_hits(hits, books, pinned.as_deref(), n), semantic: false }
                })
                .collect())
        };
        let Some(sem) = &self.semantic else {
            return fts_only();
        };
        let Some(index) = sem.current() else {
            return fts_only();
        };
        let qv = match sem.embedder.embed_query(full) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("query embedding failed, FTS only: {e:#}");
                return fts_only();
            }
        };
        depths
            .iter()
            .map(|&(limit, rescore)| {
                let ids: Vec<u32> =
                    index.search(&qv, limit, rescore.max(limit)).into_iter().map(|(id, _)| id).collect();
                let vec_hits = self.with_db(|db| hits_by_rowid(db, &ids))?;
                let head = cut(limit);
                let ranker = self.ranker(q, &[&head, &vec_hits]);
                let hits = fuse_ranked(&ranker, head, vec_hits, pinned.as_deref(), limit);
                let books = self.supplement_hits(q, Some(&qv), limit);
                Ok(SearchResults { hits: merge_supplement_hits(hits, books, pinned.as_deref(), limit), semantic: true })
            })
            .collect()
    }

    /// Fetch an article. With `level`, returns that reading level of the
    /// article's family (None if that level doesn't exist).
    pub fn get_article(&self, slug: &str, level: Option<Level>) -> Result<Option<ArticleView>> {
        let slug = match level {
            None => slug.to_string(),
            Some(l) => {
                let base = self.levels.base(slug);
                if l == Level::Original {
                    base.to_string()
                } else {
                    match self.levels.versions(base).into_iter().find(|(x, _)| *x == l) {
                        Some((_, s)) => s,
                        None => return Ok(None),
                    }
                }
            }
        };
        let Some(article) = self.article(&slug)? else {
            return Ok(None);
        };
        let base = self.levels.base(&article.slug).to_string();
        let levels = self.levels.versions(&base);
        let current = levels
            .iter()
            .find(|(_, sl)| *sl == article.slug)
            .map(|(l, _)| *l)
            .unwrap_or(Level::Original);
        let related = self.related_for(&base, &levels)?;
        let display_title = if base != article.slug {
            self.article(&base)?
                .map(|p| p.title)
                .unwrap_or_else(|| clean_title(&article.title).to_string())
        } else {
            article.title.clone()
        };
        Ok(Some(ArticleView {
            article,
            base,
            display_title,
            levels,
            current,
            related,
        }))
    }

    /// Raw article row, no extras (what `/api/article` serves).
    /// ID-like titles are replaced with the body's first line.
    pub fn article(&self, slug: &str) -> Result<Option<Article>> {
        let mut a = self.with_db(|db| db.get_article(slug))?;
        if a.is_none() {
            a = self.in_supplements(|db| db.get_article(slug))?;
        }
        if let Some(a) = a.as_mut() {
            if let Some(t) = lore_core::title_from_body(&a.title, &a.body) {
                a.title = t;
            }
        }
        Ok(a)
    }

    /// Linked articles, topped up with semantic neighbours, for any version of an article.
    pub fn related(&self, slug: &str) -> Result<Related> {
        let base = self.levels.base(slug).to_string();
        let levels = self.levels.versions(&base);
        self.related_for(&base, &levels)
    }

    fn related_for(&self, base: &str, levels: &[(Level, String)]) -> Result<Related> {
        let skip: Vec<&str> = levels.iter().map(|(_, s)| s.as_str()).collect();
        let mut related = self.with_db(|db| links(db, base, &skip))?;
        if related.items.len() < RELATED {
            let have: HashSet<String> = related.items.iter().map(|(sl, _)| sl.clone()).collect();
            for (sl, t) in self.neighbours(base, RELATED).unwrap_or_default() {
                if related.items.len() >= RELATED {
                    break;
                }
                if !have.contains(&sl) && !skip.contains(&sl.as_str()) {
                    related.items.push((sl, t));
                    related.total += 1;
                }
            }
        }
        Ok(related)
    }

    /// The vector store, with or without an embeddings server to query it by text.
    fn vector_index(&self) -> Option<Arc<VecIndex>> {
        self.semantic.as_ref().and_then(|s| s.current()).or_else(|| self.vectors.clone())
    }

    /// Semantic neighbours of an article, if it has a vector.
    pub fn neighbours(&self, slug: &str, k: usize) -> Result<Vec<(String, String)>> {
        let Some(index) = self.vector_index() else {
            return Ok(vec![]);
        };
        let rowid: Option<i64> = self.with_db(|db| {
            Ok(db
                .conn()
                .query_row("SELECT rowid FROM articles WHERE slug = ?1", params![slug], |r| r.get(0))
                .optional()?)
        })?;
        let Some(pos) = rowid.and_then(|r| index.position(r as u32)) else {
            return Ok(vec![]);
        };
        let v = index.vector(pos);
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
        let v: Vec<f32> = v.into_iter().map(|x| x / n).collect();
        let ids: Vec<u32> = index
            .search(&v, k + 1, 200)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| Some(*id as i64) != rowid)
            .take(k)
            .collect();
        let hits = self.with_db(|db| hits_by_rowid(db, &ids))?;
        Ok(hits.into_iter().map(|h| (h.slug, h.title)).collect())
    }

    /// Rowids of the articles nearest `text` in meaning, best first. Vectors only,
    /// no keyword pass. Empty when there is no vector store; `Err` when the
    /// embeddings server cannot be reached.
    pub fn nearest_by_meaning(&self, text: &str, k: usize) -> Result<Vec<u32>> {
        let Some(sem) = &self.semantic else { return Ok(vec![]) };
        let Some(index) = sem.current() else { return Ok(vec![]) };
        let qv = sem.embedder.embed_query(text)?;
        Ok(index.search(&qv, k, 400).into_iter().map(|(id, _)| id).collect())
    }

    /// Rowids of the articles nearest an article already in the vector store, best
    /// first, itself left out. Empty when it has no vector yet.
    pub fn neighbours_of(&self, rowid: u32, k: usize) -> Vec<u32> {
        let Some(index) = self.vector_index() else { return vec![] };
        let Some(i) = index.position(rowid) else { return vec![] };
        let mut v = index.vector(i);
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if n > 0.0 {
            v.iter_mut().for_each(|x| *x /= n);
        }
        index.search(&v, k + 1, 400).into_iter().map(|(id, _)| id).filter(|&id| id != rowid).take(k).collect()
    }

    /// Cosine similarity of two articles' vectors, when both are in the vector store.
    pub fn cosine(&self, a: u32, b: u32) -> Option<f32> {
        let index = self.vector_index()?;
        let (va, vb) = (index.vector(index.position(a)?), index.vector(index.position(b)?));
        let (mut d, mut na, mut nb) = (0f32, 0f32, 0f32);
        for (x, y) in va.iter().zip(vb.iter()) {
            d += x * y;
            na += x * x;
            nb += y * y;
        }
        (na > 0.0 && nb > 0.0).then(|| d / (na.sqrt() * nb.sqrt()))
    }

    /// A random article slug, preferring ones with some substance.
    pub fn random(&self) -> Result<Option<String>> {
        let max = self.total;
        self.with_db(|db| random_slug(db, max))
    }
}

// ------------------------------------------------------------------
// Query helpers
// ------------------------------------------------------------------

/// Turn free text into a safe FTS5 query: every token quoted, implicit AND.
/// The keyword form of a question: "how does photosynthesis work" → "photosynthesis",
/// "what is the speed of light" → "speed of light". The question word, a following
/// auxiliary, articles and a trailing "work"-style verb would otherwise all have to
/// match in FTS (tokens are ANDed) and the exact-slug pin could never fire. Non-questions,
/// and questions that would strip to nothing, come back unchanged. Embeddings keep the
/// full question.
pub fn keyword_form(q: &str) -> String {
    // "what is X" / "how does X work" ask about X itself; why/who/when/where ask about
    // something else ("why is the sky blue" is not Sky Blue), so they stay whole
    const WH: &[&str] = &["what", "how"];
    const AUX: &[&str] = &[
        "is", "are", "was", "were", "do", "does", "did", "can", "could", "should", "would", "will",
    ];
    const ARTICLES: &[&str] = &["the", "a", "an"];
    const TAIL: &[&str] = &["work", "works", "function", "happen", "mean"];
    let toks: Vec<&str> = q.trim().trim_end_matches('?').split_whitespace().collect();
    let lower = |t: &str| t.to_lowercase();
    if toks.len() < 3 || !WH.contains(&lower(toks[0]).as_str()) {
        return q.to_string();
    }
    let mut rest = &toks[1..];
    if rest.first().is_some_and(|t| AUX.contains(&lower(t).as_str())) {
        rest = &rest[1..];
    }
    if rest.len() > 1 && rest.last().is_some_and(|t| TAIL.contains(&lower(t).as_str())) {
        rest = &rest[..rest.len() - 1];
    }
    let kept: Vec<&str> = rest.iter().copied().filter(|t| !ARTICLES.contains(&lower(t).as_str())).collect();
    if kept.is_empty() {
        return q.to_string();
    }
    kept.join(" ")
}

fn slug_exists(db: &LoreDb, slug: &str) -> Result<bool> {
    Ok(db
        .conn()
        .prepare_cached("SELECT 1 FROM articles WHERE slug = ?1")?
        .query_row(params![slug], |_| Ok(()))
        .optional()?
        .is_some())
}

pub fn fts_query(q: &str) -> Option<String> {
    let toks: Vec<String> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .take(12)
        .map(|t| format!("\"{t}\""))
        .collect();
    (!toks.is_empty()).then(|| toks.join(" "))
}

pub fn slugify(q: &str) -> String {
    lore_core::query_slug(q)
}

/// Cheap singular forms of a slug's last word, most specific first:
/// `mitochondria` → `mitochondrion`, `stories` → `story`, `boxes` → `box`,
/// `cats` → `cat`. Not a stemmer: only candidates for an exact lookup.
pub fn singulars(slug: &str) -> Vec<String> {
    let (head, last) = match slug.rsplit_once('-') {
        Some((h, l)) => (format!("{h}-"), l),
        None => (String::new(), slug),
    };
    let mut out = Vec::new();
    let mut push = |w: String| {
        if w.len() >= 2 && w != last {
            out.push(format!("{head}{w}"));
        }
    };
    if last.len() < 4 || !last.is_ascii() {
        return out;
    }
    if let Some(b) = last.strip_suffix("ia") {
        push(format!("{b}ion")); // mitochondria, criteria-ish
        push(format!("{b}ium")); // bacteria, media
    }
    if let Some(b) = last.strip_suffix('a') {
        push(format!("{b}um")); // data, strata
    }
    if let Some(b) = last.strip_suffix('i') {
        push(format!("{b}us")); // fungi, nuclei
    }
    if let Some(b) = last.strip_suffix("ies") {
        push(format!("{b}y"));
    }
    if let Some(b) = last.strip_suffix("es") {
        if b.ends_with(['s', 'x', 'z']) || b.ends_with("ch") || b.ends_with("sh") {
            push(b.to_string());
        }
    }
    if let Some(b) = last.strip_suffix('s') {
        if !b.ends_with('s') && !last.ends_with("us") && !last.ends_with("is") {
            push(b.to_string());
        }
    }
    out
}


/// Strip trailing " (intro)" etc. from derived titles.
pub fn clean_title(t: &str) -> &str {
    for suf in [" (compressed)", " (intro)", " (intermediate)", " (expert)"] {
        if let Some(s) = t.strip_suffix(suf) {
            return s;
        }
    }
    t
}

/// Stored title, or the body's first line when the stored one is an ID
/// (OpenAlex `W…`, patent numbers). One primary-key lookup, only for ID titles.
fn readable_title(db: &LoreDb, slug: &str, title: String) -> Result<String> {
    if !lore_core::title_is_id(&title) {
        return Ok(title);
    }
    let head: Option<String> = db
        .conn()
        .prepare_cached("SELECT substr(body, 1, 400) FROM articles WHERE slug = ?1")?
        .query_row(params![slug], |r| r.get(0))
        .optional()?;
    Ok(head
        .and_then(|b| lore_core::title_from_body(&title, &b))
        .unwrap_or(title))
}

fn fix_titles(db: &LoreDb, hits: &mut [Hit]) -> Result<()> {
    for h in hits {
        let t = std::mem::take(&mut h.title);
        h.title = readable_title(db, &h.slug, t)?;
    }
    Ok(())
}

fn parse_domains(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

/// Keyword search: exact slug first, then title matches, then body matches,
/// deduped by slug and by (case-insensitive) title.
pub fn fts_search(db: &LoreDb, q: &str, limit: usize) -> Result<Vec<Hit>> {
    fts_search_pinned(db, q, limit, &[slugify(q)])
}

/// [`fts_search`], pinning the first of `pins` (slugs, in order) that exists.
pub fn fts_search_pinned(db: &LoreDb, q: &str, limit: usize, pins: &[String]) -> Result<Vec<Hit>> {
    let Some(fq) = fts_query(q) else {
        return Ok(vec![]);
    };
    let conn = db.conn();
    let mut hits: Vec<Hit> = Vec::new();
    let mut seen = HashSet::new();
    let mut titles = HashSet::new();

    // 1. exact slug match (instant, via primary key): the query's own slug,
    // else a redirect or singular form of it
    let mut exact = None;
    for pin in pins {
        exact = conn
            .query_row(
                "SELECT slug, title, source, domains, substr(body, 1, 240) FROM articles WHERE slug = ?1",
                params![pin],
                |r| {
                    Ok(Hit {
                        slug: r.get(0)?,
                        title: r.get(1)?,
                        source: r.get(2)?,
                        domains: parse_domains(&r.get::<_, String>(3)?),
                        snippet: r.get::<_, String>(4)? + "…",
                    })
                },
            )
            .optional()?;
        if exact.is_some() {
            break;
        }
    }
    if let Some(h) = exact {
        seen.insert(h.slug.clone());
        titles.insert(h.title.to_lowercase());
        hits.push(h);
    }

    // 2. title matches, then 3. body matches. Title postings are small,
    // so ranking them is fast; body ranking on common words can take seconds.
    let sql = "SELECT a.slug, a.title, a.source, a.domains,
                      snippet(articles_fts, 1, char(2), char(3), '…', 28)
               FROM articles_fts JOIN articles a ON a.rowid = articles_fts.rowid
               WHERE articles_fts MATCH ?1 AND rank MATCH 'bm25(8.0, 1.0)'
               ORDER BY rank LIMIT ?2";
    for (query, n) in [(format!("{{title}} : {fq}"), 10), (fq.clone(), limit)] {
        if hits.len() >= limit {
            break;
        }
        let mut stmt = conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params![query, n as i64])?;
        while let Some(r) = rows.next()? {
            let slug: String = r.get(0)?;
            let title: String = r.get(1)?;
            if !seen.insert(slug.clone()) || !titles.insert(title.to_lowercase()) {
                continue;
            }
            hits.push(Hit {
                slug,
                title,
                source: r.get(2)?,
                domains: parse_domains(&r.get::<_, String>(3)?),
                snippet: r.get(4)?,
            });
        }
    }
    hits.truncate(limit);
    fix_titles(db, &mut hits)?;
    Ok(hits)
}

/// Load display rows for rowids (vector hits), preserving order.
pub fn hits_by_rowid(db: &LoreDb, ids: &[u32]) -> Result<Vec<Hit>> {
    let mut stmt = db.conn().prepare_cached(
        "SELECT slug, title, source, domains, substr(body, 1, 260) FROM articles WHERE rowid = ?1",
    )?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let row = stmt
            .query_row(params![*id as i64], |r| {
                Ok(Hit {
                    slug: r.get(0)?,
                    title: r.get(1)?,
                    source: r.get(2)?,
                    domains: parse_domains(&r.get::<_, String>(3)?),
                    snippet: r.get::<_, String>(4)? + "…",
                })
            })
            .optional()?;
        out.extend(row);
    }
    fix_titles(db, &mut out)?;
    Ok(out)
}

/// Reciprocal rank fusion (k = 60) of FTS and vector hits, no priors.
/// `pinned` (the exact-slug hit) stays first; the FTS row wins for duplicates
/// (it has highlighted snippets); results are deduped by lowercase title.
pub fn fuse(fts: Vec<Hit>, vec_hits: Vec<Hit>, pinned: Option<&str>, limit: usize) -> Vec<Hit> {
    fuse_ranked(&Ranker::plain(), fts, vec_hits, pinned, limit)
}

/// [`fuse`], with each fused score scaled by the [`Ranker`]'s priors.
pub fn fuse_ranked(r: &Ranker, fts: Vec<Hit>, vec_hits: Vec<Hit>, pinned: Option<&str>, limit: usize) -> Vec<Hit> {
    const K: f32 = 60.0;
    let mut score: HashMap<String, f32> = HashMap::new();
    let mut rows: HashMap<String, Hit> = HashMap::new();
    for list in [fts, vec_hits] {
        for (rank, h) in list.into_iter().enumerate() {
            *score.entry(h.slug.clone()).or_default() += 1.0 / (K + rank as f32 + 1.0);
            rows.entry(h.slug.clone()).or_insert(h);
        }
    }
    let scored: Vec<(Hit, f32)> = score
        .into_iter()
        .filter_map(|(slug, s)| rows.remove(&slug).map(|h| (h, s)))
        .collect();
    let mut titles = HashSet::new();
    r.order(scored, pinned)
        .into_iter()
        .filter(|h| titles.insert(h.title.to_lowercase()))
        .take(limit)
        .collect()
}

fn links(db: &LoreDb, slug: &str, skip: &[&str]) -> Result<Related> {
    let conn = db.conn();
    let mut stmt = conn.prepare_cached(
        "SELECT CASE WHEN l.src_slug = ?1 THEN l.dst_slug ELSE l.src_slug END AS other,
                COALESCE(a.title, '')
         FROM article_links l
         LEFT JOIN articles a ON a.slug = (CASE WHEN l.src_slug = ?1 THEN l.dst_slug ELSE l.src_slug END)
         WHERE l.src_slug = ?1 OR l.dst_slug = ?1
         LIMIT 200",
    )?;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut rows = stmt.query(params![slug])?;
    while let Some(r) = rows.next()? {
        let other: String = r.get(0)?;
        if skip.contains(&other.as_str()) || !seen.insert(other.clone()) {
            continue;
        }
        let title: String = r.get(1)?;
        let title = readable_title(db, &other, title)?;
        items.push((other, title));
    }
    let total = items.len();
    items.truncate(RELATED);
    Ok(Related { items, total })
}

fn random_slug(db: &LoreDb, max: u64) -> Result<Option<String>> {
    // Random rowid probe instead of ORDER BY RANDOM() over 10M rows.
    let mut fallback = None;
    for _ in 0..12 {
        let n = (rand_u64() % max.max(1)) as i64 + 1;
        let row: Option<(String, i64)> = db
            .conn()
            .query_row(
                "SELECT slug, length(body) FROM articles WHERE rowid >= ?1 LIMIT 1",
                params![n],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((slug, len)) = row {
            if len > 1500 {
                return Ok(Some(slug));
            }
            fallback.get_or_insert(slug);
        }
    }
    Ok(fallback)
}

fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish()
}

pub mod atlas;

#[cfg(test)]
mod tests;
