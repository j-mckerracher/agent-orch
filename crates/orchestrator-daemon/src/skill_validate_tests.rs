use super::*;

/// Checks `body` as the frontmatter of a skill folder named `ship`.
fn ship(body: &str) -> SkillCheck {
    check_skill_text(&format!("---\n{body}\n---\n"), "ship")
}

fn codes(check: &SkillCheck) -> Vec<&'static str> {
    check.errors.iter().map(|issue| issue.code).collect()
}

fn message(check: &SkillCheck) -> &str {
    &check.errors[0].message
}

#[test]
fn a_file_without_a_leading_fence_has_no_frontmatter() {
    let check = check_skill_text("name: ship\n", "ship");
    assert_eq!(codes(&check), ["no_frontmatter"]);
}

#[test]
fn a_fence_that_never_closes_is_unclosed_frontmatter() {
    let check = check_skill_text("---\nname: ship\n", "ship");
    assert_eq!(codes(&check), ["unclosed_frontmatter"]);
}

#[test]
fn a_parse_failure_reports_one_error_and_no_name_or_description() {
    let check = ship("name: ship\ndescription: Use when: the user");
    assert_eq!(codes(&check), ["invalid_yaml"]);
    assert_eq!(check.name, None);
    assert_eq!(check.description, None);
}

#[test]
fn an_empty_frontmatter_is_not_a_mapping() {
    let check = check_skill_text("---\n---\n", "ship");
    assert_eq!(codes(&check), ["frontmatter_not_mapping"]);
}

#[test]
fn a_top_level_sequence_is_not_a_mapping() {
    let check = check_skill_text("---\n- a\n---\n", "ship");
    assert_eq!(codes(&check), ["frontmatter_not_mapping"]);
}

#[test]
fn a_byte_order_mark_before_the_fence_is_not_frontmatter() {
    let check = check_skill_text("\u{feff}---\nname: ship\ndescription: x\n---\n", "ship");
    assert_eq!(codes(&check), ["no_frontmatter"]);
}

#[test]
fn a_byte_order_mark_right_after_the_fence_is_ignored() {
    let check = check_skill_text("---\u{feff}\nname: ship\ndescription: x\n---\n", "ship");
    assert!(check.errors.is_empty());
}

#[test]
fn a_minimal_skill_is_valid_and_exposes_its_name_and_description() {
    let check = ship("name: ship\ndescription: x");
    assert!(check.errors.is_empty());
    assert_eq!(check.name.as_deref(), Some("ship"));
    assert_eq!(check.description.as_deref(), Some("x"));
}

#[test]
fn a_missing_name_is_reported() {
    assert_eq!(codes(&ship("description: x")), ["missing_name"]);
}

#[test]
fn a_missing_description_is_reported() {
    assert_eq!(codes(&ship("name: ship")), ["missing_description"]);
}

#[test]
fn an_empty_name_or_a_name_that_is_not_a_string_is_name_empty() {
    assert_eq!(codes(&ship("name:\ndescription: x")), ["name_empty"]);
    assert_eq!(
        codes(&ship("name: \"   \"\ndescription: x")),
        ["name_empty"]
    );
    assert_eq!(
        codes(&ship("name:\n  a: b\ndescription: x")),
        ["name_empty"]
    );
}

#[test]
fn a_name_longer_than_64_characters_is_too_long() {
    let long = "a".repeat(65);
    let check = check_skill_text(&format!("---\nname: {long}\ndescription: x\n---\n"), &long);
    assert_eq!(codes(&check), ["name_too_long"]);
    assert_eq!(
        message(&check),
        format!("Skill name '{long}' exceeds 64 character limit (65 chars)")
    );
}

#[test]
fn an_uppercase_name_is_not_lowercase() {
    let check = check_skill_text("---\nname: Ship\ndescription: x\n---\n", "Ship");
    assert_eq!(codes(&check), ["name_not_lowercase"]);
    assert_eq!(message(&check), "Skill name 'Ship' must be lowercase");
}

#[test]
fn a_fullwidth_uppercase_name_is_checked_after_nfkc() {
    let check = check_skill_text("---\nname: ＡＢＣ\ndescription: x\n---\n", "ＡＢＣ");
    assert_eq!(codes(&check), ["name_not_lowercase"]);
    assert_eq!(message(&check), "Skill name 'ABC' must be lowercase");
}

