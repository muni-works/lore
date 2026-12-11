//! Structured facts from `wikidata.db` (`lore wikidata-build` + `wikidata-join`).
//!
//! An article's QID comes from `article_qid`; its claims render with labels from
//! `entities` / `props`, item values link to a lore article when one carries
//! that QID. Missing db or tables: no facts, never an error.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// `LORE_WIKIDATA_DB`, else `wikidata.db` next to lore.db.
pub fn wikidata_db_path(db_path: &str) -> PathBuf {
    if let Ok(p) = std::env::var("LORE_WIKIDATA_DB") {
        return PathBuf::from(p);
    }
    Path::new(db_path).with_file_name("wikidata.db")
}

#[derive(Debug, Clone, Serialize)]
pub struct FactValue {
    /// Display text ("11 March 1952", "Cambridge", "8,336,817").
    pub text: String,
    /// Q-number for item values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qid: Option<String>,
    /// Lore article for item values that have one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Raw value: ISO time, number, "lat,lon", or string.
    pub raw: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Fact {
    pub pid: String,
    pub property: String,
    pub values: Vec<FactValue>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Facts {
    pub qid: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub aliases: Vec<String>,
    pub enwiki: Option<String>,
    pub facts: Vec<Fact>,
}

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December",
];

/// Wikidata time (`+1952-03-11T00:00:00Z`) at its precision (9 year, 10 month, 11 day).
pub fn format_time(t: &str, precision: i64) -> String {
    let bce = t.starts_with('-');
    let body = t.trim_start_matches(['+', '-']);
    let mut it = body.split(['-', 'T']);
    let y: i64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let m: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let d: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let era = if bce { " BCE" } else { "" };
    match precision {
        11.. if m > 0 && d > 0 => format!("{d} {} {y}{era}", MONTHS[m - 1]),
        10 if m > 0 => format!("{} {y}{era}", MONTHS[m - 1]),
        9 => format!("{y}{era}"),
        8 => format!("{}0s{era}", y / 10),
        7 => format!("{} century{era}", ordinal((y - 1) / 100 + 1)),
        6 => format!("{} millennium{era}", ordinal((y - 1) / 1000 + 1)),
        _ if y >= 1_000_000 => format!("{:.1} million years{}", y as f64 / 1e6, if bce { " ago" } else { "" }),
        _ => format!("{y}{era}"),
    }
}

fn ordinal(n: i64) -> String {
    let suf = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suf}")
}

