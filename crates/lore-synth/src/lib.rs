//! Synthesis pipeline for lore corpus.
//!
//! Generates compressed, dreamed, and leveled articles from raw sources.
//! All synthesis prompts are prefixed with the constitution.

pub mod constitution;
pub mod llm;
pub mod synth;
