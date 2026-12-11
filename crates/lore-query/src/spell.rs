//! "Did you mean": spelling correction for query words.
//!
//! `lore spell-build` writes spell.db with one table, `vocab(word, freq)`: the
//! words of article slugs, weighted by the summed in-degree (rank.db) of the
//! articles they name. Correction targets come from there; the server keeps it
//! in memory with trigram postings (~160k words).
//!
//! A query word is corrected only when it is rare in the corpus (in at most
//! [`MAX_DF`] documents) and a nearby vocab word (optimal string alignment 1, or
//! 2 for words of 8+ letters, found through shared trigrams) appears in [`RATIO`]x
//! as many. Document frequencies are counted at query time with a bounded FTS
//! scan (`LIMIT n`), well under a millisecond per term. Words under [`MIN_LEN`]
//! letters and anything with digits are left alone.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::params;

/// Least summed in-degree for a vocab word to be a correction target.
pub const MIN_FREQ: i64 = 100;
/// Least article in-degree for its slug words to count toward vocab.
pub const MIN_INDEG: i64 = 5;
/// A query word in more documents than this is a real word: never corrected.
pub const MAX_DF: i64 = 1000;
/// The correction must appear in this many times as many documents as the word...
pub const RATIO: i64 = 50;
/// ...counting the word as at least this many, so a near-unseen word still needs
/// a correction in 1000+ documents.
pub const DF_FLOOR: i64 = 20;
/// Shortest word that gets corrected.
pub const MIN_LEN: usize = 5;
/// Nearest candidates checked for document frequency, best first.
const MAX_CHECKS: usize = 8;

pub struct Speller {
    words: Vec<(String, i64)>, // word, freq
    grams: HashMap<[char; 3], Vec<u32>>,
}

fn trigrams(w: &str) -> Vec<[char; 3]> {
    let c: Vec<char> = std::iter::once('^').chain(w.chars()).chain(std::iter::once('$')).collect();
    let mut g: Vec<[char; 3]> = c.windows(3).map(|x| [x[0], x[1], x[2]]).collect();
    g.sort_unstable();
    g.dedup();
    g
}

/// Optimal-string-alignment distance (adjacent transpositions count 1).
pub fn osa(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let w = b.len() + 1;
    let mut d = vec![0usize; (a.len() + 1) * w];
    for i in 0..=a.len() {
        d[i * w] = i;
    }
    for j in 0..=b.len() {
        d[j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[(i - 1) * w + j] + 1).min(d[i * w + j - 1] + 1).min(d[(i - 1) * w + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[(i - 2) * w + j - 2] + 1);
            }
            d[i * w + j] = v;
        }
    }
    d[a.len() * w + b.len()]
}

impl Speller {
    /// Load spell.db's vocab into memory with trigram postings.
    pub fn open(path: &Path) -> Result<Self> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let c = rusqlite::Connection::open_with_flags(path, flags)?;
        let mut st = c.prepare("SELECT word, freq FROM vocab")?;
        let words = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Self::new(words))
    }

    pub fn new(words: Vec<(String, i64)>) -> Self {
        let mut grams: HashMap<[char; 3], Vec<u32>> = HashMap::new();
        for (i, (w, _)) in words.iter().enumerate() {
            for g in trigrams(w) {
                grams.entry(g).or_default().push(i as u32);
            }
        }
        Self { words, grams }
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Vocab words within edit reach of `w`, nearest then most linked first.
    fn candidates(&self, w: &str) -> Vec<(usize, i64, &str)> {
        let len = w.chars().count();
        let maxd = if len >= 8 { 2 } else { 1 };
        let g = trigrams(w);
        let mut shared: HashMap<u32, u32> = HashMap::new();
        for x in &g {
            for &i in self.grams.get(x).map(Vec::as_slice).unwrap_or(&[]) {
                *shared.entry(i).or_default() += 1;
            }
        }
        // one edit breaks at most 3 trigrams
        let need = g.len().saturating_sub(3 * maxd).max(1) as u32;
        let mut out: Vec<(usize, i64, &str)> = shared
            .into_iter()
            .filter(|&(_, k)| k >= need)
            .filter_map(|(i, _)| {
                let (c, freq) = &self.words[i as usize];
                if c.chars().count().abs_diff(len) > maxd {
                    return None;
                }
                let d = osa(w, c);
                (d > 0 && d <= maxd).then_some((d, *freq, c.as_str()))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(b.2)));
        out
    }

    /// The correction for one lowercase word, if it needs one. `df(term, cap)`
    /// counts documents containing `term`, stopping at `cap`.
    pub fn correct_word(&self, w: &str, df: &dyn Fn(&str, i64) -> i64) -> Option<String> {
        if w.chars().count() < MIN_LEN || !w.chars().all(char::is_alphabetic) {
            return None;
        }
        let cands = self.candidates(w);
        if cands.is_empty() {
            return None;
        }
        let dfw = df(w, MAX_DF + 1);
        if dfw > MAX_DF {
            return None;
        }
        let need = RATIO * dfw.max(DF_FLOOR);
        cands.into_iter().take(MAX_CHECKS).find(|c| df(c.2, need) >= need).map(|c| c.2.to_string())
    }

    /// The query with misspelled words corrected (lowercased words joined by
    /// spaces), or None when nothing changed.
    pub fn correct(&self, q: &str, df: &dyn Fn(&str, i64) -> i64) -> Option<String> {
        let words: Vec<String> =
            q.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
        let mut changed = false;
        let out: Vec<String> = words
            .into_iter()
            .map(|w| match self.correct_word(&w, df) {
                Some(c) => {
                    changed = true;
                    c
                }
                None => w,
            })
            .collect();
        changed.then(|| out.join(" "))
    }
}