#[test]
fn a_name_cannot_start_or_end_with_a_hyphen() {
    let check = check_skill_text("---\nname: -ship\ndescription: x\n---\n", "-ship");
    assert_eq!(codes(&check), ["name_bad_hyphen"]);
}

#[test]
fn a_name_cannot_contain_consecutive_hyphens() {
    let check = check_skill_text("---\nname: sh--ip\ndescription: x\n---\n", "sh--ip");
    assert_eq!(codes(&check), ["name_double_hyphen"]);
}

#[test]
fn a_name_may_only_contain_letters_digits_and_hyphens() {
    let check = check_skill_text("---\nname: sh_ip\ndescription: x\n---\n", "sh_ip");
    assert_eq!(codes(&check), ["name_bad_character"]);
}

#[test]
fn non_ascii_letters_are_name_characters() {
    let check = check_skill_text("---\nname: café\ndescription: x\n---\n", "café");
    assert!(check.errors.is_empty());
}

#[test]
fn a_combining_vowel_sign_is_not_a_name_character() {
    let name = "ship\u{93f}";
    let check = check_skill_text(&format!("---\nname: {name}\ndescription: x\n---\n"), name);
    assert_eq!(codes(&check), ["name_bad_character"]);
}

#[test]
fn a_name_that_differs_from_the_directory_is_name_mismatch() {
    let check = check_skill_text("---\nname: ship\ndescription: x\n---\n", "other");
    assert_eq!(codes(&check), ["name_mismatch"]);
    assert_eq!(
        message(&check),
        "Directory name 'other' must match skill name 'ship'"
    );
}

#[test]
fn the_directory_is_compared_after_nfkc() {
    let check = check_skill_text("---\nname: ｓｈｉｐ\ndescription: x\n---\n", "ship");
    assert!(check.errors.is_empty());
}

#[test]
fn the_reported_name_is_not_trimmed_but_the_checks_strip_it() {
    let check = ship("name: \"  ship  \"\ndescription: x");
    assert!(check.errors.is_empty());
    assert_eq!(check.name.as_deref(), Some("  ship  "));
}

#[test]
fn python_only_whitespace_is_stripped_from_the_name() {
    let check = ship("name: \"\\x1cship\"\ndescription: x");
    assert!(check.errors.is_empty());
}

#[test]
fn an_empty_description_is_description_empty_and_keeps_its_value() {
    let check = ship("name: ship\ndescription:");
    assert_eq!(codes(&check), ["description_empty"]);
    assert_eq!(check.description.as_deref(), Some(""));
}

#[test]
fn a_description_that_is_not_a_string_is_description_empty() {
    assert_eq!(
        codes(&ship("name: ship\ndescription:\n  a: b")),
        ["description_empty"]
    );
}

#[test]
fn a_description_longer_than_1024_characters_is_too_long() {
    let long = "a".repeat(1025);
    let check = ship(&format!("name: ship\ndescription: {long}"));
    assert_eq!(codes(&check), ["description_too_long"]);
    assert_eq!(
        message(&check),
        "Description exceeds 1024 character limit (1025 chars)"
    );
    assert!(
        ship(&format!("name: ship\ndescription: {}", "a".repeat(1024)))
            .errors
            .is_empty()
    );
}

#[test]
fn a_compatibility_that_is_a_sequence_is_not_a_string() {
    let check = ship("name: ship\ndescription: x\ncompatibility:\n  - a");
    assert_eq!(codes(&check), ["compatibility_not_string"]);
}

#[test]
fn an_empty_compatibility_is_a_valid_empty_string() {
    assert!(ship("name: ship\ndescription: x\ncompatibility:")
        .errors
        .is_empty());
}

#[test]
fn a_compatibility_longer_than_500_characters_is_too_long() {
    let check = ship(&format!(
        "name: ship\ndescription: x\ncompatibility: {}",
        "a".repeat(501)
    ));
    assert_eq!(codes(&check), ["compatibility_too_long"]);
    assert_eq!(
        message(&check),
        "Compatibility exceeds 500 character limit (501 chars)"
    );
}

