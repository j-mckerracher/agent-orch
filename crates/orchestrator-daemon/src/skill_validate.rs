//! SKILL.md frontmatter validation with the verdicts and error codes of skills-ref
//! (agentskills commit 83021e2). The YAML subset is the one strictyaml accepts for frontmatter.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SkillIssue {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillCheck {
    /// The frontmatter `name` exactly as parsed (not trimmed), when it is a string.
    pub(crate) name: Option<String>,
    /// The frontmatter `description` exactly as parsed, when it is a string.
    pub(crate) description: Option<String>,
    /// Empty means valid. Includes `unexpected_fields`, which does not block install.
    pub(crate) errors: Vec<SkillIssue>,
}

impl SkillCheck {
    /// True unless every error is `unexpected_fields`, which skills-ref reports as invalid
    /// but does not block install.
    pub(crate) fn blocks_install(&self) -> bool {
        self.errors
            .iter()
            .any(|issue| issue.code != "unexpected_fields")
    }
}

const ALLOWED_FIELDS: [&str; 6] = [
    "allowed-tools",
    "compatibility",
    "description",
    "license",
    "metadata",
    "name",
];
const MAX_NAME_CHARS: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 1024;
const MAX_COMPATIBILITY_CHARS: usize = 500;
/// Deeper nesting is rejected instead of overflowing the stack.
const MAX_DEPTH: usize = 100;

/// SKILL.md, then skill.md. `exists` follows symlinks, as skills-ref does.
pub(crate) fn find_skill_md(folder: &Path) -> Option<PathBuf> {
    ["SKILL.md", "skill.md"]
        .iter()
        .map(|name| folder.join(name))
        .find(|path| path.exists())
}

/// Mirrors skills-ref `validate` for one skill folder.
pub(crate) fn check_skill_folder(folder: &Path) -> SkillCheck {
    check_skill_folder_within(folder, None)
}

/// The largest SKILL.md that is read. A staged folder is capped at 5 MiB, so every skill that can
/// be installed can be checked.
const MAX_SKILL_MD_BYTES: u64 = 5 * 1024 * 1024;

/// As `check_skill_folder`. With `within`, the SKILL.md must resolve inside that folder, links
/// included, and it is not read otherwise.
pub(crate) fn check_skill_folder_within(folder: &Path, within: Option<&Path>) -> SkillCheck {
    let Some(path) = find_skill_md(folder) else {
        return parse_failure("missing_skill_md", "Missing required file: SKILL.md");
    };
    let Some(dir_name) = folder.file_name().and_then(|name| name.to_str()) else {
        return unreadable("folder name is not valid UTF-8".to_owned());
    };
    let path = match within {
        None => path,
        Some(within) => match resolve_within(&path, within) {
            Some(resolved) => resolved,
            None => {
                return parse_failure(
                    "skill_md_outside_root",
                    "SKILL.md links or resolves outside its plugin folder, so it is not read",
                );
            }
        },
    };
    let bytes = match read_skill_md(&path) {
        Ok(bytes) => bytes,
        Err(check) => return check,
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return unreadable("stream did not contain valid UTF-8".to_owned());
    };
    // Python's read_text in universal-newline mode.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    check_skill_text(&text, dir_name)
}

/// The canonical path of `path` when it resolves inside the folder `within`. A path that cannot be
/// resolved is outside.
fn resolve_within(path: &Path, within: &Path) -> Option<PathBuf> {
    let resolved = fs::canonicalize(path).ok()?;
    let folder = fs::canonicalize(within).ok()?;
    resolved.starts_with(folder).then_some(resolved)
}

/// The bytes of a SKILL.md that is a regular file no larger than `MAX_SKILL_MD_BYTES`. The type is
/// checked before any read, since a FIFO or a device can block the read or never end it.
fn read_skill_md(path: &Path) -> Result<Vec<u8>, SkillCheck> {
    let meta = fs::metadata(path).map_err(|error| unreadable(error.to_string()))?;
    if !meta.is_file() {
        return Err(parse_failure(
            "skill_md_not_regular",
            "SKILL.md is not a regular file, so it is not read",
        ));
    }
    // One byte past the limit shows the file is too large, so no more than that is read.
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_SKILL_MD_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| unreadable(error.to_string()))?;
    if bytes.len() as u64 > MAX_SKILL_MD_BYTES {
        return Err(parse_failure(
            "skill_md_too_large",
            format!("SKILL.md is larger than {MAX_SKILL_MD_BYTES} bytes, so it is not read"),
        ));
    }
    Ok(bytes)
}

