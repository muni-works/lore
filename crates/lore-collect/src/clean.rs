//! Text cleaning and slug utilities for collectors.

use lore_core::Source;

/// Normalize whitespace, strip null bytes, and trim.
///
/// - Consecutive newlines are preserved (paragraph breaks).
/// - Runs of spaces/tabs within a line are collapsed to a single space.
/// - Null bytes are removed.
pub fn clean_text(text: &str) -> String {
    // Strip null bytes first
    let text = text.replace('\0', "");

    // Normalize line-by-line: trim trailing whitespace, collapse internal runs
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            line.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .collect();

    // Rejoin, then collapse 3+ consecutive blank lines into 2 (preserve paragraph breaks)
    let joined = lines.join("\n");

    // Collapse runs of 3+ newlines down to 2
    let mut result = String::with_capacity(joined.len());
    let mut newline_count = 0u32;
    for ch in joined.chars() {
        if ch == '\n' {
            newline_count += 1;
            if newline_count <= 2 {
                result.push(ch);
            }
        } else {
            newline_count = 0;
            result.push(ch);
        }
    }

    result.trim().to_string()
}

/// Slugify a title, truncating to `max_len` characters with no trailing hyphens.
pub fn make_slug(title: &str, max_len: usize) -> String {
    let raw = slug::slugify(title);
    if raw.len() <= max_len {
        return raw;
    }
    let truncated = &raw[..max_len];
    truncated.trim_end_matches('-').to_string()
}

/// Return a unique slug by appending -2, -3, etc. if the base slug already exists.
pub fn unique_slug(base_slug: &str, db: &lore_db::LoreDb) -> String {
    if !slug_exists(base_slug, db) {
        return base_slug.to_string();
    }
    for n in 2.. {
        let candidate = format!("{base_slug}-{n}");
        if !slug_exists(&candidate, db) {
            return candidate;
        }
    }
    unreachable!()
}

fn slug_exists(slug: &str, db: &lore_db::LoreDb) -> bool {
    let conn = db.conn();
    conn.query_row(
        "SELECT 1 FROM articles WHERE slug = ?1",
        [slug],
        |_| Ok(()),
    )
    .is_ok()
}

/// Map a corpus directory name to the appropriate Source variant.
pub fn infer_source(dir_name: &str) -> Source {
    match dir_name.to_lowercase().as_str() {
        "arxiv" => Source::Arxiv,
        "wikipedia" => Source::Wikipedia,
        "stackexchange" => Source::StackExchange,
        "semantic_scholar" | "s2orc" => Source::S2orc,
        "openstax" | "textbooks" => Source::Openstax,
        "patent" | "patents" | "uspto" => Source::Patent,
        "fineweb-edu" | "fineweb_edu" => Source::FinewebEdu,
        "nasa" => Source::Nasa,
        "nist" => Source::Nist,
        "materials-project" | "materials_project" => Source::MaterialsProject,
        "openalex" => Source::OpenAlex,
        "oeis" => Source::Oeis,
        "gutenberg" => Source::Gutenberg,
        "ocw" | "mit-ocw" => Source::Ocw,
        "asknature" | "biomimicry" => Source::AskNature,
        "github" => Source::Github,
        "thingiverse" => Source::Thingiverse,
        _ => Source::Other(dir_name.to_lowercase()),
    }
}

/// Derive a human-readable title from a filename.
///
/// Strips the extension, replaces underscores and hyphens with spaces,
/// and applies title case.
pub fn title_from_filename(filename: &str) -> String {
    let stem = filename
        .rsplit_once('.')
        .map(|(name, _)| name)
        .unwrap_or(filename);

    let words: Vec<String> = stem
        .replace('_', " ")
        .replace('-', " ")
        .split_whitespace()
        .map(title_case_word)
        .collect();

    words.join(" ")
}

fn title_case_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out = String::with_capacity(word.len());
            for c in first.to_uppercase() {
                out.push(c);
            }
            for c in chars {
                out.push(c.to_lowercase().next().unwrap_or(c));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_basics() {
        assert_eq!(clean_text("  hello   world  "), "hello world");
        assert_eq!(clean_text("a\0b"), "ab");
        assert_eq!(clean_text("a\n\nb"), "a\n\nb");
    }

    #[test]
    fn make_slug_truncation() {
        let slug = make_slug("A Very Long Title That Exceeds The Limit", 20);
        assert!(slug.len() <= 20);
        assert!(!slug.ends_with('-'));
    }

    #[test]
    fn slug_basic() {
        assert_eq!(make_slug("Hello World!", 80), "hello-world");
    }

    #[test]
    fn unique_slug_no_collision() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        assert_eq!(unique_slug("test-slug", &db), "test-slug");
    }

    #[test]
    fn unique_slug_with_collision() {
        let db = lore_db::LoreDb::open_memory().unwrap();
        let article = lore_core::Article {
            slug: "test-slug".into(),
            title: "Test".into(),
            body: "body".into(),
            stage: lore_core::Stage::Raw,
            source: lore_core::Source::Arxiv,
            parent_slug: None,
            parent2_slug: None,
            complexity: None,
            domains: vec![],
            quality: None,
            tokens: None,
            created_at: chrono::Utc::now(),
        };
        db.upsert_article(&article).unwrap();
        assert_eq!(unique_slug("test-slug", &db), "test-slug-2");
    }

    #[test]
    fn infer_source_mapping() {
        assert_eq!(infer_source("arxiv"), Source::Arxiv);
        assert_eq!(infer_source("wikipedia"), Source::Wikipedia);
        assert_eq!(infer_source("stackexchange"), Source::StackExchange);
        assert_eq!(infer_source("semantic_scholar"), Source::S2orc);
        assert_eq!(infer_source("nasa"), Source::Nasa);
        assert_eq!(infer_source("nist"), Source::Nist);
        assert_eq!(infer_source("materials-project"), Source::MaterialsProject);
        assert_eq!(infer_source("openalex"), Source::OpenAlex);
        assert_eq!(infer_source("unknown_dir"), Source::Other("unknown_dir".into()));
    }

    #[test]
    fn title_from_filename_basic() {
        assert_eq!(
            title_from_filename("hello_world.txt"),
            "Hello World"
        );
        assert_eq!(
            title_from_filename("2108.09675v1.txt"),
            "2108.09675v1"
        );
    }
}
