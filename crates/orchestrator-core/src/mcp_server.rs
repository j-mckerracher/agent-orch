//! Direct MCP servers: external MCP servers MCAO injects into Claude Code, Codex and GitHub
//! Copilot launches, scoped to the machine or to one project.
//!
//! Pure domain types and validation: no I/O and no clock reads. Header and environment values
//! are secrets. They are stored and handed to a launch, but `Debug` prints them as `[REDACTED]`
//! and the IPC surface returns only their names.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::cli_permission::MAX_PROJECT_CODE_CHARS;

/// Names an external server may not take, compared without regard to ASCII case.
/// Includes `mcao` (the built-in read-only chat server) and Copilot CLI's built-in tool selectors
/// (`read`, `write`, `shell`, `url`, `memory`), which `--allow-tool <name>` would otherwise match.
pub const RESERVED_MCP_SERVER_NAMES: &[&str] = &["mcao", "read", "write", "shell", "url", "memory"];

/// Hosts that may be reached over plain `http://`. Any other host must use `https://`.
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// A header or environment variable. `value` is a secret, so `Debug` never prints it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpKeyValue {
    pub name: String,
    pub value: String,
}

impl fmt::Debug for McpKeyValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpKeyValue")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// How MCAO reaches an external MCP server. Stored as JSON in `mcp_servers.config_json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTransport {
    Http {
        url: String,
        #[serde(default)]
        headers: Vec<McpKeyValue>,
    },
    Sse {
        url: String,
        #[serde(default)]
        headers: Vec<McpKeyValue>,
    },
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: Vec<McpKeyValue>,
    },
}

impl McpTransport {
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Http { .. } => "http",
            Self::Sse { .. } => "sse",
            Self::Stdio { .. } => "stdio",
        }
    }
}

/// Where an MCP server applies: every launch on the machine, or launches for one project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpServerScope {
    Machine,
    Project { id: String },
}

impl McpServerScope {
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Project { .. } => "project",
        }
    }

    /// The project code (`p-xxxxxxxx`) of a project scope; `None` for the machine.
    pub fn project_code(&self) -> Option<&str> {
        match self {
            Self::Machine => None,
            Self::Project { id } => Some(id.as_str()),
        }
    }

    /// Rebuilds a scope from its stored columns. The machine stores an empty project code.
    pub fn from_parts(kind: &str, project_code: &str) -> Option<Self> {
        match (kind, project_code) {
            ("machine", "") => Some(Self::Machine),
            ("project", code) if !code.is_empty() => Some(Self::Project {
                id: code.to_owned(),
            }),
            _ => None,
        }
    }
}

/// Why [`McpServerSpec::validate`] refused a definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpServerRefusal {
    InvalidName,
    ReservedName,
    InvalidUrl,
    InvalidCommand,
    TooManyArgs,
    ArgTooLong,
    InvalidArg,
    InvalidKeyName,
    DuplicateKeyName,
    KeyValueTooLong,
    InvalidKeyValue,
    TooManyKeys,
    InvalidProjectCode,
}

impl McpServerRefusal {
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidName => "invalid_name",
            Self::ReservedName => "reserved_name",
            Self::InvalidUrl => "invalid_url",
            Self::InvalidCommand => "invalid_command",
            Self::TooManyArgs => "too_many_args",
            Self::ArgTooLong => "arg_too_long",
            Self::InvalidArg => "invalid_arg",
            Self::InvalidKeyName => "invalid_key_name",
            Self::DuplicateKeyName => "duplicate_key_name",
            Self::KeyValueTooLong => "key_value_too_long",
            Self::InvalidKeyValue => "invalid_key_value",
            Self::TooManyKeys => "too_many_keys",
            Self::InvalidProjectCode => "invalid_project_code",
        }
    }

    /// A short reason for the person who made the request.
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidName => "Name: 1-64 letters, digits, '-' or '_', first alphanumeric.",
            Self::ReservedName => "That name is reserved for MCAO.",
            Self::InvalidUrl => "URL: https://, or http:// to localhost, 127.0.0.1 or [::1].",
            Self::InvalidCommand => "Command: 1-1024 characters, no control characters.",
            Self::TooManyArgs => "At most 64 arguments per server.",
            Self::ArgTooLong => "Each argument is at most 4096 characters.",
            Self::InvalidArg => "An argument contains a NUL character.",
            Self::InvalidKeyName => "A header or variable name is not valid.",
            Self::DuplicateKeyName => "Duplicate header or variable name.",
            Self::KeyValueTooLong => "A header or variable value is at most 4096 characters.",
            Self::InvalidKeyValue => "A value contains a character that is not allowed.",
            Self::TooManyKeys => "At most 32 headers, or 64 variables, per server.",
            Self::InvalidProjectCode => "Project code: 1-128 characters, trimmed, no controls.",
        }
    }
}