/// Parses and validates decoded, newline-normalized SKILL.md text for a folder named `dir_name`.
pub(crate) fn check_skill_text(text: &str, dir_name: &str) -> SkillCheck {
    if !text.starts_with("---") {
        return parse_failure(
            "no_frontmatter",
            "SKILL.md must start with YAML frontmatter (---)",
        );
    }
    let parts: Vec<&str> = text.splitn(3, "---").collect();
    if parts.len() < 3 {
        return parse_failure(
            "unclosed_frontmatter",
            "SKILL.md frontmatter not properly closed with ---",
        );
    }
    let frontmatter = parts[1].strip_prefix('\u{feff}').unwrap_or(parts[1]);
    match parse_yaml(frontmatter) {
        Err(reason) => parse_failure(
            "invalid_yaml",
            format!("Invalid YAML in frontmatter: {reason}"),
        ),
        Ok(Node::Map(entries)) => validate_metadata(&entries, dir_name),
        Ok(_) => parse_failure(
            "frontmatter_not_mapping",
            "SKILL.md frontmatter must be a YAML mapping",
        ),
    }
}

fn parse_failure(code: &'static str, message: impl Into<String>) -> SkillCheck {
    SkillCheck {
        name: None,
        description: None,
        errors: vec![issue(code, message)],
    }
}

fn unreadable(reason: String) -> SkillCheck {
    parse_failure("unreadable", format!("SKILL.md cannot be read: {reason}"))
}

fn issue(code: &'static str, message: impl Into<String>) -> SkillIssue {
    SkillIssue {
        code,
        message: message.into(),
    }
}

fn validate_metadata(entries: &[(String, Node)], dir_name: &str) -> SkillCheck {
    let mut errors = Vec::new();

    let mut extra: Vec<&str> = entries
        .iter()
        .map(|(key, _)| key.as_str())
        .filter(|key| !ALLOWED_FIELDS.contains(key))
        .collect();
    if !extra.is_empty() {
        extra.sort_unstable();
        let allowed = ALLOWED_FIELDS.map(|field| format!("'{field}'")).join(", ");
        errors.push(issue(
            "unexpected_fields",
            format!(
                "Unexpected fields in frontmatter: {}. Only [{allowed}] are allowed.",
                extra.join(", ")
            ),
        ));
    }

    match field(entries, "name") {
        None => errors.push(issue(
            "missing_name",
            "Missing required field in frontmatter: name",
        )),
        Some(Node::Str(raw)) if !py_strip(raw).is_empty() => {
            check_name(raw, dir_name, &mut errors);
        }
        Some(_) => errors.push(issue(
            "name_empty",
            "Field 'name' must be a non-empty string",
        )),
    }

    match field(entries, "description") {
        None => errors.push(issue(
            "missing_description",
            "Missing required field in frontmatter: description",
        )),
        Some(Node::Str(raw)) if !py_strip(raw).is_empty() => {
            let chars = raw.chars().count();
            if chars > MAX_DESCRIPTION_CHARS {
                errors.push(issue(
                    "description_too_long",
                    format!(
                        "Description exceeds {MAX_DESCRIPTION_CHARS} character limit ({chars} chars)"
                    ),
                ));
            }
        }
        Some(_) => errors.push(issue(
            "description_empty",
            "Field 'description' must be a non-empty string",
        )),
    }

    match field(entries, "compatibility") {
        None => {}
        Some(Node::Str(raw)) => {
            let chars = raw.chars().count();
            if chars > MAX_COMPATIBILITY_CHARS {
                errors.push(issue(
                    "compatibility_too_long",
                    format!(
                        "Compatibility exceeds {MAX_COMPATIBILITY_CHARS} character limit ({chars} chars)"
                    ),
                ));
            }
        }
        Some(_) => errors.push(issue(
            "compatibility_not_string",
            "Field 'compatibility' must be a string",
        )),
    }

    SkillCheck {
        name: string_field(entries, "name"),
        description: string_field(entries, "description"),
        errors,
    }
}

