//! Keyword-based domain classification for articles.

use rusqlite::params;
use tracing::{info, instrument};

/// Domain keyword map: (domain_name, keywords).
const DOMAIN_KEYWORDS: &[(&str, &[&str])] = &[
    (
        "mechanics",
        &[
            "stress", "strain", "beam", "truss", "stiffness", "deformation",
            "elasticity", "buckling",
        ],
    ),
    (
        "thermodynamics",
        &[
            "heat transfer", "thermal", "entropy", "enthalpy", "temperature",
            "conduction", "convection",
        ],
    ),
    (
        "electrical",
        &[
            "circuit", "voltage", "current", "resistor", "capacitor",
            "transistor", "semiconductor",
        ],
    ),
    (
        "fluids",
        &[
            "fluid", "reynolds", "turbulence", "viscosity", "navier-stokes",
            "flow rate", "boundary layer",
        ],
    ),
    (
        "materials",
        &[
            "alloy", "steel", "aluminum", "polymer", "composite", "fatigue",
            "fracture", "hardness",
        ],
    ),
    (
        "computer-science",
        &[
            "algorithm", "data structure", "complexity", "neural network",
            "machine learning",
        ],
    ),
    (
        "mathematics",
        &[
            "theorem", "proof", "integral", "differential", "linear algebra",
            "topology",
        ],
    ),
    (
        "physics",
        &[
            "quantum", "relativity", "electromagnetism", "particle",
            "wave function", "hamiltonian",
        ],
    ),
    (
        "controls",
        &[
            "feedback", "pid", "transfer function", "stability",
            "control system", "actuator",
        ],
    ),
    (
        "manufacturing",
        &[
            "cnc", "machining", "3d printing", "casting", "welding",
            "tolerance",
        ],
    ),
];

/// Classify text into engineering/STEM domains based on keyword matching.
///
/// Keywords match whole words only ("pid" doesn't fire on "rapid", "casting"
/// not on "broadcasting"), and a domain needs enough hits for the text's
/// length: one per ~800 words, and two distinct keywords once the text is
/// longer than a paragraph. A single passing mention of "temperature" in a
/// 15,000-word biography no longer tags it thermodynamics.
///
/// Returns all matching domain names. An article can belong to multiple domains.
pub fn classify_domains(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let words = lower.split_whitespace().count();
    let min_hits = (words / 800).max(1);
    let min_distinct = if words > 300 { 2 } else { 1 };
    let mut domains = Vec::new();

    for &(domain, keywords) in DOMAIN_KEYWORDS {
        let mut hits = 0usize;
        let mut distinct = 0usize;
        for kw in keywords.iter() {
            let n = count_word(&lower, kw);
            hits += n;
            distinct += (n > 0) as usize;
        }
        if hits >= min_hits && distinct >= min_distinct {
            domains.push(domain.to_string());
        }
    }

    domains
}

/// Occurrences of `kw` in `hay` bounded by non-alphanumerics on both sides.
/// A trailing plural "s" is allowed ("beams", "alloys").
fn count_word(hay: &str, kw: &str) -> usize {
    let b = hay.as_bytes();
    let mut n = 0;
    let mut from = 0;
    while let Some(p) = hay[from..].find(kw) {
        let start = from + p;
        let mut end = start + kw.len();
        let before_ok = start == 0 || !is_word_byte(b[start - 1]);
        if end < b.len() && b[end] == b's' {
            end += 1;
        }
        let after_ok = end >= b.len() || !is_word_byte(b[end]);
        if before_ok && after_ok {
            n += 1;
        }
        from = start + kw.len();
    }
    n
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c >= 0x80
}