#[test]
fn an_unknown_top_level_key_is_unexpected_fields_and_names_the_allowed_set() {
    let check = ship("name: ship\ndescription: x\nfoo: 1");
    assert_eq!(codes(&check), ["unexpected_fields"]);
    assert_eq!(
        message(&check),
        "Unexpected fields in frontmatter: foo. Only ['allowed-tools', 'compatibility', \
         'description', 'license', 'metadata', 'name'] are allowed."
    );
}

#[test]
fn unexpected_field_names_are_sorted_in_one_error() {
    let check = ship("name: ship\ndescription: x\nzeta: 1\nalpha: 2");
    assert_eq!(codes(&check), ["unexpected_fields"]);
    assert!(message(&check).starts_with("Unexpected fields in frontmatter: alpha, zeta. "));
}

#[test]
fn a_block_list_under_an_extra_key_is_valid_except_for_unexpected_fields() {
    let check = ship("name: ship\ndescription: x\ntags:\n  - a\n  - b");
    assert_eq!(codes(&check), ["unexpected_fields"]);
    assert!(!check.blocks_install());
}

#[test]
fn unexpected_fields_are_reported_before_name_and_description_errors() {
    let check = ship("zeta: 1\ndescription:\nname:");
    assert_eq!(
        codes(&check),
        ["unexpected_fields", "name_empty", "description_empty"]
    );
}

#[test]
fn blocks_install_is_true_for_any_error_except_unexpected_fields() {
    assert!(ship("description: x").blocks_install());
    assert!(!ship("name: ship\ndescription: x\nfoo: 1").blocks_install());
    assert!(!ship("name: ship\ndescription: x").blocks_install());
}

#[test]
fn a_plain_scalar_joins_its_continuation_lines_with_one_space() {
    let check = ship("name: ship\ndescription: one\n  two");
    assert_eq!(check.description.as_deref(), Some("one two"));
}

#[test]
fn a_blank_line_between_plain_lines_becomes_a_newline() {
    let check = ship("name: ship\ndescription: one\n\n  two");
    assert_eq!(check.description.as_deref(), Some("one\ntwo"));
}

#[test]
fn a_value_may_start_on_the_next_indented_line() {
    let check = ship("name: ship\ndescription:\n  my text");
    assert_eq!(check.description.as_deref(), Some("my text"));
}

#[test]
fn a_colon_without_a_following_space_is_plain_text() {
    let check = ship("name: ship\ndescription: a:b");
    assert_eq!(check.description.as_deref(), Some("a:b"));
}

#[test]
fn a_space_then_hash_starts_a_comment_and_a_hash_at_value_start_is_empty() {
    assert_eq!(
        ship("name: ship\ndescription: a # c")
            .description
            .as_deref(),
        Some("a")
    );
    assert_eq!(
        ship("name: ship\ndescription: #x").description.as_deref(),
        Some("")
    );
}

#[test]
fn a_hash_directly_after_text_is_part_of_the_text() {
    let check = ship("name: ship\ndescription: a#b");
    assert_eq!(check.description.as_deref(), Some("a#b"));
}

#[test]
fn a_question_mark_not_followed_by_a_space_is_plain_text() {
    let check = ship("name: ship\ndescription: ?foo");
    assert_eq!(check.description.as_deref(), Some("?foo"));
}

#[test]
fn double_quoted_lines_fold_to_a_space_and_blank_lines_to_newlines() {
    assert_eq!(
        ship("name: ship\ndescription: \"a\n  b\"")
            .description
            .as_deref(),
        Some("a b")
    );
    assert_eq!(
        ship("name: ship\ndescription: \"a\n\n  b\"")
            .description
            .as_deref(),
        Some("a\nb")
    );
}

#[test]
fn a_backslash_at_line_end_joins_lines_without_a_space() {
    let check = ship("name: ship\ndescription: \"a\\\n  b\"");
    assert_eq!(check.description.as_deref(), Some("ab"));
}

#[test]
fn single_quotes_escape_a_quote_by_doubling_it() {
    let check = ship("name: ship\ndescription: 'it''s'");
    assert_eq!(check.description.as_deref(), Some("it's"));
}

#[test]
fn double_quoted_escapes_decode() {
    let check = ship("name: ship\ndescription: \"a\\tb\\x41\"");
    assert_eq!(check.description.as_deref(), Some("a\tbA"));
}