/// A definition to store. The store adds the id and the timestamps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerSpec {
    pub name: String,
    pub transport: McpTransport,
    pub scope: McpServerScope,
    pub enabled: bool,
}

impl McpServerSpec {
    pub fn validate(&self) -> Result<(), McpServerRefusal> {
        validate_name(&self.name)?;
        validate_transport(&self.transport)?;
        match &self.scope {
            McpServerScope::Machine => Ok(()),
            McpServerScope::Project { id } => validate_project_code(id),
        }
    }
}

/// A stored MCP server definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerRecord {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    pub scope: McpServerScope,
    pub enabled: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl McpServerRecord {
    /// True when a launch for `project_code` runs this server: it is enabled and either machine
    /// scoped or scoped to exactly that project.
    pub fn active_for_project(&self, project_code: Option<&str>) -> bool {
        if !self.enabled {
            return false;
        }
        match &self.scope {
            McpServerScope::Machine => true,
            McpServerScope::Project { id } => project_code == Some(id.as_str()),
        }
    }

    /// Header names of an `Http` or `Sse` server. Values are never exposed.
    pub fn redacted_header_names(&self) -> Vec<&str> {
        match &self.transport {
            McpTransport::Http { headers, .. } | McpTransport::Sse { headers, .. } => {
                headers.iter().map(|header| header.name.as_str()).collect()
            }
            McpTransport::Stdio { .. } => Vec::new(),
        }
    }

    /// Environment variable names of a `Stdio` server. Values are never exposed.
    pub fn redacted_env_names(&self) -> Vec<&str> {
        match &self.transport {
            McpTransport::Stdio { env, .. } => env.iter().map(|pair| pair.name.as_str()).collect(),
            McpTransport::Http { .. } | McpTransport::Sse { .. } => Vec::new(),
        }
    }
}

fn validate_name(name: &str) -> Result<(), McpServerRefusal> {
    let well_formed = name.len() <= 64
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !well_formed {
        return Err(McpServerRefusal::InvalidName);
    }
    if RESERVED_MCP_SERVER_NAMES
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(name))
    {
        return Err(McpServerRefusal::ReservedName);
    }
    Ok(())
}

fn validate_transport(transport: &McpTransport) -> Result<(), McpServerRefusal> {
    match transport {
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if !url_allowed(url) {
                return Err(McpServerRefusal::InvalidUrl);
            }
            validate_headers(headers)
        }
        McpTransport::Stdio { command, args, env } => {
            validate_command(command)?;
            validate_args(args)?;
            validate_env(env)
        }
    }
}

/// `https://` to any host, or `http://` to a loopback host only. At most 2048 characters, with no
/// whitespace or control characters, a valid host, and an optional valid TCP port (1..=65535).
fn url_allowed(url: &str) -> bool {
    if url.chars().count() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return is_valid_authority(authority(rest));
    }
    url.strip_prefix("http://")
        .is_some_and(|rest| is_loopback(authority(rest)))
}

/// The host and optional port: the URL text after the scheme, up to the first `/`, `?` or `#`.
fn authority(rest: &str) -> &str {
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// Validates `host[:port]` with no userinfo (`@`), a non-empty host (IPv6 bracketed or host label),
/// and an optional port in `1..=65535`.
fn is_valid_authority(authority: &str) -> bool {
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, rest)) = after_open.split_once(']') else {
            return false;
        };
        if ipv6.is_empty()
            || !ipv6
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return false;
        }
        match rest {
            "" => (ipv6, None),
            _ => match rest.strip_prefix(':') {
                Some(port) => (ipv6, Some(port)),
                None => return false,
            },
        }
    } else if let Some((host, port)) = authority.split_once(':') {
        (host, Some(port))
    } else {
        (authority, None)
    };
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    {
        return false;
    }
    port.is_none_or(is_port)
}

/// `authority` is exactly a loopback host, or that host followed by a valid TCP port.
fn is_loopback(authority: &str) -> bool {
    LOOPBACK_HOSTS
        .iter()
        .any(|&host| match authority.strip_prefix(host) {
            Some("") => true,
            Some(rest) => rest.strip_prefix(':').is_some_and(is_port),
            None => false,
        })
}

fn is_port(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && text.parse::<u16>().is_ok_and(|port| port > 0)
}