fn check_name(raw: &str, dir_name: &str, errors: &mut Vec<SkillIssue>) {
    let name: String = py_strip(raw).nfkc().collect();
    let chars = name.chars().count();
    if chars > MAX_NAME_CHARS {
        errors.push(issue(
            "name_too_long",
            format!("Skill name '{name}' exceeds {MAX_NAME_CHARS} character limit ({chars} chars)"),
        ));
    }
    if name != name.to_lowercase() {
        errors.push(issue(
            "name_not_lowercase",
            format!("Skill name '{name}' must be lowercase"),
        ));
    }
    if name.starts_with('-') || name.ends_with('-') {
        errors.push(issue(
            "name_bad_hyphen",
            "Skill name cannot start or end with a hyphen",
        ));
    }
    if name.contains("--") {
        errors.push(issue(
            "name_double_hyphen",
            "Skill name cannot contain consecutive hyphens",
        ));
    }
    if !name.chars().all(is_name_char) {
        errors.push(issue(
            "name_bad_character",
            format!(
                "Skill name '{name}' contains invalid characters. Only letters, digits, and hyphens are allowed."
            ),
        ));
    }
    let dir: String = dir_name.nfkc().collect();
    if dir != name {
        errors.push(issue(
            "name_mismatch",
            format!("Directory name '{dir_name}' must match skill name '{name}'"),
        ));
    }
}

/// Python's `isalnum()` (categories L and N) or `-`.
fn is_name_char(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '-';
    }
    static LETTER_OR_NUMBER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}]$").expect("static pattern is valid"));
    LETTER_OR_NUMBER.is_match(c.encode_utf8(&mut [0; 4]))
}

/// Python's `str.strip()` with no arguments: Unicode whitespace plus U+001C..=U+001F.
fn py_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn field<'a>(entries: &'a [(String, Node)], key: &str) -> Option<&'a Node> {
    entries
        .iter()
        .find(|(k, _)| k.as_str() == key)
        .map(|(_, value)| value)
}

fn string_field(entries: &[(String, Node)], key: &str) -> Option<String> {
    match field(entries, key) {
        Some(Node::Str(value)) => Some(value.clone()),
        _ => None,
    }
}

/// A parsed YAML node. Scalars are always strings, as in strictyaml.
#[derive(Debug)]
enum Node {
    Str(String),
    Seq,
    Map(Vec<(String, Node)>),
}

impl Node {
    fn empty() -> Node {
        Node::Str(String::new())
    }
}

struct Line {
    indent: usize,
    /// The line after its leading spaces. Empty for blank lines.
    text: String,
}

struct Parser {
    lines: Vec<Line>,
    next: usize,
    depth: usize,
    /// Whether the text ends with a newline. Decides the final newline of a block scalar
    /// that runs to the end of the input.
    terminated: bool,
}

/// A character YAML forbids in a stream, as ruamel.yaml reads it under strictyaml: C0 controls
/// except tab, line feed and carriage return; DEL; C1 controls except NEL; U+FFFE and U+FFFF.
/// Surrogates cannot occur in a Rust string. An escape such as `\0` is two ASCII characters, so it
/// is not raw.
fn is_forbidden_yaml_char(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00..=0x08
            | 0x0B
            | 0x0C
            | 0x0E..=0x1F
            | 0x7F
            | 0x80..=0x84
            | 0x86..=0x9F
            | 0xFFFE
            | 0xFFFF
    )
}