#[test]
fn a_tab_inside_a_quoted_scalar_is_allowed() {
    let check = ship("name: ship\ndescription: \"a\tb\"");
    assert_eq!(check.description.as_deref(), Some("a\tb"));
}

#[test]
fn a_literal_block_keeps_its_line_breaks() {
    let check = ship("name: ship\ndescription: |\n  one\n  two\n");
    assert_eq!(check.description.as_deref(), Some("one\ntwo\n"));
}

#[test]
fn a_folded_block_joins_lines_with_spaces() {
    let check = ship("name: ship\ndescription: >\n  one\n  two\n");
    assert_eq!(check.description.as_deref(), Some("one two\n"));
}

#[test]
fn a_more_indented_folded_line_keeps_its_line_breaks() {
    let check = ship("name: ship\ndescription: >\n  one\n    more\n  two\n");
    assert_eq!(check.description.as_deref(), Some("one\n  more\ntwo\n"));
}

#[test]
fn a_strip_chomping_indicator_drops_the_final_newline() {
    let check = ship("name: ship\ndescription: |-\n  one");
    assert_eq!(check.description.as_deref(), Some("one"));
}

#[test]
fn a_keep_chomping_indicator_keeps_trailing_blank_lines() {
    let check = check_skill_text("---\nname: ship\ndescription: |+\n  one\n\n\n---\n", "ship");
    assert_eq!(check.description.as_deref(), Some("one\n\n\n"));
}

#[test]
fn an_explicit_indentation_indicator_sets_the_content_column() {
    let check = ship("name: ship\ndescription: |2\n    one");
    assert_eq!(check.description.as_deref(), Some("  one\n"));
}

#[test]
fn a_block_scalar_running_into_the_closing_fence_has_no_final_newline() {
    let check = check_skill_text("---\nname: ship\ndescription: |\n  one---\n", "ship");
    assert_eq!(check.description.as_deref(), Some("one"));
}

#[test]
fn block_sequences_under_an_extra_key_parse() {
    for body in [
        "tags:\n- a\n- b",
        "tags:\n  - url: x\n    title: t",
        "tags:\n  - - a\n    - b",
        "tags:\n  - a\n    b",
    ] {
        assert_eq!(
            codes(&ship(&format!("name: ship\ndescription: x\n{body}"))),
            ["unexpected_fields"],
            "{body}"
        );
    }
}

#[test]
fn a_document_end_marker_may_be_followed_by_comments() {
    assert!(ship("name: ship\ndescription: x\n...\n# c")
        .errors
        .is_empty());
}

#[test]
fn a_space_before_a_comment_after_a_quoted_value_is_allowed() {
    assert_eq!(
        ship("name: ship\ndescription: \"a\" # c")
            .description
            .as_deref(),
        Some("a")
    );
}

#[test]
fn a_tab_after_a_comment_hash_is_allowed() {
    let check = ship("name: ship\ndescription: a # c\td");
    assert_eq!(check.description.as_deref(), Some("a"));
}

#[test]
fn quoted_keys_and_spaces_before_the_colon_are_allowed() {
    assert!(ship("name: ship\n\"description\": x").errors.is_empty());
    assert!(ship("name: ship\ndescription   : x").errors.is_empty());
}

#[test]
fn a_document_indented_as_a_whole_is_valid() {
    let check = check_skill_text("---\n  name: ship\n  description: x\n---\n", "ship");
    assert!(check.errors.is_empty());
}

#[test]
fn nested_mappings_and_block_lists_under_extra_keys_are_not_type_checked() {
    let check = ship("name: ship\ndescription: x\nmetadata:\n  a: b\nlicense:\n  - a");
    assert!(check.errors.is_empty());
}

#[test]
fn a_flow_collection_is_invalid_yaml() {
    assert_eq!(
        codes(&ship("name: ship\ndescription: [a, b]")),
        ["invalid_yaml"]
    );
    assert_eq!(
        codes(&ship("name: ship\ndescription: x\nmetadata: {a: b}")),
        ["invalid_yaml"]
    );
}

#[test]
fn anchors_aliases_and_tags_are_invalid_yaml() {
    for value in ["&a x", "*a", "!!str x"] {
        assert_eq!(
            codes(&ship(&format!("name: ship\ndescription: {value}"))),
            ["invalid_yaml"],
            "{value}"
        );
    }
}

