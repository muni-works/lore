const CONSTITUTION: &str = include_str!("../../../constitution.md");

/// Load the constitution as a system prompt for LLM synthesis calls.
pub fn load_constitution() -> String {
    format!(
        "You are a knowledge synthesis engine. Follow these rules absolutely:\n\n{CONSTITUTION}"
    )
}
