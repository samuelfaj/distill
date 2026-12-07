// Modified for Distill by Samuel Fajreldines, 2026.
//! Model names, so an app that ran another model than the one asked for is caught (upstream `lib/models.mjs`).

fn mode_word(word: &str) -> bool {
    matches!(
        word,
        "low" | "medium" | "high" | "xhigh" | "max" | "thinking" | "fast"
    )
}

/// A model is its family plus an effort or mode word. A different version is a different model.
pub fn base_model(name: &str) -> String {
    let mut text = name.trim().to_lowercase();
    if let Some(at) = text.find('[')
        && text.ends_with(']')
    {
        text.truncate(at);
    }
    let mut parts: Vec<&str> = text.split('-').collect();
    while parts.len() > 1 && parts.last().is_some_and(|part| mode_word(part)) {
        parts.pop();
    }
    parts.join("-")
}

/// Two names are the same model when they differ only by a mode word or a bracket of options.
pub fn same_model(a: &str, b: &str) -> bool {
    let first = base_model(a);
    !first.is_empty() && first == base_model(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mode_word_or_bracket_does_not_make_another_model() {
        assert!(same_model("claude-sonnet-5-5-max", "claude-sonnet-5-5"));
        assert!(same_model("gpt-5.1[high]", "gpt-5.1"));
        assert!(!same_model("claude-sonnet-5", "claude-sonnet-5-5"));
        assert!(!same_model("", ""));
        assert_eq!(base_model("Composer-2.5-Fast"), "composer-2.5");
        assert_eq!(base_model("gpt-5[a][b]"), "gpt-5");
    }
}
