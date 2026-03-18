//! Quality and value filtering for lore articles.
//!
//! Filters run after collection and synthesis to score and clean the corpus.

pub mod dedup;
pub mod domain;
pub mod entity;
pub mod quality;
