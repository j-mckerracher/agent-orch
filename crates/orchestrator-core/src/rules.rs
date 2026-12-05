//! User-defined rules injected into every orchestrator turn outside `APP STATE`.
//!
//! Pure text validation, normalization, and rendering. No I/O.

use std::fmt;

/// Longest rules text, in bytes. Migration 0085 enforces the same upper bound in characters.
pub const MAX_RULES_BYTES: usize = 4096;

/// The first line of the rendered user rules block.
pub const RULES_BEGIN: &str = "=== USER RULES ===";

/// The last line of the rendered user rules block.
pub const RULES_END: &str = "=== END USER RULES ===";

const INTRO: &str =
    "Follow these user-defined rules on every turn unless the current message explicitly overrides them.";

/// Why a user rules string is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RulesError {
    Empty,
    TooLong,
    InvalidCharacter,
}

impl fmt::Display for RulesError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "rules must not be empty",
            Self::TooLong => "rules must be at most 4096 bytes",
            Self::InvalidCharacter => {
                "rules must not contain control characters other than newline, carriage return, or tab"
            }
        })
    }
}

impl std::error::Error for RulesError {}

/// Normalizes line endings (`\r\n` -> `\n`) and trims surrounding whitespace.
/// Returns `None` when the result is empty.
pub fn normalize_rules(text: &str) -> Option<String> {
    let normalized = text.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Validates a non-empty rules string: 1..=[`MAX_RULES_BYTES`] bytes and no control characters
/// other than `\n`, `\r`, and `\t`.
pub fn validate_rules(text: &str) -> Result<(), RulesError> {
    if text.is_empty() {
        return Err(RulesError::Empty);
    }
    if text.len() > MAX_RULES_BYTES {
        return Err(RulesError::TooLong);
    }
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(RulesError::InvalidCharacter);
    }
    Ok(())
}

/// Renders the `=== USER RULES ===` block when at least one non-empty rule set is present.
pub fn render(global: Option<&str>, project: Option<(&str, &str)>) -> Option<String> {
    let projects: Vec<(&str, &str)> = project.into_iter().collect();
    render_all(global, &projects, &[])
}

/// Renders the `=== USER RULES ===` block across global rules, zero or more project rules,
/// and explicit user-written standing directives (firstmate cutover step 4).
pub fn render_all(
    global: Option<&str>,
    projects: &[(&str, &str)],
    directives: &[(&str, &str)],
) -> Option<String> {
    let global = global.map(str::trim).filter(|text| !text.is_empty());
    let projects: Vec<(&str, &str)> = projects
        .iter()
        .filter_map(|(label, rules)| {
            let rules = rules.trim();
            (!rules.is_empty()).then_some((label.trim(), rules))
        })
        .collect();
    let directives: Vec<(&str, &str)> = directives
        .iter()
        .filter_map(|(key, text)| {
            let text = text.trim();
            (!text.is_empty()).then_some((key.trim(), text))
        })
        .collect();
    if global.is_none() && projects.is_empty() && directives.is_empty() {
        return None;
    }

    let mut sections = Vec::with_capacity(3 + projects.len() + usize::from(!directives.is_empty()));
    sections.push(RULES_BEGIN.to_owned());
    sections.push(INTRO.to_owned());
    if let Some(rules) = global {
        sections.push(format!("Global rules:\n{rules}"));
    }
    for (label, rules) in projects {
        if label.is_empty() {
            sections.push(format!("Repository rules:\n{rules}"));
        } else {
            sections.push(format!("Repository rules ({label}):\n{rules}"));
        }
    }
    if !directives.is_empty() {
        let mut lines = Vec::with_capacity(directives.len() + 1);
        lines.push("Saved user directives:".to_owned());
        for (key, text) in directives {
            lines.push(format!("- [{key}] {text}"));
        }
        sections.push(lines.join("\n"));
    }
    sections.push(RULES_END.to_owned());
    Some(sections.join("\n"))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rules_trims_and_normalizes_crlf() {
        assert_eq!(normalize_rules(""), None);
        assert_eq!(normalize_rules("   \r\n\t  "), None);
        assert_eq!(
            normalize_rules("  line 1\r\nline 2\r\n  "),
            Some("line 1\nline 2".to_owned())
        );
    }

    #[test]
    fn validate_rules_checks_bounds_and_control_chars() {
        assert_eq!(validate_rules(""), Err(RulesError::Empty));
        assert_eq!(validate_rules(&"a".repeat(MAX_RULES_BYTES)), Ok(()));
        assert_eq!(
            validate_rules(&"a".repeat(MAX_RULES_BYTES + 1)),
            Err(RulesError::TooLong)
        );
        assert_eq!(validate_rules("ok\n\t\rline"), Ok(()));
        assert_eq!(
            validate_rules("bad\0nul"),
            Err(RulesError::InvalidCharacter)
        );
        assert_eq!(
            validate_rules("bad\u{7}bell"),
            Err(RulesError::InvalidCharacter)
        );
    }

    #[test]
    fn render_handles_global_project_both_and_neither() {
        assert_eq!(render(None, None), None);
        assert_eq!(render(Some("  "), Some(("repo", "\n\t"))), None);

        let global_only = render(Some("Always use tabs."), None).unwrap();
        assert!(global_only.starts_with(RULES_BEGIN));
        assert!(global_only.ends_with(RULES_END));
        assert!(global_only.contains("Global rules:\nAlways use tabs."));
        assert!(!global_only.contains("Repository rules"));

        let project_only = render(None, Some(("motif-mcao", "Run clippy."))).unwrap();
        assert!(project_only.starts_with(RULES_BEGIN));
        assert!(project_only.ends_with(RULES_END));
        assert!(!project_only.contains("Global rules:"));
        assert!(project_only.contains("Repository rules (motif-mcao):\nRun clippy."));

        let both = render(Some("Global A"), Some(("repo", "Project B"))).unwrap();
        let global_idx = both.find("Global rules:\nGlobal A").unwrap();
        let project_idx = both.find("Repository rules (repo):\nProject B").unwrap();
        assert!(global_idx < project_idx);
    }
}
