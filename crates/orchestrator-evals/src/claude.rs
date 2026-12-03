//! The live tier's agent: the real Claude Code binary, its version, and the owner's Anthropic API key from the macOS keychain.
//! The key is read into memory once per run. It reaches the daemon and the judge through their environments, and the record
//! gate refuses any record that carries it.

use crate::model::{Error, Result, Secret};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The keychain tool that ships with macOS. The key is read only through it.
const SECURITY: &str = "/usr/bin/security";
/// The system directories, which a child process gets as its PATH.
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// The environment variable that carries the key to the agent and the judge.
pub const KEY_ENV: &str = "ANTHROPIC_API_KEY";
/// The prefix of every Anthropic API key. A keychain item without it is refused, so no other secret passes as the key.
pub const KEY_PREFIX: &str = "sk-ant-";

/// The owner's home directory. Its login keychain holds the key, and the sandbox denies its `~/.claude`.
pub fn owner_home() -> Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
        Error::Message("HOME is not set, so the owner's keychain cannot be found".into())
    })
}

/// The real binary, by canonical path. A `claude` on PATH can be a shim, so the configured path is resolved and never searched.
pub fn program(configured: &Path) -> Result<PathBuf> {
    Ok(fs::canonicalize(configured)?)
}

/// The model selection for a pinned model id. The daemon's Claude catalog offers only the documented aliases, so a live run
/// selects the alias, and an environment variable pins that alias to the id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// The alias that the submission names.
    pub alias: &'static str,
    /// The environment variable that maps the alias to `model`.
    pub env: &'static str,
    /// The pinned model id.
    pub model: String,
}

/// The pin for a Claude model id, which must belong to one of the three aliased families.
pub fn pin(model: &str) -> Result<Pin> {
    let (alias, env) = if model.starts_with("claude-haiku-") {
        ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL")
    } else if model.starts_with("claude-sonnet-") {
        ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL")
    } else if model.starts_with("claude-opus-") {
        ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL")
    } else {
        return Err(Error::Message(format!(
            "the daemon selects Claude models by the opus, sonnet and haiku aliases, so {model} cannot be selected"
        )));
    };
    Ok(Pin {
        alias,
        env,
        model: model.to_owned(),
    })
}

/// `claude --version`, reduced to its number: `2.1.323 (Claude Code)` gives `2.1.323`.
pub fn version(program: &Path, scratch_home: &Path) -> Result<String> {
    let mut command = Command::new(program);
    command
        .arg("--version")
        .env_clear()
        .env("HOME", scratch_home)
        .env("PATH", SYSTEM_PATH)
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        return Err(Error::Message(format!(
            "{} --version exited with {}",
            program.display(),
            output.status
        )));
    }
    text.split_whitespace()
        .find_map(|word| {
            let start = word.find(|c: char| c.is_ascii_digit())?;
            let number: String = word[start..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            number.contains('.').then_some(number)
        })
        .ok_or_else(|| {
            Error::Message(format!(
                "claude --version printed no version: {}",
                text.trim()
            ))
        })
}

/// Reads the owner's API key from the keychain item `service`. The bytes stay in memory, and an item that is missing, refused
/// or not an Anthropic key is reported without its contents.
pub fn api_key(home: &Path, service: &str) -> Result<Secret> {
    let mut command = Command::new(SECURITY);
    command
        .args(["find-generic-password", "-s", service, "-w"])
        .env_clear()
        .env("HOME", home)
        .env("PATH", SYSTEM_PATH)
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(Error::Message(format!(
            "the keychain has no readable item for {service:?}"
        )));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| Error::Message(format!("the keychain item {service:?} is not text")))?;
    let key = text.trim_end_matches(['\r', '\n']);
    if key.len() == KEY_PREFIX.len() || !key.starts_with(KEY_PREFIX) {
        return Err(Error::Message(format!(
            "the keychain item {service:?} is not an Anthropic API key"
        )));
    }
    Ok(Secret(key.to_owned()))
}