/// Parses frontmatter text as the strictyaml subset. The error is a short reason.
fn parse_yaml(text: &str) -> Result<Node, &'static str> {
    if text.chars().any(is_forbidden_yaml_char) {
        return Err("a character YAML does not allow");
    }
    let mut lines = split_lines(text);
    if let Some(end) = lines
        .iter()
        .position(|line| line.indent == 0 && line.text.trim_end_matches(' ') == "...")
    {
        if lines[end + 1..].iter().any(|line| !is_idle(&line.text)) {
            return Err("content after the document end marker");
        }
        if lines[..end].iter().all(|line| is_idle(&line.text)) {
            return Err("the document is empty before its end marker");
        }
        lines.truncate(end);
    }
    let mut parser = Parser {
        lines,
        next: 0,
        depth: 0,
        terminated: text.is_empty() || text.ends_with('\n'),
    };
    let node = parser.block(-1, false)?;
    parser.skip_idle();
    if parser.next < parser.lines.len() {
        return Err("unexpected indentation or content");
    }
    Ok(node)
}

fn split_lines(text: &str) -> Vec<Line> {
    let mut parts: Vec<&str> = text.split('\n').collect();
    // The empty piece after a final newline is not a line.
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    parts
        .into_iter()
        .map(|raw| {
            let text = raw.trim_start_matches(' ');
            Line {
                indent: raw.len() - text.len(),
                text: text.to_owned(),
            }
        })
        .collect()
}

/// Blank or comment-only line.
fn is_idle(text: &str) -> bool {
    text.is_empty() || text.starts_with('#')
}

fn is_dash(text: &str) -> bool {
    text == "-" || text.starts_with("- ") || text.starts_with("-\t")
}

/// Rejects the indicators that cannot start a value or key.
fn check_start(text: &str) -> Result<(), &'static str> {
    let bytes = text.as_bytes();
    let followed_by_space = matches!(bytes.get(1), None | Some(b' ' | b'\t'));
    match bytes.first() {
        Some(b'[' | b']' | b'{' | b'}' | b',' | b'@' | b'`' | b'%' | b'&' | b'*' | b'!')
        | Some(b'|' | b'>') => Err("indicator cannot start a plain or quoted value"),
        Some(b'-' | b'?' | b':') if followed_by_space => {
            Err("sequence, key or mapping indicator in this position")
        }
        _ => Ok(()),
    }
}

