//! Heuristic quality scoring for articles.

use lore_core::Article;
use rusqlite::params;
use tracing::{info, instrument};

/// Score an article on a 0.0–1.0 scale using text heuristics.
pub fn score_article(article: &Article) -> f32 {
    let text = &article.body;
    let len = text.len();

    let length_score = length_score(len);
    let structure_score = structure_score(text);
    let stem_score = stem_score(text);
    let boilerplate_penalty = boilerplate_penalty(text);

    let score = 0.3 * length_score + 0.3 * structure_score + 0.3 * stem_score + 0.1 * boilerplate_penalty;
    score.clamp(0.0, 1.0)
}

/// Score all articles where quality IS NULL. Returns count scored.
#[instrument(skip(db))]
pub fn score_all(db: &lore_db::LoreDb) -> anyhow::Result<usize> {
    let conn = db.conn();
    let batch_size = 10_000;
    let mut total = 0usize;
    let mut last_rowid: i64 = 0;

    loop {
        // Fetch a batch of unscored articles using rowid cursor
        let mut stmt = conn.prepare(
            "SELECT rowid, slug, body FROM articles
             WHERE quality IS NULL AND rowid > ?1
             ORDER BY rowid LIMIT ?2",
        )?;

        let mut batch: Vec<(i64, String, String)> = Vec::with_capacity(batch_size);
        let mut rows = stmt.query(params![last_rowid, batch_size as i64])?;
        while let Some(row) = rows.next()? {
            batch.push((row.get(0)?, row.get(1)?, row.get(2)?));
        }
        drop(rows);
        drop(stmt);

        if batch.is_empty() {
            break;
        }

        last_rowid = batch.last().unwrap().0;

        conn.execute_batch("BEGIN")?;
        for (_, slug, body) in &batch {
            let article = Article {
                slug: slug.clone(),
                title: String::new(),
                body: body.clone(),
                stage: lore_core::Stage::Raw,
                source: lore_core::Source::Other("".into()),
                parent_slug: None,
                parent2_slug: None,
                complexity: None,
                domains: vec![],
                quality: None,
                tokens: None,
                created_at: chrono::Utc::now(),
            };
            let score = score_article(&article);
            conn.execute(
                "UPDATE articles SET quality = ?1 WHERE slug = ?2",
                params![score, slug],
            )?;
        }
        conn.execute_batch("COMMIT")?;

        total += batch.len();
        if total % 50_000 == 0 {
            info!(total, "scored articles so far");
        }
    }

    info!(total, "scored articles");
    Ok(total)
}

fn length_score(len: usize) -> f32 {
    if len < 100 {
        return 0.0;
    }
    if len <= 500 {
        // ramp from 0.0 at 100 to 1.0 at 500
        return (len as f32 - 100.0) / 400.0;
    }
    if len <= 5000 {
        return 1.0;
    }
    if len <= 20000 {
        // decay from 1.0 at 5000 to 0.5 at 20000
        return 1.0 - 0.5 * (len as f32 - 5000.0) / 15000.0;
    }
    // >20000: continues toward 0.5 but never below
    0.5
}

fn structure_score(text: &str) -> f32 {
    let mut score = 0.0_f32;

    // Markdown headings
    let heading_count = text.lines().filter(|l| l.starts_with('#')).count();
    if heading_count > 0 {
        score += 0.4_f32.min(heading_count as f32 * 0.1);
    }

    // Paragraphs (double newline)
    let para_count = text.matches("\n\n").count();
    if para_count > 0 {
        score += 0.3_f32.min(para_count as f32 * 0.05);
    }

    // Lists (lines starting with - or *)
    let list_count = text
        .lines()
        .filter(|l| {
            let trimmed = l.trim_start();
            trimmed.starts_with("- ") || trimmed.starts_with("* ")
        })
        .count();
    if list_count > 0 {
        score += 0.3_f32.min(list_count as f32 * 0.05);
    }

    score.min(1.0)
}

