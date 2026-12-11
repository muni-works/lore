//! Wikidata JSON dump → `wikidata.db`, a separate structured-fact layer.
//!
//! Streaming and memory-bounded: one reader thread hands batches of raw lines
//! through a bounded channel to a small parse pool; parsed entities go through a
//! second bounded channel to a single writer that commits in batches. Parsing
//! keeps English only and a whitelist of typed claims (`PROPS`), so a line never
//! materialises the full multilingual entity.
//!
//! Schema (built into `<out>.tmp`, indexed after the load, then renamed):
//! - `entities(qid INTEGER PRIMARY KEY, label, description, enwiki)` — Q items
//!   with an English label or an enwiki sitelink (claim values render by label)
//! - `props(pid INTEGER PRIMARY KEY, label)` — property labels
//! - `aliases(qid, alias)` — English aliases
//! - `claims(qid, pid, ord, kind, item, text, num, num2, unit, precision)` —
//!   kind ∈ item|time|quantity|coord|string; deprecated rank skipped, preferred
//!   rank wins when present, at most `MAX_PER_PROP` values per property
//!
//! [`join`] then writes `article_qid(slug, qid)` from a read-only pass over
//! lore.db's Wikipedia titles, re-runnable without re-parsing the dump.

use anyhow::Result;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::io::BufRead;
use std::path::Path;
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Properties kept, with a short display order hint (lower first).
pub const PROPS: &[(u32, &str)] = &[
    (31, "instance of"),
    (279, "subclass of"),
    (21, "sex or gender"),
    (569, "date of birth"),
    (19, "place of birth"),
    (570, "date of death"),
    (20, "place of death"),
    (27, "country of citizenship"),
    (106, "occupation"),
    (69, "educated at"),
    (108, "employer"),
    (166, "award received"),
    (50, "author"),
    (57, "director"),
    (170, "creator"),
    (112, "founded by"),
    (571, "inception"),
    (576, "dissolved"),
    (577, "publication date"),
    (575, "time of discovery"),
    (61, "discoverer or inventor"),
    (136, "genre"),
    (495, "country of origin"),
    (17, "country"),
    (131, "located in"),
    (30, "continent"),
    (36, "capital"),
    (1376, "capital of"),
    (35, "head of state"),
    (6, "head of government"),
    (37, "official language"),
    (38, "currency"),
    (159, "headquarters"),
    (452, "industry"),
    (1128, "employees"),
    (1082, "population"),
    (2046, "area"),
    (2044, "elevation"),
    (2048, "height"),
    (2067, "mass"),
    (2131, "nominal GDP"),
    (625, "coordinates"),
    (274, "chemical formula"),
    (1086, "atomic number"),
    (2101, "melting point"),
    (2102, "boiling point"),
    (225, "taxon name"),
    (105, "taxon rank"),
    (171, "parent taxon"),
    (141, "IUCN status"),
    (856, "official website"),
    (18, "image"),
];

pub const MAX_PER_PROP: usize = 8;
const LINES_PER_BATCH: usize = 256;
const COMMIT_EVERY: u64 = 50_000;

fn prop_set() -> [bool; 4096] {
    let mut s = [false; 4096];
    for (p, _) in PROPS {
        s[*p as usize] = true;
    }
    s
}

/// Current and peak resident set, in MiB, from /proc/self/status.
pub fn rss_mib() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let get = |k: &str| {
        s.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            / 1024
    };
    (get("VmRSS:"), get("VmHWM:"))
}

// ---------- typed, filtering deserialisation ----------

#[derive(Deserialize)]
struct LangValue {
    value: String,
}