/// Build spell.db at `out` from rank.db (read-only). Writes `<out>.tmp`,
/// renames when done.
pub fn build(rank_db: &str, out: &str) -> Result<()> {
    let t0 = std::time::Instant::now();
    let ro = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let rank = rusqlite::Connection::open_with_flags(rank_db, ro)?;
    let mut freq: HashMap<String, i64> = HashMap::new();
    {
        let mut st = rank.prepare("SELECT dst, n FROM indeg WHERE n >= ?1")?;
        let mut rows = st.query(params![MIN_INDEG])?;
        while let Some(r) = rows.next()? {
            let slug: String = r.get(0)?;
            let n: i64 = r.get(1)?;
            let mut ws: Vec<&str> =
                slug.split('-').filter(|w| w.len() >= 3 && w.chars().all(|c| c.is_ascii_alphabetic())).collect();
            ws.sort_unstable();
            ws.dedup();
            for w in ws {
                *freq.entry(w.to_string()).or_default() += n;
            }
        }
    }
    freq.retain(|_, n| *n >= MIN_FREQ);

    let tmp = format!("{out}.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut dst = rusqlite::Connection::open(&tmp)?;
    dst.execute_batch(
        "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
         CREATE TABLE vocab (word TEXT PRIMARY KEY, freq INTEGER NOT NULL) WITHOUT ROWID;",
    )?;
    let tx = dst.transaction()?;
    {
        let mut ins = tx.prepare("INSERT INTO vocab (word, freq) VALUES (?1, ?2)")?;
        for (w, n) in &freq {
            ins.execute(params![w, n])?;
        }
    }
    tx.commit()?;
    drop(dst);
    std::fs::rename(&tmp, out)?;
    eprintln!("wrote {} vocab words to {out} in {:.1}s", freq.len(), t0.elapsed().as_secs_f64());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speller() -> Speller {
        Speller::new(
            [("chemistry", 9000), ("shakespeare", 15000), ("euro", 3000), ("mitochondrial", 900)]
                .iter()
                .map(|(w, n)| (w.to_string(), *n))
                .collect(),
        )
    }

    fn df(term: &str, cap: i64) -> i64 {
        let n = match term {
            "chemistry" => 66995,
            "shakespeare" => 23561,
            "shakespear" => 346,
            "euro" => 29838,
            "neuro" => 2768,
            "mitochondrial" => 7236,
            "mitochondria" => 2840,
            "einstien" => 4,
            _ => 0,
        };
        n.min(cap)
    }

    #[test]
    fn osa_counts_transpositions_once() {
        assert_eq!(osa("einstien", "einstein"), 1);
        assert_eq!(osa("chemestry", "chemistry"), 1);
        assert_eq!(osa("abc", "abc"), 0);
    }

    #[test]
    fn corrects_rare_words_only() {
        let s = speller();
        assert_eq!(s.correct("Chemestry", &df).as_deref(), Some("chemistry"));
        assert_eq!(s.correct("shakespear", &df).as_deref(), Some("shakespeare"));
        // real words, common enough in the corpus, stay
        assert_eq!(s.correct("neuro pid controller", &df), None);
        assert_eq!(s.correct("mitochondria", &df), None);
        assert_eq!(s.correct("chemistry", &df), None);
    }
}