#[test]
fn a_colon_inside_an_unquoted_description_makes_the_frontmatter_invalid_yaml() {
    assert_eq!(
        codes(&ship("name: ship\ndescription: Use when: the user")),
        ["invalid_yaml"]
    );
    let quoted = ship("name: ship\ndescription: \"Use when: the user\"");
    assert_eq!(quoted.description.as_deref(), Some("Use when: the user"));
}

#[test]
fn a_value_starting_with_a_sequence_or_colon_indicator_is_invalid_yaml() {
    assert_eq!(
        codes(&ship("name: ship\ndescription: - foo")),
        ["invalid_yaml"]
    );
    assert_eq!(
        codes(&ship("name: ship\ndescription: : x")),
        ["invalid_yaml"]
    );
    assert_eq!(
        codes(&ship("name: ship\ndescription: ? x")),
        ["invalid_yaml"]
    );
}

#[test]
fn unterminated_quotes_and_bad_escapes_are_invalid_yaml() {
    assert_eq!(
        codes(&ship("name: ship\ndescription: 'abc")),
        ["invalid_yaml"]
    );
    assert_eq!(
        codes(&ship("name: ship\ndescription: \"x\\q\"")),
        ["invalid_yaml"]
    );
    assert_eq!(
        codes(&ship("name: ship\ndescription: 'a'b")),
        ["invalid_yaml"]
    );
}

#[test]
fn a_line_indented_under_a_plain_value_is_invalid_yaml() {
    assert_eq!(
        codes(&ship("name: ship\n  description: x")),
        ["invalid_yaml"]
    );
}

#[test]
fn a_duplicate_key_is_invalid_yaml_even_when_one_is_quoted() {
    assert_eq!(
        codes(&ship("name: a\n\"name\": b\ndescription: x")),
        ["invalid_yaml"]
    );
}

#[test]
fn tabs_are_invalid_outside_quotes_block_content_and_comments() {
    for body in [
        "\tname: ship\ndescription: x",
        "name:\tship\ndescription: x",
        "name: ship\ndescription: a\tb",
        "name: ship\ndescription: a\t# c",
    ] {
        assert_eq!(codes(&ship(body)), ["invalid_yaml"], "{body:?}");
    }
}

#[test]
fn content_after_the_document_end_marker_is_invalid_yaml() {
    assert_eq!(
        codes(&ship("name: ship\ndescription: x\n...\nfoo: b")),
        ["invalid_yaml"]
    );
}

#[test]
fn a_comment_ends_a_plain_value_so_a_more_indented_line_is_invalid() {
    assert_eq!(
        codes(&ship("name: ship\ndescription: x # c\n  more")),
        ["invalid_yaml"]
    );
}

#[test]
fn a_directive_is_invalid_yaml() {
    assert_eq!(
        codes(&ship("%YAML 1.2\nname: ship\ndescription: x")),
        ["invalid_yaml"]
    );
}

#[test]
fn an_empty_document_before_its_end_marker_is_invalid_yaml() {
    assert_eq!(
        codes(&check_skill_text("---\n...\n---\n", "ship")),
        ["invalid_yaml"]
    );
}

#[test]
fn deeply_nested_frontmatter_is_rejected_instead_of_overflowing_the_stack() {
    let body = format!("{}a", "- ".repeat(150));
    assert_eq!(
        codes(&check_skill_text(&format!("---\n{body}\n---\n"), "ship")),
        ["invalid_yaml"]
    );
}

#[test]
fn a_folder_without_a_skill_file_is_missing_skill_md() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir(&folder).expect("create folder");
    assert_eq!(find_skill_md(&folder), None);
    assert_eq!(codes(&check_skill_folder(&folder)), ["missing_skill_md"]);
}

#[test]
fn a_lowercase_skill_md_is_read_when_it_is_the_only_file() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir(&folder).expect("create folder");
    std::fs::write(
        folder.join("skill.md"),
        "---\nname: ship\ndescription: x\n---\n",
    )
    .expect("write skill.md");
    assert!(check_skill_folder(&folder).errors.is_empty());
}

#[test]
fn a_skill_md_that_is_a_directory_is_not_a_regular_file() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir_all(folder.join("SKILL.md")).expect("create directory");
    assert_eq!(
        codes(&check_skill_folder(&folder)),
        ["skill_md_not_regular"]
    );
}