/// A `{lang: X}` map deserialised keeping only `en`.
struct En<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for En<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = En<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a language map")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                // Empty maps are serialised as [] in the dump.
                while a.next_element::<IgnoredAny>()?.is_some() {}
                Ok(En(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                let mut out = None;
                while let Some(k) = m.next_key::<std::borrow::Cow<'de, str>>()? {
                    if k == "en" {
                        out = Some(m.next_value::<T>()?);
                    } else {
                        m.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(En(out))
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

impl<T> Default for En<T> {
    fn default() -> Self {
        En(None)
    }
}

#[derive(Deserialize)]
struct SiteLink {
    title: String,
}

#[derive(Deserialize)]
struct Snak {
    snaktype: String,
    datavalue: Option<DataValue>,
}

#[derive(Deserialize)]
struct DataValue {
    #[serde(rename = "type")]
    ty: String,
    value: serde_json::Value,
}

#[derive(Deserialize)]
struct Statement {
    mainsnak: Snak,
    #[serde(default)]
    rank: String,
}

/// `claims` keeping only whitelisted property ids.
#[derive(Default)]
struct Claims(Vec<(u32, Vec<Statement>)>);

impl<'de> Deserialize<'de> for Claims {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Claims;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("claims")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<Claims, A::Error> {
                while a.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Claims::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Claims, A::Error> {
                thread_local!(static SET: [bool; 4096] = prop_set());
                let mut out = Vec::new();
                while let Some(k) = m.next_key::<std::borrow::Cow<'de, str>>()? {
                    let pid = k.strip_prefix('P').and_then(|n| n.parse::<u32>().ok());
                    match pid {
                        Some(p) if (p as usize) < 4096 && SET.with(|s| s[p as usize]) => {
                            out.push((p, m.next_value::<Vec<Statement>>()?));
                        }
                        _ => {
                            m.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(Claims(out))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Deserialize)]
struct RawEntity {
    #[serde(rename = "type")]
    ty: String,
    id: String,
    #[serde(default)]
    labels: En<LangValue>,
    #[serde(default)]
    descriptions: En<LangValue>,
    #[serde(default)]
    aliases: En<Vec<LangValue>>,
    #[serde(default)]
    claims: Claims,
    #[serde(default)]
    sitelinks: EnwikiOnly,
}

/// `sitelinks` keeping only enwiki.
#[derive(Default)]
struct EnwikiOnly(Option<String>);

impl<'de> Deserialize<'de> for EnwikiOnly {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = EnwikiOnly;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("sitelinks")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<EnwikiOnly, A::Error> {
                while a.next_element::<IgnoredAny>()?.is_some() {}
                Ok(EnwikiOnly(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<EnwikiOnly, A::Error> {
                let mut out = None;
                while let Some(k) = m.next_key::<std::borrow::Cow<'de, str>>()? {
                    if k == "enwiki" {
                        out = Some(m.next_value::<SiteLink>()?.title);
                    } else {
                        m.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(EnwikiOnly(out))
            }
        }
        d.deserialize_any(V)
    }
}

// ---------- normalised output ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Item(u64),
    Time { time: String, precision: i64 },
    Quantity { amount: f64, unit: Option<u64> },
    Coord { lat: f64, lon: f64 },
    Str(String),
}

#[derive(Debug)]
pub struct Entity {
    pub is_prop: bool,
    pub id: u64,
    pub label: Option<String>,
    pub description: Option<String>,
    pub aliases: Vec<String>,
    pub enwiki: Option<String>,
    pub claims: Vec<(u32, Vec<Value>)>,
}

fn entity_num(v: &serde_json::Value) -> Option<u64> {
    v.get("numeric-id").and_then(|n| n.as_u64()).or_else(|| {
        v.get("id")?.as_str()?.strip_prefix('Q')?.parse().ok()
    })
}

fn to_value(dv: &DataValue) -> Option<Value> {
    let v = &dv.value;
    match dv.ty.as_str() {
        "wikibase-entityid" => {
            if v.get("entity-type").and_then(|t| t.as_str()).is_some_and(|t| t != "item") {
                return None;
            }
            entity_num(v).map(Value::Item)
        }
        "time" => Some(Value::Time {
            time: v.get("time")?.as_str()?.to_string(),
            precision: v.get("precision").and_then(|p| p.as_i64()).unwrap_or(11),
        }),
        "quantity" => {
            let amount = v.get("amount")?.as_str()?.trim_start_matches('+').parse().ok()?;
            let unit = v
                .get("unit")
                .and_then(|u| u.as_str())
                .and_then(|u| u.rsplit('/').next())
                .and_then(|u| u.strip_prefix('Q'))
                .and_then(|u| u.parse().ok());
            Some(Value::Quantity { amount, unit })
        }
        "globecoordinate" => Some(Value::Coord {
            lat: v.get("latitude")?.as_f64()?,
            lon: v.get("longitude")?.as_f64()?,
        }),
        "string" => Some(Value::Str(v.as_str()?.to_string())),
        "monolingualtext" => Some(Value::Str(v.get("text")?.as_str()?.to_string())),
        _ => None,
    }
}

/// Parse one dump line (`{...},` or `[` / `]`). Ok(None) for lines to skip.
pub fn parse_line(line: &str) -> Result<Option<Entity>> {
    let line = line.trim_end().trim_end_matches(',');
    if line.len() < 2 || !line.starts_with('{') {
        return Ok(None);
    }
    let raw: RawEntity = serde_json::from_str(line)?;
    let (is_prop, id) = match raw.ty.as_str() {
        "item" => (false, raw.id.strip_prefix('Q').and_then(|n| n.parse().ok())),
        "property" => (true, raw.id.strip_prefix('P').and_then(|n| n.parse().ok())),
        _ => return Ok(None),
    };
    let Some(id) = id else { return Ok(None) };
    let label = raw.labels.0.map(|l| l.value);
    let enwiki = raw.sitelinks.0;
    if !is_prop && label.is_none() && enwiki.is_none() {
        return Ok(None);
    }
    let mut claims = Vec::new();
    if !is_prop {
        for (pid, stmts) in raw.claims.0 {
            let any_pref = stmts.iter().any(|s| s.rank == "preferred");
            let vals: Vec<Value> = stmts
                .iter()
                .filter(|s| s.rank != "deprecated" && (!any_pref || s.rank == "preferred"))
                .filter(|s| s.mainsnak.snaktype == "value")
                .filter_map(|s| s.mainsnak.datavalue.as_ref().and_then(to_value))
                .take(MAX_PER_PROP)
                .collect();
            if !vals.is_empty() {
                claims.push((pid, vals));
            }
        }
    }
    Ok(Some(Entity {
        is_prop,
        id,
        label,
        description: raw.descriptions.0.map(|d| d.value),
        aliases: raw.aliases.0.unwrap_or_default().into_iter().map(|a| a.value).collect(),
        enwiki,
        claims,
    }))
}

// ---------- build ----------

#[derive(Debug, Default)]
pub struct BuildStats {
    pub lines: u64,
    pub items: u64,
    pub props: u64,
    pub enwiki: u64,
    pub claims: u64,
    pub errors: u64,
    pub peak_rss_mib: u64,
}

const SCHEMA: &str = "
    PRAGMA journal_mode = OFF;
    PRAGMA synchronous = OFF;
    PRAGMA cache_size = -262144;
    CREATE TABLE entities (qid INTEGER PRIMARY KEY, label TEXT, description TEXT, enwiki TEXT);
    CREATE TABLE props (pid INTEGER PRIMARY KEY, label TEXT, description TEXT);
    CREATE TABLE aliases (qid INTEGER NOT NULL, alias TEXT NOT NULL);
    CREATE TABLE claims (qid INTEGER NOT NULL, pid INTEGER NOT NULL, ord INTEGER NOT NULL,
                         kind TEXT NOT NULL, item INTEGER, text TEXT, num REAL, num2 REAL,
                         unit INTEGER, precision INTEGER);
    CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT);
";

const INDEXES: &str = "
    CREATE INDEX idx_claims_qid ON claims(qid, pid, ord);
    CREATE INDEX idx_claims_item ON claims(pid, item) WHERE item IS NOT NULL;
    CREATE INDEX idx_aliases_qid ON aliases(qid);
    CREATE INDEX idx_entities_enwiki ON entities(enwiki) WHERE enwiki IS NOT NULL;
";

/// Stream `reader` (decompressed dump lines) into `out` via `<out>.tmp`.
/// `limit` stops early and leaves the result at `<out>.tmp`.
pub fn build(reader: Box<dyn BufRead + Send>, out: &Path, workers: usize, limit: Option<u64>) -> Result<BuildStats> {
    let tmp = out.with_extension("db.tmp");
    let _ = std::fs::remove_file(&tmp);
    let conn = rusqlite::Connection::open(&tmp)?;
    conn.execute_batch(SCHEMA)?;

    let (line_tx, line_rx) = sync_channel::<Vec<String>>(workers * 4);
    let (ent_tx, ent_rx) = sync_channel::<(Vec<Entity>, u64)>(workers * 4);
    let line_rx: Arc<Mutex<Receiver<Vec<String>>>> = Arc::new(Mutex::new(line_rx));

    let reader_h = std::thread::spawn(move || -> Result<u64> {
        let mut n = 0u64;
        let mut batch = Vec::with_capacity(LINES_PER_BATCH);
        for line in reader.lines() {
            batch.push(line?);
            n += 1;
            if batch.len() == LINES_PER_BATCH {
                if line_tx.send(std::mem::replace(&mut batch, Vec::with_capacity(LINES_PER_BATCH))).is_err() {
                    break;
                }
            }
            if limit.is_some_and(|l| n >= l) {
                break;
            }
        }
        if !batch.is_empty() {
            let _ = line_tx.send(batch);
        }
        Ok(n)
    });

    let mut worker_hs = Vec::new();
    for _ in 0..workers {
        let rx = line_rx.clone();
        let tx = ent_tx.clone();
        worker_hs.push(std::thread::spawn(move || {
            loop {
                let batch = match rx.lock().unwrap().recv() {
                    Ok(b) => b,
                    Err(_) => break,
                };
                let mut ents = Vec::with_capacity(batch.len());
                let mut errs = 0u64;
                for l in &batch {
                    match parse_line(l) {
                        Ok(Some(e)) => ents.push(e),
                        Ok(None) => {}
                        Err(e) => {
                            errs += 1;
                            if errs <= 3 {
                                tracing::warn!("parse error: {e}");
                            }
                        }
                    }
                }
                if tx.send((ents, errs)).is_err() {
                    break;
                }
            }
        }));
    }
    drop(ent_tx);

    let mut st = BuildStats::default();
    let t0 = Instant::now();
    let mut last_log = Instant::now();
    let mut since_commit = 0u64;
    conn.execute_batch("BEGIN")?;
    {
        let mut ins_e = conn.prepare("INSERT OR REPLACE INTO entities VALUES (?1, ?2, ?3, ?4)")?;
        let mut ins_p = conn.prepare("INSERT OR REPLACE INTO props VALUES (?1, ?2, ?3)")?;
        let mut ins_a = conn.prepare("INSERT INTO aliases VALUES (?1, ?2)")?;
        let mut ins_c = conn.prepare("INSERT INTO claims VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)")?;
        for (ents, errs) in ent_rx {
            st.errors += errs;
            for e in ents {
                if e.is_prop {
                    ins_p.execute(rusqlite::params![e.id, e.label, e.description])?;
                    st.props += 1;
                    continue;
                }
                let q = e.id as i64;
                ins_e.execute(rusqlite::params![q, e.label, e.description, e.enwiki])?;
                st.items += 1;
                if e.enwiki.is_some() {
                    st.enwiki += 1;
                }
                for a in &e.aliases {
                    ins_a.execute(rusqlite::params![q, a])?;
                }
                for (pid, vals) in &e.claims {
                    for (ord, v) in vals.iter().enumerate() {
                        let (kind, item, text, num, num2, unit, prec): (&str, Option<i64>, Option<&str>, Option<f64>, Option<f64>, Option<i64>, Option<i64>) = match v {
                            Value::Item(i) => ("item", Some(*i as i64), None, None, None, None, None),
                            Value::Time { time, precision } => ("time", None, Some(time), None, None, None, Some(*precision)),
                            Value::Quantity { amount, unit } => ("quantity", None, None, Some(*amount), None, unit.map(|u| u as i64), None),
                            Value::Coord { lat, lon } => ("coord", None, None, Some(*lat), Some(*lon), None, None),
                            Value::Str(s) => ("string", None, Some(s), None, None, None, None),
                        };
                        ins_c.execute(rusqlite::params![q, pid, ord as i64, kind, item, text, num, num2, unit, prec])?;
                        st.claims += 1;
                    }
                }
                since_commit += 1;
                if since_commit >= COMMIT_EVERY {
                    conn.execute_batch("COMMIT; BEGIN")?;
                    since_commit = 0;
                }
            }
            if last_log.elapsed().as_secs() >= 30 {
                last_log = Instant::now();
                let (rss, hwm) = rss_mib();
                let secs = t0.elapsed().as_secs_f64();
                tracing::info!(
                    "wikidata: {} items ({} enwiki), {} claims, {:.0}/s, rss {rss} MiB (peak {hwm})",
                    st.items, st.enwiki, st.claims, st.items as f64 / secs
                );
            }
        }
    }
    conn.execute_batch("COMMIT")?;
    st.lines = reader_h.join().map_err(|_| anyhow::anyhow!("reader panicked"))??;
    for h in worker_hs {
        let _ = h.join();
    }
    tracing::info!("wikidata: loaded in {:.0}s, indexing", t0.elapsed().as_secs_f64());
    conn.execute_batch(INDEXES)?;
    conn.execute_batch("CREATE TABLE kept_props (pid INTEGER PRIMARY KEY, ord INTEGER NOT NULL, label TEXT NOT NULL)")?;
    for (i, (pid, label)) in PROPS.iter().enumerate() {
        conn.execute("INSERT INTO kept_props VALUES (?1, ?2, ?3)", rusqlite::params![pid, i as i64, label])?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO meta VALUES ('built', ?1)",
        [chrono::Utc::now().to_rfc3339()],
    )?;
    drop(conn);
    st.peak_rss_mib = rss_mib().1;
    if limit.is_none() {
        std::fs::rename(&tmp, out)?;
    }
    Ok(st)
}

// ---------- join ----------

#[derive(Debug, Default)]
pub struct JoinStats {
    pub wiki_articles: u64,
    pub sitelinks: u64,
    pub matched: u64,
    pub matched_by_slug: u64,
    pub ambiguous: u64,
}

/// Write `article_qid(slug PRIMARY KEY, qid)` into `wikidata` from enwiki
/// sitelinks against lore.db's Wikipedia titles (opened read-only). Exact title
/// first, then `make_slug(title)`; when several QIDs land on one slug, the
/// exact-title match wins, then the lowest QID.
pub fn join(lore_db: &str, wikidata: &Path) -> Result<JoinStats> {
    let titles = crate::wikilinks::load_titles(lore_db)?;
    let slugs: std::collections::HashSet<&str> = titles.values().map(|s| s.as_str()).collect();
    let mut st = JoinStats { wiki_articles: slugs.len() as u64, ..Default::default() };
    let conn = rusqlite::Connection::open(wikidata)?;
    conn.execute_batch(
        "DROP TABLE IF EXISTS article_qid;
         CREATE TABLE article_qid (slug TEXT PRIMARY KEY, qid INTEGER NOT NULL, exact INTEGER NOT NULL) WITHOUT ROWID;",
    )?;
    // slug -> (exact, qid)
    let mut best: HashMap<String, (bool, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT qid, enwiki FROM entities WHERE enwiki IS NOT NULL")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let qid: i64 = r.get(0)?;
            let t: String = r.get(1)?;
            st.sitelinks += 1;
            let (slug, exact) = match titles.get(&t) {
                Some(s) => (s.clone(), true),
                None => {
                    let s = crate::clean::make_slug(&t, 80);
                    if !slugs.contains(s.as_str()) {
                        continue;
                    }
                    (s, false)
                }
            };
            match best.get_mut(&slug) {
                None => {
                    best.insert(slug, (exact, qid));
                }
                Some(cur) => {
                    st.ambiguous += 1;
                    if (exact, -qid) > (cur.0, -cur.1) {
                        *cur = (exact, qid);
                    }
                }
            }
        }
    }
    conn.execute_batch("BEGIN")?;
    {
        let mut ins = conn.prepare("INSERT INTO article_qid VALUES (?1, ?2, ?3)")?;
        for (slug, (exact, qid)) in &best {
            ins.execute(rusqlite::params![slug, qid, *exact as i64])?;
            st.matched += 1;
            if !exact {
                st.matched_by_slug += 1;
            }
        }
    }
    conn.execute_batch("COMMIT; CREATE INDEX IF NOT EXISTS idx_article_qid_qid ON article_qid(qid);")?;
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = r#"{"type":"item","id":"Q42","labels":{"fr":{"language":"fr","value":"Douglas"},"en":{"language":"en","value":"Douglas Adams"}},"descriptions":{"en":{"language":"en","value":"English writer"}},"aliases":{"en":[{"language":"en","value":"DNA"}],"de":[]},"claims":{"P31":[{"mainsnak":{"snaktype":"value","property":"P31","datavalue":{"value":{"entity-type":"item","numeric-id":5,"id":"Q5"},"type":"wikibase-entityid"}},"rank":"normal"}],"P569":[{"mainsnak":{"snaktype":"value","property":"P569","datavalue":{"value":{"time":"+1952-03-11T00:00:00Z","precision":11},"type":"time"}},"rank":"normal"}],"P1082":[{"mainsnak":{"snaktype":"value","datavalue":{"value":{"amount":"+100","unit":"1"},"type":"quantity"}},"rank":"normal"},{"mainsnak":{"snaktype":"value","datavalue":{"value":{"amount":"+200","unit":"1"},"type":"quantity"}},"rank":"preferred"},{"mainsnak":{"snaktype":"value","datavalue":{"value":{"amount":"+1","unit":"1"},"type":"quantity"}},"rank":"deprecated"}],"P9999":[{"mainsnak":{"snaktype":"value"},"rank":"normal"}]},"sitelinks":{"dewiki":{"site":"dewiki","title":"X"},"enwiki":{"site":"enwiki","title":"Douglas Adams","badges":[]}}},"#;

    #[test]
    fn parses_english_and_whitelist() {
        let e = parse_line(LINE).unwrap().unwrap();
        assert_eq!(e.id, 42);
        assert_eq!(e.label.as_deref(), Some("Douglas Adams"));
        assert_eq!(e.description.as_deref(), Some("English writer"));
        assert_eq!(e.aliases, vec!["DNA".to_string()]);
        assert_eq!(e.enwiki.as_deref(), Some("Douglas Adams"));
        let get = |p| e.claims.iter().find(|(q, _)| *q == p).map(|(_, v)| v.clone());
        assert_eq!(get(31), Some(vec![Value::Item(5)]));
        assert!(matches!(get(569).unwrap()[0], Value::Time { precision: 11, .. }));
        assert_eq!(get(1082), Some(vec![Value::Quantity { amount: 200.0, unit: None }]));
        assert_eq!(get(9999), None);
    }

    #[test]
    fn skips_brackets_and_empty_maps() {
        assert!(parse_line("[").unwrap().is_none());
        let e = parse_line(r#"{"type":"item","id":"Q1","labels":{"en":{"value":"x"}},"descriptions":[],"aliases":[],"claims":[],"sitelinks":[]}"#)
            .unwrap()
            .unwrap();
        assert!(e.claims.is_empty() && e.enwiki.is_none());
    }
}