fn validate_command(command: &str) -> Result<(), McpServerRefusal> {
    if command.is_empty() || command.chars().count() > 1024 || command.chars().any(char::is_control)
    {
        return Err(McpServerRefusal::InvalidCommand);
    }
    Ok(())
}

fn validate_args(args: &[String]) -> Result<(), McpServerRefusal> {
    if args.len() > 64 {
        return Err(McpServerRefusal::TooManyArgs);
    }
    for arg in args {
        if arg.chars().count() > 4096 {
            return Err(McpServerRefusal::ArgTooLong);
        }
        if arg.contains('\0') {
            return Err(McpServerRefusal::InvalidArg);
        }
    }
    Ok(())
}

fn validate_headers(headers: &[McpKeyValue]) -> Result<(), McpServerRefusal> {
    if headers.len() > 32 {
        return Err(McpServerRefusal::TooManyKeys);
    }
    let mut seen: Vec<String> = Vec::with_capacity(headers.len());
    for header in headers {
        if !is_header_name(&header.name) {
            return Err(McpServerRefusal::InvalidKeyName);
        }
        let lowered = header.name.to_ascii_lowercase();
        if seen.contains(&lowered) {
            return Err(McpServerRefusal::DuplicateKeyName);
        }
        seen.push(lowered);
        validate_value(&header.value, &['\r', '\n', '\0'])?;
    }
    Ok(())
}

fn validate_env(env: &[McpKeyValue]) -> Result<(), McpServerRefusal> {
    if env.len() > 64 {
        return Err(McpServerRefusal::TooManyKeys);
    }
    let mut seen: Vec<&str> = Vec::with_capacity(env.len());
    for pair in env {
        if !is_env_name(&pair.name) {
            return Err(McpServerRefusal::InvalidKeyName);
        }
        if seen.contains(&pair.name.as_str()) {
            return Err(McpServerRefusal::DuplicateKeyName);
        }
        seen.push(&pair.name);
        validate_value(&pair.value, &['\0'])?;
    }
    Ok(())
}

fn validate_value(value: &str, forbidden: &[char]) -> Result<(), McpServerRefusal> {
    if value.chars().count() > 4096 {
        return Err(McpServerRefusal::KeyValueTooLong);
    }
    if value.contains(forbidden) {
        return Err(McpServerRefusal::InvalidKeyValue);
    }
    Ok(())
}

/// RFC 9110 HTTP token (`tchar`), 1 to 128 characters.
fn is_header_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128 && name.bytes().all(is_http_tchar)
}

fn is_http_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// `[A-Za-z_][A-Za-z0-9_]*`, 1 to 128 characters.
fn is_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let starts_ok = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
    starts_ok && name.len() <= 128 && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Non-empty, exactly as trimmed (no surrounding spaces), at most 128 characters, no controls.