fn stem_score(text: &str) -> f32 {
    let mut score = 0.0_f32;

    // Inline or display equations ($...$)
    let dollar_count = text.matches('$').count();
    if dollar_count >= 2 {
        score += 0.4_f32.min(dollar_count as f32 * 0.05);
    }

    // Code blocks (```)
    let code_block_count = text.matches("```").count() / 2; // opening + closing
    if code_block_count > 0 {
        score += 0.3_f32.min(code_block_count as f32 * 0.1);
    }

    // Numbers with units (e.g. "42 kg", "3.14 m/s", "100 MPa")
    let has_units = text.split_whitespace().any(|word| {
        matches!(
            word.trim_end_matches(['.', ',', ';', ':']),
            "kg" | "m" | "s" | "Hz" | "Pa" | "MPa" | "GPa" | "kPa"
            | "N" | "kN" | "MN" | "J" | "kJ" | "W" | "kW" | "MW"
            | "m/s" | "m/s²" | "rad/s" | "mol" | "K" | "°C" | "°F"
            | "eV" | "keV" | "MeV" | "GeV" | "TeV"
            | "nm" | "μm" | "mm" | "cm" | "km"
            | "ms" | "μs" | "ns"
        )
    });
    if has_units {
        score += 0.3;
    }

    score.min(1.0)
}

fn boilerplate_penalty(text: &str) -> f32 {
    let lower = text.to_lowercase();
    let patterns = [
        "click here",
        "subscribe",
        "copyright",
        "all rights reserved",
    ];

    let hit_count = patterns
        .iter()
        .filter(|p| lower.contains(*p))
        .count();

    // 1.0 = no boilerplate, drops by 0.3 per hit, floor at 0.0
    (1.0 - hit_count as f32 * 0.3).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lore_core::{Source, Stage};

    fn make_article(body: &str) -> Article {
        Article {
            slug: "test".into(),
            title: "Test".into(),
            body: body.into(),
            stage: Stage::Raw,
            source: Source::Arxiv,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: None,
            tokens: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn high_score_for_stem_article() {
        let body = r#"# Introduction to Beam Bending

This article covers the fundamentals of beam bending in structural mechanics.

## Theory

The Euler-Bernoulli beam equation is given by:

$$EI \frac{d^4 w}{dx^4} = q(x)$$

where $E$ is the Young's modulus, $I$ is the second moment of area,
$w$ is the transverse deflection, and $q(x)$ is the distributed load.

## Key Concepts

- Bending moment relates to curvature
- Shear force is the derivative of bending moment
- Boundary conditions determine the solution

For a cantilever beam with a point load $P$ at the tip, the maximum
deflection is:

$$\delta_{max} = \frac{PL^3}{3EI}$$

The maximum stress occurs at the fixed end and equals 100 MPa for typical steel beams.

## Example

Consider a beam of length 2 m with a rectangular cross-section.

```python
E = 200e9  # Pa (steel)
I = 1e-6   # m^4
P = 1000   # N
L = 2.0    # m
delta = P * L**3 / (3 * E * I)
```

This gives a deflection of approximately 13.3 mm.
"#;
        let score = score_article(&make_article(body));
        assert!(
            score > 0.7,
            "well-structured STEM article should score high, got {score}"
        );
    }

    #[test]
    fn low_score_for_short_text() {
        let score = score_article(&make_article("Hello world."));
        assert!(
            score < 0.15,
            "very short text should score low, got {score}"
        );
    }

    #[test]
    fn boilerplate_reduces_score() {
        let body = "x ".repeat(300); // 600 chars, decent length
        let clean_score = score_article(&make_article(&body));

        let spammy = format!("{body}\nClick here to subscribe! Copyright all rights reserved.");
        let spam_score = score_article(&make_article(&spammy));

        assert!(
            spam_score < clean_score,
            "boilerplate should reduce score: clean={clean_score} spam={spam_score}"
        );
    }

    #[test]
    fn score_all_updates_db() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        let article = Article {
            slug: "test-score".into(),
            title: "Test Score".into(),
            body: "# Heading\n\nSome decent body text that is long enough to get a reasonable score. ".repeat(10),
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

        let count = score_all(&db).unwrap();
        assert_eq!(count, 1);

        let loaded = db.get_article("test-score").unwrap().unwrap();
        assert!(loaded.quality.is_some());
        assert!(loaded.quality.unwrap() > 0.0);
    }
}