/// Classify all articles where domains = '[]'. Returns count classified.
#[instrument(skip(db))]
pub fn classify_all(db: &lore_db::LoreDb) -> anyhow::Result<usize> {
    let conn = db.conn();
    let batch_size = 10_000;
    let mut total = 0usize;
    let mut last_rowid: i64 = 0;

    loop {
        let mut stmt = conn.prepare(
            "SELECT rowid, slug, body FROM articles
             WHERE domains = '[]' AND rowid > ?1
             ORDER BY rowid LIMIT ?2",
        )?;

        let mut rows_seen = 0usize;
        let mut to_update: Vec<(String, Vec<String>)> = Vec::new();
        let mut rows = stmt.query(params![last_rowid, batch_size as i64])?;
        while let Some(row) = rows.next()? {
            last_rowid = row.get(0)?;
            let slug: String = row.get(1)?;
            let body: String = row.get(2)?;
            rows_seen += 1;
            let domains = classify_domains(&body);
            if !domains.is_empty() {
                to_update.push((slug, domains));
            }
        }
        drop(rows);
        drop(stmt);

        if rows_seen == 0 {
            break;
        }

        if !to_update.is_empty() {
            conn.execute_batch("BEGIN")?;
            for (slug, domains) in &to_update {
                let json = serde_json::to_string(domains)?;
                conn.execute(
                    "UPDATE articles SET domains = ?1 WHERE slug = ?2",
                    params![json, slug],
                )?;
            }
            conn.execute_batch("COMMIT")?;
            total += to_update.len();
        }

        if total % 50_000 == 0 && total > 0 {
            info!(total, "classified articles so far");
        }
    }

    info!(total, "classified articles");
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lore_core::{Article, Source, Stage};

    #[test]
    fn identifies_mechanics_keywords() {
        let text = "The beam undergoes significant deformation under the applied stress, \
                    leading to buckling at the critical load.";
        let domains = classify_domains(text);
        assert!(
            domains.contains(&"mechanics".to_string()),
            "should detect mechanics, got {domains:?}"
        );
    }

    #[test]
    fn multiple_domains_for_cross_disciplinary() {
        let text = "This paper analyzes heat transfer in a fluid boundary layer \
                    using the Navier-Stokes equations. The thermal conductivity \
                    of the steel alloy affects the temperature distribution. \
                    A neural network was used to predict the flow rate.";
        let domains = classify_domains(text);
        assert!(
            domains.contains(&"thermodynamics".to_string()),
            "should detect thermodynamics, got {domains:?}"
        );
        assert!(
            domains.contains(&"fluids".to_string()),
            "should detect fluids, got {domains:?}"
        );
        assert!(
            domains.contains(&"materials".to_string()),
            "should detect materials, got {domains:?}"
        );
        assert!(
            domains.contains(&"computer-science".to_string()),
            "should detect computer-science, got {domains:?}"
        );
        assert!(
            domains.len() >= 4,
            "should match at least 4 domains, got {domains:?}"
        );
    }

    #[test]
    fn whole_words_only() {
        assert!(classify_domains("The rapid broadcasting of the news").is_empty());
        assert_eq!(classify_domains("A PID loop"), vec!["controls"]);
    }

    #[test]
    fn long_text_needs_density() {
        // A long non-technical text with scattered incidental keywords.
        let filler = "The emperor marched his army across the river and the people cheered. ".repeat(200);
        let text = format!("{filler} The temperature fell. Under great stress he wrote a proof. {filler}");
        assert!(classify_domains(&text).is_empty(), "got {:?}", classify_domains(&text));
        // A long technical text still classifies.
        let tech = "Heat transfer by conduction and convection depends on temperature and thermal conductivity. ".repeat(150);
        assert!(classify_domains(&tech).contains(&"thermodynamics".to_string()));
    }

    #[test]
    fn empty_for_unrelated_text() {
        let text = "The cat sat on the mat and looked out the window.";
        let domains = classify_domains(text);
        assert!(
            domains.is_empty(),
            "unrelated text should match no domains, got {domains:?}"
        );
    }

    #[test]
    fn classify_all_updates_db() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        let article = Article {
            slug: "beam-bending".into(),
            title: "Beam Bending".into(),
            body: "The stress in a beam under deformation causes strain in the truss.".into(),
            stage: Stage::Raw,
            source: Source::Arxiv,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: None,
            tokens: None,
            created_at: Utc::now(),
        };
        db.upsert_article(&article).unwrap();

        let count = classify_all(&db).unwrap();
        assert_eq!(count, 1);

        let loaded = db.get_article("beam-bending").unwrap().unwrap();
        assert!(
            loaded.domains.contains(&"mechanics".to_string()),
            "should have mechanics domain, got {:?}",
            loaded.domains
        );
    }
}