fn validate_project_code(code: &str) -> Result<(), McpServerRefusal> {
    if code.is_empty()
        || code.trim() != code
        || code.chars().count() > MAX_PROJECT_CODE_CHARS
        || code.chars().any(char::is_control)
    {
        return Err(McpServerRefusal::InvalidProjectCode);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key_value(name: &str, value: &str) -> McpKeyValue {
        McpKeyValue {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn http(url: &str, headers: Vec<McpKeyValue>) -> McpTransport {
        McpTransport::Http {
            url: url.to_owned(),
            headers,
        }
    }

    fn stdio(command: &str, args: Vec<String>, env: Vec<McpKeyValue>) -> McpTransport {
        McpTransport::Stdio {
            command: command.to_owned(),
            args,
            env,
        }
    }

    fn spec(name: &str, transport: McpTransport) -> McpServerSpec {
        McpServerSpec {
            name: name.to_owned(),
            transport,
            scope: McpServerScope::Machine,
            enabled: true,
        }
    }

    fn in_project(code: &str) -> McpServerSpec {
        McpServerSpec {
            name: "atlassian".to_owned(),
            transport: http("https://example.com/mcp", Vec::new()),
            scope: McpServerScope::Project {
                id: code.to_owned(),
            },
            enabled: true,
        }
    }

    fn refusal(spec: &McpServerSpec) -> McpServerRefusal {
        spec.validate()
            .expect_err("the definition should be refused")
    }

    fn record(scope: McpServerScope, enabled: bool, transport: McpTransport) -> McpServerRecord {
        McpServerRecord {
            id: "mcp-1".to_owned(),
            name: "atlassian".to_owned(),
            transport,
            scope,
            enabled,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn valid_http_sse_and_stdio_definitions_are_accepted() {
        let auth = vec![key_value("Authorization", "Bearer token")];
        let transports = [
            http("https://mcp.atlassian.com/v1/mcp", auth.clone()),
            McpTransport::Sse {
                url: "https://example.com/sse".to_owned(),
                headers: auth,
            },
            stdio(
                "npx",
                vec!["-y".to_owned(), "@example/server".to_owned()],
                vec![key_value("API_TOKEN", "secret")],
            ),
        ];
        for transport in transports {
            assert_eq!(spec("atlassian", transport).validate(), Ok(()));
        }
    }

    #[test]
    fn the_reserved_mcao_name_is_refused_in_any_case() {
        for name in [
            "mcao", "MCAO", "Mcao", "read", "WRITE", "Shell", "url", "memory",
        ] {
            let server = spec(name, http("https://example.com/mcp", Vec::new()));
            assert_eq!(refusal(&server), McpServerRefusal::ReservedName, "{name}");
        }
    }

    #[test]
    fn names_are_ascii_identifiers_of_at_most_64_characters() {
        let too_long = "a".repeat(65);
        for name in [
            "",
            "-leading",
            "has space",
            "dot.name",
            "é",
            too_long.as_str(),
        ] {
            let server = spec(name, http("https://example.com/mcp", Vec::new()));
            assert_eq!(refusal(&server), McpServerRefusal::InvalidName, "{name:?}");
        }
        let longest = "a".repeat(64);
        for name in ["a", "Atlassian_2-prod", longest.as_str()] {
            let server = spec(name, http("https://example.com/mcp", Vec::new()));
            assert_eq!(server.validate(), Ok(()), "{name:?}");
        }
    }

    #[test]
    fn remote_urls_are_https_or_plain_http_to_a_loopback_host() {
        for url in [
            "http://example.com/mcp",
            "http://localhost.evil.com/mcp",
            "http://localhost@evil.com/mcp",
            "http://localhost:80@evil.com/mcp",
            "https://",
            "https://:443/mcp",
            "https://example.com:99999/mcp",
            "https://example.com:0/mcp",
            "https://user@example.com/mcp",
            "https://mcp.example.com/a b",
            "ftp://example.com/mcp",
            "",
        ] {
            let server = spec("remote", http(url, Vec::new()));
            assert_eq!(refusal(&server), McpServerRefusal::InvalidUrl, "{url}");
        }
        for url in [
            "https://mcp.atlassian.com/v1/mcp",
            "http://127.0.0.1:8080/mcp",
            "http://localhost:3000/sse",
            "http://[::1]:9000/mcp",
        ] {
            let server = spec("local", http(url, Vec::new()));
            assert_eq!(server.validate(), Ok(()), "{url}");
        }
    }

    fn with_header(name: &str, value: &str) -> McpServerSpec {
        spec(
            "remote",
            http("https://example.com/mcp", vec![key_value(name, value)]),
        )
    }

    #[test]
    fn header_names_values_and_counts_are_checked() {
        for name in ["", "Bad:Name", "Bad Name", "Tab\tName", "X(Token)", "X/Key"] {
            assert_eq!(
                refusal(&with_header(name, "v")),
                McpServerRefusal::InvalidKeyName,
                "{name:?}"
            );
        }
        let dup_headers = spec(
            "remote",
            http(
                "https://example.com/mcp",
                vec![
                    key_value("Authorization", "Bearer a"),
                    key_value("authorization", "Bearer b"),
                ],
            ),
        );
        assert_eq!(refusal(&dup_headers), McpServerRefusal::DuplicateKeyName);
        let dup_env = spec(
            "local",
            stdio(
                "npx",
                Vec::new(),
                vec![key_value("TOKEN", "a"), key_value("TOKEN", "b")],
            ),
        );
        assert_eq!(refusal(&dup_env), McpServerRefusal::DuplicateKeyName);
        assert_eq!(
            refusal(&with_header(&"H".repeat(129), "v")),
            McpServerRefusal::InvalidKeyName
        );
        assert_eq!(
            refusal(&with_header("Authorization", "Bearer\r\nX-Injected: 1")),
            McpServerRefusal::InvalidKeyValue
        );
        assert_eq!(
            refusal(&with_header("Authorization", &"v".repeat(4097))),
            McpServerRefusal::KeyValueTooLong
        );
        let headers: Vec<McpKeyValue> = (0..33)
            .map(|index| key_value(&format!("H{index}"), "v"))
            .collect();
        assert_eq!(
            refusal(&spec("remote", http("https://example.com/mcp", headers))),
            McpServerRefusal::TooManyKeys
        );
        assert_eq!(with_header(&"H".repeat(128), "v").validate(), Ok(()));
    }

    #[test]
    fn environment_names_are_identifiers() {
        for name in ["", "1BAD", "A-B", "A.B", "A B"] {
            let server = spec(
                "local",
                stdio("server", Vec::new(), vec![key_value(name, "v")]),
            );
            assert_eq!(
                refusal(&server),
                McpServerRefusal::InvalidKeyName,
                "{name:?}"
            );
        }
        let server = spec(
            "local",
            stdio("server", Vec::new(), vec![key_value("_OK_1", "v")]),
        );
        assert_eq!(server.validate(), Ok(()));
    }

    #[test]
    fn stdio_command_and_args_are_bounded() {
        let refused = |command: &str, args: Vec<String>| {
            refusal(&spec("local", stdio(command, args, Vec::new())))
        };
        assert_eq!(refused("", Vec::new()), McpServerRefusal::InvalidCommand);
        assert_eq!(
            refused("npx\nrm", Vec::new()),
            McpServerRefusal::InvalidCommand
        );
        assert_eq!(
            refused("npx", vec!["x".to_owned(); 65]),
            McpServerRefusal::TooManyArgs
        );
        assert_eq!(
            refused("npx", vec!["a\0b".to_owned()]),
            McpServerRefusal::InvalidArg
        );
        assert_eq!(
            refused("npx", vec!["x".repeat(4097)]),
            McpServerRefusal::ArgTooLong
        );
    }

    #[test]
    fn project_codes_are_trimmed_non_empty_and_at_most_128_characters() {
        let too_long = "p".repeat(129);
        for code in [
            "",
            "   ",
            " p-12345678",
            "p-12345678 ",
            "p-1\n",
            too_long.as_str(),
        ] {
            assert_eq!(
                refusal(&in_project(code)),
                McpServerRefusal::InvalidProjectCode,
                "{code:?}"
            );
        }
        assert_eq!(in_project("p-12345678").validate(), Ok(()));
    }

    #[test]
    fn debug_output_never_shows_a_key_value() {
        let pair = key_value("Authorization", "Bearer secret-token");
        assert!(format!("{pair:?}").contains("[REDACTED]"));
        assert!(!format!("{pair:?}").contains("secret-token"));
        let server = record(
            McpServerScope::Machine,
            true,
            http("https://example.com/mcp", vec![pair]),
        );
        assert!(!format!("{server:?}").contains("secret-token"));
    }

    #[test]
    fn the_wire_helpers_expose_key_names_and_never_values() {
        let remote = record(
            McpServerScope::Machine,
            true,
            http(
                "https://example.com/mcp",
                vec![key_value("Authorization", "Bearer secret-token")],
            ),
        );
        assert_eq!(remote.redacted_header_names(), ["Authorization"]);
        assert!(remote.redacted_env_names().is_empty());
        let local = record(
            McpServerScope::Machine,
            true,
            stdio(
                "npx",
                Vec::new(),
                vec![key_value("API_TOKEN", "secret-value")],
            ),
        );
        assert_eq!(local.redacted_env_names(), ["API_TOKEN"]);
        assert!(local.redacted_header_names().is_empty());
    }

    #[test]
    fn active_for_project_needs_enabled_and_a_matching_scope() {
        let project = McpServerScope::Project {
            id: "p-12345678".to_owned(),
        };
        let remote = || http("https://example.com/mcp", Vec::new());
        assert!(record(McpServerScope::Machine, true, remote()).active_for_project(None));
        assert!(
            record(McpServerScope::Machine, true, remote()).active_for_project(Some("p-12345678"))
        );
        assert!(!record(McpServerScope::Machine, false, remote()).active_for_project(None));
        assert!(record(project.clone(), true, remote()).active_for_project(Some("p-12345678")));
        assert!(!record(project.clone(), true, remote()).active_for_project(Some("p-87654321")));
        assert!(!record(project.clone(), true, remote()).active_for_project(None));
        assert!(!record(project, false, remote()).active_for_project(Some("p-12345678")));
    }

    #[test]
    fn scope_and_transport_keep_their_wire_shape_and_round_trip() {
        let scope = McpServerScope::Project {
            id: "p-12345678".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&scope).unwrap(),
            json!({"kind": "project", "id": "p-12345678"})
        );
        let transport = stdio(
            "npx",
            vec!["-y".to_owned()],
            vec![key_value("API_TOKEN", "secret")],
        );
        let stored = serde_json::to_string(&transport).unwrap();
        assert_eq!(
            serde_json::from_str::<McpTransport>(&stored).unwrap(),
            transport
        );
    }
}