/// `8336817` -> "8,336,817"; non-integers keep up to 4 significant decimals.
pub fn format_num(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        let s = format!("{}", x.abs() as u64);
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        if x < 0.0 { format!("-{out}") } else { out }
    } else {
        let s = format!("{x:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn label(c: &Connection, qid: i64) -> Option<String> {
    c.prepare_cached("SELECT label FROM entities WHERE qid = ?1")
        .and_then(|mut s| s.query_row(params![qid], |r| r.get::<_, Option<String>>(0)).optional())
        .ok()
        .flatten()
        .flatten()
}

/// Facts for the article `slug`, from an open wikidata.db. None when the article has no QID.
pub fn facts(c: &Connection, slug: &str) -> rusqlite::Result<Option<Facts>> {
    let Some(qid): Option<i64> = c
        .prepare_cached("SELECT qid FROM article_qid WHERE slug = ?1")?
        .query_row(params![slug], |r| r.get(0))
        .optional()?
    else {
        return Ok(None);
    };
    facts_for_qid(c, qid)
}

pub fn facts_for_qid(c: &Connection, qid: i64) -> rusqlite::Result<Option<Facts>> {
    let Some((lab, desc, enwiki)) = c
        .prepare_cached("SELECT label, description, enwiki FROM entities WHERE qid = ?1")?
        .query_row(params![qid], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
        })
        .optional()?
    else {
        return Ok(None);
    };
    let aliases = c
        .prepare_cached("SELECT alias FROM aliases WHERE qid = ?1 LIMIT 10")?
        .query_map(params![qid], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let mut stmt = c.prepare_cached(
        "SELECT c.pid, COALESCE(k.label, p.label, 'P' || c.pid), c.kind, c.item, c.text, c.num, c.num2, c.unit, c.precision
         FROM claims c LEFT JOIN kept_props k ON k.pid = c.pid LEFT JOIN props p ON p.pid = c.pid
         WHERE c.qid = ?1 ORDER BY COALESCE(k.ord, 1000), c.pid, c.ord",
    )?;
    let rows = stmt
        .query_map(params![qid], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, Option<f64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out: Vec<Fact> = Vec::new();
    for (pid, prop, kind, item, text, num, num2, unit, prec) in rows {
        let v = match kind.as_str() {
            "item" => {
                let Some(q) = item else { continue };
                if q == qid {
                    continue; // "country: Belgium" on Belgium says nothing
                }
                let Some(t) = label(c, q) else { continue };
                let slug = c
                    .prepare_cached("SELECT slug FROM article_qid WHERE qid = ?1 LIMIT 1")?
                    .query_row(params![q], |r| r.get::<_, String>(0))
                    .optional()?;
                FactValue { text: t, qid: Some(format!("Q{q}")), slug, raw: format!("Q{q}") }
            }
            "time" => {
                let t = text.unwrap_or_default();
                FactValue { text: format_time(&t, prec.unwrap_or(11)), qid: None, slug: None, raw: t }
            }
            "quantity" => {
                let n = num.unwrap_or(0.0);
                let u = unit.and_then(|u| label(c, u)).map(|l| format!(" {l}")).unwrap_or_default();
                FactValue { text: format!("{}{u}", format_num(n)), qid: None, slug: None, raw: n.to_string() }
            }
            "coord" => {
                let (la, lo) = (num.unwrap_or(0.0), num2.unwrap_or(0.0));
                FactValue {
                    text: format!(
                        "{:.4}°{} {:.4}°{}",
                        la.abs(),
                        if la >= 0.0 { "N" } else { "S" },
                        lo.abs(),
                        if lo >= 0.0 { "E" } else { "W" }
                    ),
                    qid: None,
                    slug: None,
                    raw: format!("{la},{lo}"),
                }
            }
            _ => {
                let t = text.unwrap_or_default();
                FactValue { text: t.clone(), qid: None, slug: None, raw: t }
            }
        };
        let pid_s = format!("P{pid}");
        match out.last_mut() {
            Some(f) if f.pid == pid_s => f.values.push(v),
            _ => out.push(Fact { pid: pid_s, property: prop, values: vec![v] }),
        }
    }
    Ok(Some(Facts {
        qid: format!("Q{qid}"),
        label: lab,
        description: desc,
        aliases,
        enwiki,
        facts: out,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_numbers() {
        assert_eq!(format_time("+1952-03-11T00:00:00Z", 11), "11 March 1952");
        assert_eq!(format_time("+1952-03-00T00:00:00Z", 10), "March 1952");
        assert_eq!(format_time("+1952-00-00T00:00:00Z", 9), "1952");
        assert_eq!(format_time("-0044-03-15T00:00:00Z", 11), "15 March 44 BCE");
        assert_eq!(format_time("+1801-00-00T00:00:00Z", 7), "19th century");
        assert_eq!(format_num(8336817.0), "8,336,817");
        assert_eq!(format_num(-12.5), "-12.5");
    }

    #[test]
    fn facts_roundtrip() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE entities (qid INTEGER PRIMARY KEY, label TEXT, description TEXT, enwiki TEXT);
             CREATE TABLE props (pid INTEGER PRIMARY KEY, label TEXT, description TEXT);
             CREATE TABLE kept_props (pid INTEGER PRIMARY KEY, ord INTEGER, label TEXT);
             CREATE TABLE aliases (qid INTEGER, alias TEXT);
             CREATE TABLE claims (qid INTEGER, pid INTEGER, ord INTEGER, kind TEXT, item INTEGER, text TEXT, num REAL, num2 REAL, unit INTEGER, precision INTEGER);
             CREATE TABLE article_qid (slug TEXT PRIMARY KEY, qid INTEGER, exact INTEGER);
             INSERT INTO entities VALUES (42, 'Douglas Adams', 'English writer', 'Douglas Adams'), (5, 'human', NULL, 'Human');
             INSERT INTO kept_props VALUES (31, 0, 'instance of'), (569, 3, 'date of birth');
             INSERT INTO claims VALUES (42, 569, 0, 'time', NULL, '+1952-03-11T00:00:00Z', NULL, NULL, NULL, 11),
                                       (42, 31, 0, 'item', 5, NULL, NULL, NULL, NULL, NULL);
             INSERT INTO article_qid VALUES ('douglas-adams', 42, 1), ('human', 5, 1);",
        )
        .unwrap();
        let f = facts(&c, "douglas-adams").unwrap().unwrap();
        assert_eq!(f.qid, "Q42");
        assert_eq!(f.facts[0].property, "instance of");
        assert_eq!(f.facts[0].values[0].slug.as_deref(), Some("human"));
        assert_eq!(f.facts[1].values[0].text, "11 March 1952");
        assert!(facts(&c, "nope").unwrap().is_none());
    }
}