/// Splits a mapping line into its key and the text after the colon. `None` when the line
/// is not a key line.
fn split_key(text: &str) -> Result<Option<(String, String)>, &'static str> {
    if text.starts_with('\t') {
        return Err("tab in indentation");
    }
    let bytes = text.as_bytes();
    if bytes.first() == Some(&b':') && matches!(bytes.get(1), None | Some(b' ' | b'\t')) {
        return Ok(Some((String::new(), text[1..].to_owned())));
    }
    match bytes.first() {
        Some(b'|' | b'>') => return Ok(None),
        Some(&quote @ (b'"' | b'\'')) => {
            let mut buf = String::new();
            let mut keep = 0;
            let Segment::Closed(end) =
                scan_quoted(text, 1, char::from(quote), &mut buf, &mut keep)?
            else {
                return Ok(None);
            };
            let rest = text[end..].trim_start_matches(' ');
            return Ok(rest
                .strip_prefix(':')
                .filter(|after| after.is_empty() || after.starts_with([' ', '\t']))
                .map(|after| (buf, after.to_owned())));
        }
        _ => {}
    }
    check_start(text)?;
    for (i, ch) in text.char_indices() {
        match ch {
            '\t' => return Err("tab in a plain scalar"),
            '#' if i > 0 && bytes[i - 1] == b' ' => return Ok(None),
            ':' if matches!(bytes.get(i + 1), None | Some(b' ' | b'\t')) => {
                return Ok(Some((
                    text[..i].trim_end_matches(' ').to_owned(),
                    text[i + 1..].to_owned(),
                )));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// One line of a plain scalar, without trailing spaces, and whether a comment ended it.
fn plain_piece(text: &str) -> Result<(&str, bool), &'static str> {
    let bytes = text.as_bytes();
    for (i, ch) in text.char_indices() {
        match ch {
            '\t' => return Err("tab in a plain scalar"),
            '#' if i > 0 && bytes[i - 1] == b' ' => {
                return Ok((text[..i].trim_end_matches(' '), true));
            }
            ':' if matches!(bytes.get(i + 1), None | Some(b' ' | b'\t')) => {
                return Err("mapping values are not allowed here");
            }
            _ => {}
        }
    }
    Ok((text.trim_end_matches(' '), false))
}

/// Folds the non-empty lines of a folded block scalar.
fn fold(lines: &[String]) -> String {
    let mut out = String::new();
    let mut prev_more: Option<bool> = None;
    let mut blanks = 0;
    for line in lines {
        if line.is_empty() {
            blanks += 1;
            continue;
        }
        // A line indented past the content keeps its line breaks.
        let more = line.starts_with([' ', '\t']);
        match prev_more {
            None => out.push_str(&"\n".repeat(blanks)),
            Some(prev) if prev || more => out.push_str(&"\n".repeat(blanks + 1)),
            Some(_) if blanks == 0 => out.push(' '),
            Some(_) => out.push_str(&"\n".repeat(blanks)),
        }
        out.push_str(line);
        prev_more = Some(more);
        blanks = 0;
    }
    out
}

/// Escape decoding inside a double-quoted scalar. Returns the character and the index after it.
fn decode_escape(text: &str, at: usize) -> Result<(char, usize), &'static str> {
    let code = text[at..]
        .chars()
        .next()
        .ok_or("unterminated escape sequence")?;
    let digits = match code {
        'x' => 2,
        'u' => 4,
        'U' => 8,
        _ => 0,
    };
    if digits > 0 {
        let start = at + 1;
        let hex = text
            .get(start..start + digits)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("invalid hexadecimal escape")?;
        let value = u32::from_str_radix(hex, 16).map_err(|_| "invalid hexadecimal escape")?;
        let decoded = match char::from_u32(value) {
            Some(ch) => ch,
            // strictyaml keeps lone surrogates; a Rust string cannot, so use U+FFFD.
            None if (0xD800..=0xDFFF).contains(&value) => '\u{fffd}',
            None => return Err("escape is not a Unicode code point"),
        };
        return Ok((decoded, start + digits));
    }
    let decoded = match code {
        '0' => '\0',
        'a' => '\u{7}',
        'b' => '\u{8}',
        't' | '\t' => '\t',
        'n' => '\n',
        'v' => '\u{b}',
        'f' => '\u{c}',
        'r' => '\r',
        'e' => '\u{1b}',
        ' ' | '"' | '/' | '\\' => code,
        'N' => '\u{85}',
        '_' => '\u{a0}',
        'L' => '\u{2028}',
        'P' => '\u{2029}',
        _ => return Err("unknown escape sequence"),
    };
    Ok((decoded, at + code.len_utf8()))
}

enum Segment {
    /// The closing quote; holds the index after it.
    Closed(usize),
    /// The line ended first. `joined` means a backslash joins the next line.
    Break { joined: bool },
}

/// Scans quoted text from `start`, appending decoded characters to `buf`. `keep` is set to
/// the length of `buf` after each significant character, so trailing spaces at a line break
/// can be dropped.
fn scan_quoted(
    text: &str,
    start: usize,
    quote: char,
    buf: &mut String,
    keep: &mut usize,
) -> Result<Segment, &'static str> {
    let mut i = start;
    while let Some(ch) = text[i..].chars().next() {
        let next = i + ch.len_utf8();
        i = next;
        if quote == '\'' && ch == '\'' {
            if text[next..].starts_with('\'') {
                buf.push('\'');
                *keep = buf.len();
                i = next + 1;
            } else {
                return Ok(Segment::Closed(next));
            }
            continue;
        }
        if quote == '"' {
            match ch {
                '"' => return Ok(Segment::Closed(next)),
                '\\' if next == text.len() => return Ok(Segment::Break { joined: true }),
                '\\' => {
                    let (decoded, end) = decode_escape(text, next)?;
                    buf.push(decoded);
                    *keep = buf.len();
                    i = end;
                    continue;
                }
                _ => {}
            }
        }
        buf.push(ch);
        if ch != ' ' && ch != '\t' {
            *keep = buf.len();
        }
    }
    Ok(Segment::Break { joined: false })
}

impl Parser {
    fn skip_idle(&mut self) {
        while self
            .lines
            .get(self.next)
            .is_some_and(|line| is_idle(&line.text))
        {
            self.next += 1;
        }
    }

