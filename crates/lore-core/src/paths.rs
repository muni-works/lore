//! Where lore finds its data. One directory holds everything:
//!
//! ```text
//! $LORE_DATA_DIR/        (default ./data)
//!   lore.db              required: articles + FTS          (LORE_DB)
//!   vec/                 optional: semantic vectors        (LORE_VEC_DIR)
//!   atlas/               optional: 3d map of every point   (LORE_ATLAS_DIR)
//!   links.db rank.db aliases.db images.db spell.db
//!   textbooks.db textbooks-vec/ wikidata.db
//!                        optional, each overridable by LORE_<NAME>_DB
//!   jobs/                background job state for `lore jobs`
//! ```
//!
//! Optional files sit next to lore.db, so pointing `--db` elsewhere moves them too.
//! Semantic search needs an embeddings endpoint (`LORE_EMBED_URL`, OpenAI-style
//! `/v1/embeddings`); without one lore serves keyword search only.

use std::path::{Path, PathBuf};

/// A set, non-blank env var.
pub fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// `LORE_DATA_DIR`, else `./data`.
pub fn data_dir() -> PathBuf {
    env("LORE_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("data"))
}

/// `LORE_DB`, else `lore.db` in the data dir.
pub fn default_db() -> String {
    env("LORE_DB").unwrap_or_else(|| data_dir().join("lore.db").to_string_lossy().into_owned())
}

/// `$key` if set, else `name` next to the db at `db_path`.
pub fn beside_db(db_path: &str, key: &str, name: &str) -> PathBuf {
    env(key).map(PathBuf::from).unwrap_or_else(|| Path::new(db_path).with_file_name(name))
}

/// Embeddings endpoint for query-time semantic search; `None` = keyword only.
pub fn embed_url() -> Option<String> {
    env("LORE_EMBED_URL")
}

/// Bearer key for the embeddings endpoint: `LORE_EMBED_KEY`, else the first
/// line of the file at `LORE_EMBED_KEY_FILE` (docker secrets style).
pub fn embed_key() -> Option<String> {
    env("LORE_EMBED_KEY").or_else(|| {
        let f = env("LORE_EMBED_KEY_FILE")?;
        let s = std::fs::read_to_string(f).ok()?;
        Some(s.lines().next()?.trim().to_string()).filter(|k| !k.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beside_db_defaults_next_to_db() {
        let p = beside_db("/srv/lore/lore.db", "LORE_TEST_UNSET_XYZ", "links.db");
        assert_eq!(p, PathBuf::from("/srv/lore/links.db"));
    }
}