#[test]
fn a_skill_md_that_is_not_utf8_is_unreadable() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir(&folder).expect("create folder");
    std::fs::write(folder.join("SKILL.md"), [0xff, 0xfe, b'-']).expect("write bytes");
    assert_eq!(codes(&check_skill_folder(&folder)), ["unreadable"]);
}

#[test]
fn crlf_line_endings_are_read_as_lf() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir(&folder).expect("create folder");
    std::fs::write(
        folder.join("SKILL.md"),
        "---\r\nname: ship\r\ndescription: one\r\n  two\r\n---\r\n",
    )
    .expect("write SKILL.md");
    let check = check_skill_folder(&folder);
    assert!(check.errors.is_empty());
    assert_eq!(check.description.as_deref(), Some("one two"));
}

#[test]
fn the_folder_name_is_the_directory_compared_with_the_skill_name() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("other");
    std::fs::create_dir(&folder).expect("create folder");
    std::fs::write(
        folder.join("SKILL.md"),
        "---\nname: ship\ndescription: x\n---\n",
    )
    .expect("write SKILL.md");
    assert_eq!(codes(&check_skill_folder(&folder)), ["name_mismatch"]);
}

#[cfg(unix)]
#[test]
fn a_skill_md_that_is_a_fifo_is_refused_without_being_opened() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir(&folder).expect("create folder");
    let made = std::process::Command::new("mkfifo")
        .arg(folder.join("SKILL.md"))
        .status()
        .expect("run mkfifo");
    assert!(made.success());
    assert_eq!(
        codes(&check_skill_folder(&folder)),
        ["skill_md_not_regular"]
    );
}

#[test]
fn a_skill_md_over_the_size_limit_is_too_large_and_not_parsed() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir(&folder).expect("create folder");
    let oversized = vec![b' '; usize::try_from(MAX_SKILL_MD_BYTES + 1).expect("fits")];
    std::fs::write(folder.join("SKILL.md"), oversized).expect("write SKILL.md");
    assert_eq!(codes(&check_skill_folder(&folder)), ["skill_md_too_large"]);
}

#[test]
fn a_skill_md_of_exactly_the_size_limit_is_read() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("ship");
    std::fs::create_dir(&folder).expect("create folder");
    let mut text = b"---\nname: ship\ndescription: x\n---\n".to_vec();
    text.resize(usize::try_from(MAX_SKILL_MD_BYTES).expect("fits"), b' ');
    std::fs::write(folder.join("SKILL.md"), text).expect("write SKILL.md");
    assert!(check_skill_folder(&folder).errors.is_empty());
}

#[test]
fn a_raw_nul_in_the_frontmatter_is_invalid_yaml() {
    let check = ship("name: ship\ndescription: a\u{0}b");
    assert_eq!(codes(&check), ["invalid_yaml"]);
}

#[test]
fn a_raw_control_character_in_a_comment_or_a_block_scalar_is_invalid_yaml() {
    assert_eq!(
        codes(&ship("# note\u{1}\nname: ship\ndescription: x")),
        ["invalid_yaml"]
    );
    assert_eq!(
        codes(&ship("name: ship\ndescription: |\n  a\u{1b}b")),
        ["invalid_yaml"]
    );
}

#[test]
fn the_characters_yaml_forbids_are_refused_and_nel_is_read() {
    for forbidden in ['\u{7f}', '\u{80}', '\u{9f}', '\u{fffe}', '\u{ffff}'] {
        let check = ship(&format!("name: ship\ndescription: a{forbidden}b"));
        assert_eq!(
            codes(&check),
            ["invalid_yaml"],
            "U+{:04X}",
            u32::from(forbidden)
        );
    }
    let check = ship("name: ship\ndescription: a\u{85}b");
    assert!(check.errors.is_empty());
    assert_eq!(check.description.as_deref(), Some("a\u{85}b"));
}

#[test]
fn an_escaped_nul_in_a_double_quoted_scalar_still_decodes() {
    let check = ship("name: ship\ndescription: \"a\\0b\"");
    assert!(check.errors.is_empty());
    assert_eq!(check.description.as_deref(), Some("a\u{0}b"));
}