    /// Parses the node that starts at the next content line. Content at `owner` or less is
    /// empty, except a block header or (with `flush_ok`) a sequence at the owner's indent.
    fn block(&mut self, owner: isize, flush_ok: bool) -> Result<Node, &'static str> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("nesting is too deep");
        }
        let node = self.block_node(owner, flush_ok)?;
        self.depth -= 1;
        Ok(node)
    }

    fn block_node(&mut self, owner: isize, flush_ok: bool) -> Result<Node, &'static str> {
        self.skip_idle();
        let Some(line) = self.lines.get(self.next) else {
            return Ok(Node::empty());
        };
        let indent = line.indent as isize;
        let text = line.text.clone();
        let header = text.starts_with(['|', '>']);
        if indent < owner || (indent == owner && !(header || (flush_ok && is_dash(&text)))) {
            return Ok(Node::empty());
        }
        if is_dash(&text) {
            return self.sequence(indent);
        }
        if split_key(&text)?.is_some() {
            return self.mapping(indent);
        }
        self.next += 1;
        self.inline(&text, owner)
    }

    fn sequence(&mut self, indent: isize) -> Result<Node, &'static str> {
        loop {
            self.skip_idle();
            let Some(line) = self.lines.get(self.next) else {
                break;
            };
            let line_indent = line.indent as isize;
            if line_indent < indent {
                break;
            }
            if line_indent > indent {
                return Err("sequence entry is misaligned");
            }
            if !is_dash(&line.text) {
                break;
            }
            let text = line.text.clone();
            let after = &text[1..];
            if after.starts_with('\t') {
                return Err("tab after a sequence indicator");
            }
            let spaces = after.len() - after.trim_start_matches(' ').len();
            let rest = &after[spaces..];
            if rest.is_empty() || rest.starts_with('#') {
                self.next += 1;
            } else {
                // The entry's content becomes a line of its own, at its column.
                self.lines[self.next] = Line {
                    indent: line_indent as usize + 1 + spaces,
                    text: rest.to_owned(),
                };
            }
            self.block(indent, false)?;
        }
        Ok(Node::Seq)
    }

    fn mapping(&mut self, indent: isize) -> Result<Node, &'static str> {
        let mut entries: Vec<(String, Node)> = Vec::new();
        loop {
            self.skip_idle();
            let Some(line) = self.lines.get(self.next) else {
                break;
            };
            let line_indent = line.indent as isize;
            if line_indent < indent {
                break;
            }
            if line_indent > indent {
                return Err("mapping entry is misaligned");
            }
            let text = line.text.clone();
            let Some((key, rest)) = split_key(&text)? else {
                return Err("expected a mapping key");
            };
            if entries.iter().any(|(existing, _)| *existing == key) {
                return Err("duplicate mapping key");
            }
            self.next += 1;
            let value = self.map_value(&rest, indent)?;
            entries.push((key, value));
        }
        Ok(Node::Map(entries))
    }

    fn map_value(&mut self, rest: &str, indent: isize) -> Result<Node, &'static str> {
        if rest.starts_with('\t') {
            return Err("tab after a mapping colon");
        }
        let value = rest.trim_start_matches(' ');
        if value.is_empty() || value.starts_with('#') {
            return self.block(indent, true);
        }
        self.inline(value, indent)
    }

    /// Parses a scalar that starts on the current line, at `text`. Continuation lines follow.
    fn inline(&mut self, text: &str, owner: isize) -> Result<Node, &'static str> {
        match text.as_bytes().first() {
            Some(b'|' | b'>') => self.block_scalar(text, owner).map(Node::Str),
            Some(b'"' | b'\'') => self.quoted(text).map(Node::Str),
            _ => {
                check_start(text)?;
                self.plain(text, owner).map(Node::Str)
            }
        }
    }

    fn plain(&mut self, first: &str, owner: isize) -> Result<String, &'static str> {
        let (piece, mut comment) = plain_piece(first)?;
        let mut out = piece.to_owned();
        while !comment {
            let mut j = self.next;
            while self.lines.get(j).is_some_and(|line| line.text.is_empty()) {
                j += 1;
            }
            let blanks = j - self.next;
            let Some(line) = self.lines.get(j) else {
                break;
            };
            if line.text.starts_with('\t') {
                return Err("tab in a continuation line");
            }
            if line.indent as isize <= owner || line.text.starts_with('#') {
                break;
            }
            let (piece, ended) = plain_piece(&line.text)?;
            if blanks == 0 {
                out.push(' ');
            } else {
                out.push_str(&"\n".repeat(blanks));
            }
            out.push_str(piece);
            comment = ended;
            self.next = j + 1;
        }
        Ok(out)
    }

    /// Parses a quoted scalar whose first line starts with the quote. Continuation lines may
    /// have any indentation.
    fn quoted(&mut self, text: &str) -> Result<String, &'static str> {
        let quote = if text.starts_with('"') { '"' } else { '\'' };
        let mut buf = String::new();
        let mut current = text.to_owned();
        let mut start = 1;
        loop {
            let mut keep = buf.len();
            match scan_quoted(&current, start, quote, &mut buf, &mut keep)? {
                Segment::Closed(end) => {
                    let suffix = current[end..].trim_start_matches(' ');
                    if !suffix.is_empty() && !suffix.starts_with('#') {
                        return Err("content after a closing quote");
                    }
                    return Ok(buf);
                }
                Segment::Break { joined } => {
                    if !joined {
                        buf.truncate(keep);
                    }
                    let mut blanks = 0;
                    loop {
                        let Some(line) = self.lines.get(self.next) else {
                            return Err("unclosed quoted scalar");
                        };
                        self.next += 1;
                        let content = line.text.trim_start_matches([' ', '\t']);
                        if content.is_empty() {
                            blanks += 1;
                        } else {
                            current = content.to_owned();
                            break;
                        }
                    }
                    if !joined && blanks == 0 {
                        buf.push(' ');
                    } else {
                        buf.push_str(&"\n".repeat(blanks));
                    }
                    start = 0;
                }
            }
        }
    }

    /// Parses a literal (`|`) or folded (`>`) block scalar. `header` is the header line's text.
    fn block_scalar(&mut self, header: &str, owner: isize) -> Result<String, &'static str> {
        let bytes = header.as_bytes();
        let mut chomp = None;
        let mut digit = None;
        let mut i = 1;
        while let Some(&b) = bytes.get(i) {
            match b {
                b'+' | b'-' if chomp.is_none() => chomp = Some(b),
                b'1'..=b'9' if digit.is_none() => digit = Some(usize::from(b - b'0')),
                _ => break,
            }
            i += 1;
        }
        let tail = &header[i..];
        if !tail.is_empty() {
            let rest = tail.trim_start_matches(' ');
            if !tail.starts_with(' ') || !(rest.is_empty() || rest.starts_with('#')) {
                return Err("invalid block scalar header");
            }
        }

        let content_indent = match digit {
            Some(digit) => Some(owner.max(0) as usize + digit),
            None => self.lines[self.next..]
                .iter()
                .find(|line| !line.text.is_empty())
                .map(|line| line.indent)
                .filter(|&indent| indent as isize > owner),
        };
        let mut body: Vec<String> = Vec::new();
        while let Some(line) = self.lines.get(self.next) {
            match content_indent {
                Some(c) if line.indent >= c || line.text.is_empty() => {
                    let extra = " ".repeat(line.indent.saturating_sub(c));
                    body.push(format!("{extra}{}", line.text));
                }
                _ if line.text.is_empty() => body.push(String::new()),
                _ => break,
            }
            self.next += 1;
        }

        let last = body
            .iter()
            .rposition(|line| !line.is_empty())
            .map_or(0, |p| p + 1);
        let trail = body.len() - last;
        let mut out = if header.starts_with('|') {
            body[..last].join("\n")
        } else {
            fold(&body[..last])
        };
        if chomp == Some(b'-') {
            return Ok(out);
        }
        // The last line of the input has no line break when the input lacks a final newline.
        let final_unterminated = !self.terminated && self.next >= self.lines.len();
        if last > 0 && (trail > 0 || !final_unterminated) {
            out.push('\n');
        }
        if chomp == Some(b'+') {
            let kept = trail - usize::from(final_unterminated && trail > 0);
            out.push_str(&"\n".repeat(kept));
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "skill_validate_tests.rs"]
mod tests;
