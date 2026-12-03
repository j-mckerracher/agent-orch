//! Formats lists of numbers for the rustfixture CLI.

/// Joins `values` with ", ". An empty slice renders as an empty string.
pub fn render(values: &[i64]) -> String {
    values
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn joins_values_in_order() {
        assert_eq!(render(&[1, 2, 3]), "1, 2, 3");
    }

    #[test]
    fn empty_input_renders_empty() {
        assert_eq!(render(&[]), "");
    }
}
