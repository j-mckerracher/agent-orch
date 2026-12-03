//! Local MCP discovery for `mcp_servers.discover`: the external MCP servers that other AI tools on
//! this computer configure, read from their own config files. Nothing is stored. A file that is
//! missing, unreadable or malformed contributes no servers and never fails the reply.
//!
//! A reply names each header and variable a server sets but never gives its value. A URL or
//! command line is shown as the file has it, as `mcp_servers.list` shows a stored one.

use orchestrator_core::mcp_server::RESERVED_MCP_SERVER_NAMES;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Cap each config file read so a huge or corrupt `~/.claude.json` cannot spike daemon memory.
const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

/// One config file to read, and the tool that keeps it.
pub(super) struct ScanSource {
    pub(super) source: &'static str,
    pub(super) label: &'static str,
    pub(super) path: PathBuf,
    /// `path` as a reply shows it, with the home directory written as `~`.
    pub(super) display_path: String,
    pub(super) format: Format,
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    /// JSON, with the servers under the first of these keys that holds an object.
    Json(&'static [&'static str]),
    /// Codex's `config.toml`, with the servers under `mcp_servers`.
    Toml,
}

const MCP_SERVERS: Format = Format::Json(&["mcpServers"]);
const CODEX_SERVERS: &[&str] = &["mcp_servers"];

/// The config file of every tool this reads, where that tool keeps it on this computer. A file
/// whose folder cannot be found (no home directory) is left out.
pub(super) fn default_sources() -> Vec<ScanSource> {
    let home = super::conversation_agent::home_dir();
    let in_home = |relative: &str| home.as_ref().map(|home| home.join(relative));
    let app_config = app_config_dir(home.as_deref());
    let in_app_config = |relative: &str| app_config.as_ref().map(|dir| dir.join(relative));
    let codex_home = env_dir("CODEX_HOME").or_else(|| in_home(".codex"));
    let copilot_home = env_dir("COPILOT_HOME").or_else(|| in_home(".copilot"));
    [
        (
            "claude-code",
            "Claude Code",
            in_home(".claude.json"),
            MCP_SERVERS,
        ),
        (
            "claude-desktop",
            "Claude Desktop",
            in_app_config("Claude/claude_desktop_config.json"),
            MCP_SERVERS,
        ),
        (
            "codex",
            "Codex",
            codex_home.map(|dir| dir.join("config.toml")),
            Format::Toml,
        ),
        (
            "copilot",
            "GitHub Copilot CLI",
            copilot_home.map(|dir| dir.join("mcp-config.json")),
            MCP_SERVERS,
        ),
        ("cursor", "Cursor", in_home(".cursor/mcp.json"), MCP_SERVERS),
        (
            "vscode",
            "VS Code",
            in_app_config("Code/User/mcp.json"),
            Format::Json(&["servers", "mcpServers"]),
        ),
        (
            "windsurf",
            "Windsurf",
            in_home(".codeium/windsurf/mcp_config.json"),
            MCP_SERVERS,
        ),
    ]
    .into_iter()
    .filter_map(|(source, label, path, format)| {
        let path = path?;
        let display_path = shown_path(&path, home.as_deref());
        Some(ScanSource {
            source,
            label,
            path,
            display_path,
            format,
        })
    })
    .collect()
}

/// The folder Claude Desktop and VS Code keep their settings in, on this OS.
fn app_config_dir(home: Option<&Path>) -> Option<PathBuf> {
    if cfg!(windows) {
        env_dir("APPDATA")
    } else if cfg!(target_os = "macos") {
        home.map(|home| home.join("Library/Application Support"))
    } else {
        home.map(|home| home.join(".config"))
    }
}

/// A directory named by an environment variable, when the variable is set and not empty.
fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// `path` with the home directory written as `~`, so a reply does not carry the user's folder.
fn shown_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// The reply: `servers` in source order, and `scanned_sources` with a row per source. `found`
/// says whether the file could be read. A file that does not parse holds no servers.
pub(super) fn discover_from_sources(sources: &[ScanSource]) -> Value {
    let mut servers = Vec::new();
    let mut scanned = Vec::new();
    for source in sources {
        let text = read_bounded(&source.path);
        let found = text.is_ok();
        let found_servers = text
            .map(|text| parse_servers(&text, source.format))
            .unwrap_or_default();
        scanned.push(json!({
            "source": source.source,
            "label": source.label,
            "path": source.display_path,
            "found": found,
            "server_count": found_servers.len(),
        }));
        for (name, transport) in found_servers {
            servers.push(json!({
                "name": name,
                "source": source.source,
                "source_label": source.label,
                "source_path": source.display_path,
                "transport": transport,
            }));
        }
    }
    json!({ "servers": servers, "scanned_sources": scanned })
}

/// The usable servers in one file, each with its transport. Reserved names (`mcao` and built-in
/// tool names) are left out, and so is any entry turned off with `enabled = false`.
fn parse_servers(text: &str, format: Format) -> Vec<(String, Value)> {
    let (root, keys) = match format {
        Format::Json(keys) => (serde_json::from_str::<Value>(text).ok(), keys),
        Format::Toml => (toml_as_json(text), CODEX_SERVERS),
    };
    let Some(table) = root
        .as_ref()
        .and_then(|root| keys.iter().find_map(|key| root.get(*key)?.as_object()))
    else {
        return Vec::new();
    };
    table
        .iter()
        .filter(|(name, _)| {
            !RESERVED_MCP_SERVER_NAMES
                .iter()
                .any(|reserved| name.eq_ignore_ascii_case(reserved))
        })
        .filter_map(|(name, entry)| Some((name.clone(), transport(entry.as_object()?)?)))
        .collect()
}

/// Reads up to `MAX_CONFIG_BYTES` from `path`; files larger than the cap return `Err` so the
/// scanner skips them rather than parsing truncated JSON/TOML.
fn read_bounded(path: &Path) -> std::io::Result<String> {
    let file = File::open(path)?;
    let mut buf = Vec::new();
    let n = file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut buf)?;
    if n as u64 > MAX_CONFIG_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "config file exceeds size limit",
        ));
    }
    String::from_utf8(buf).map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

/// Codex's TOML as a JSON value, so one walk reads every format.
fn toml_as_json(text: &str) -> Option<Value> {
    serde_json::to_value(toml::from_str::<toml::Table>(text).ok()?).ok()
}

/// The transport an entry describes, with header and variable names only. `None` when the entry
/// is turned off or has neither a URL nor a command.
fn transport(entry: &Map<String, Value>) -> Option<Value> {
    if entry.get("enabled").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    if let Some(url) = non_empty(entry, "url") {
        let kind = match entry.get("type").and_then(Value::as_str) {
            Some("sse") => "sse",
            _ => "http",
        };
        let header_names = names(entry, &["headers", "http_headers", "env_http_headers"]);
        return Some(json!({ "kind": kind, "url": url, "header_names": header_names }));
    }
    let command = non_empty(entry, "command")?;
    let args: Vec<&str> = entry
        .get("args")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let env_names = names(entry, &["env", "env_vars"]);
    Some(json!({ "kind": "stdio", "command": command, "args": args, "env_names": env_names }))
}

/// A string field that is present and not empty.
fn non_empty<'a>(entry: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// The distinct names under `keys`, sorted: the keys of an object and the strings of an array.
fn names(entry: &Map<String, Value>, keys: &[&str]) -> BTreeSet<String> {
    keys.iter()
        .filter_map(|key| entry.get(*key))
        .flat_map(|value| match value {
            Value::Object(map) => map.keys().cloned().collect::<Vec<_>>(),
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}
