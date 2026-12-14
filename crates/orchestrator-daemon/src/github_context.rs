//! Bounded read-only GitHub code context fetcher for Workflows (DPES-940).
//!
//! Uses `AGENT_ORCH_GH_PROGRAM` (default `"gh"`) with argv-only invocation, no shell, and the
//! same allowlisted environment as [`orchestrator_git::github::GhCli`]. Never clones, writes,
//! or executes arbitrary commands.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use orchestrator_git::env_policy::EnvPolicy;
use orchestrator_git::github::{gh_env_policy, GH_PROGRAM_VARIABLE};
use orchestrator_git::process::{run_bounded, RunError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_STDOUT_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 5;
const MAX_FILE_CONTENT_BYTES: usize = 16 * 1024;
const MAX_REPO_PART_LEN: usize = 100;
const MAX_PATH_LEN: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GitHubContextFile {
    pub path: String,
    pub content: String,
    pub url: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GitHubCodeContext {
    pub repo: String,
    pub default_branch: String,
    pub commit_sha: String,
    pub files: Vec<GitHubContextFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GitHubContextError {
    NotAvailable,
    Timeout,
    InvalidInput(&'static str),
    CommandFailed(String),
    BadResponse(&'static str),
}

impl GitHubContextError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotAvailable => {
                "The gh CLI is not installed or not on PATH. Install gh and sign in to fetch GitHub code context.".to_owned()
            }
            Self::Timeout => "The gh API request timed out.".to_owned(),
            Self::InvalidInput(msg) => (*msg).to_owned(),
            Self::CommandFailed(msg) => msg.clone(),
            Self::BadResponse(msg) => format!("Unexpected response from gh API ({msg})."),
        }
    }
}

pub(crate) struct GitHubContextCli {
    program: PathBuf,
    env: EnvPolicy,
    timeout: Duration,
}

impl GitHubContextCli {
    pub(crate) fn from_env() -> Self {
        let program = std::env::var_os(GH_PROGRAM_VARIABLE)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| OsString::from("gh"));
        Self::with_program(PathBuf::from(program))
    }

    pub(crate) fn with_program(program: PathBuf) -> Self {
        Self {
            program,
            env: gh_env_policy(),
            timeout: FETCH_TIMEOUT,
        }
    }

    fn run_api(&self, endpoint: &str) -> Result<Value, GitHubContextError> {
        let mut env = self.env.filter(std::env::vars_os());
        env.push((OsString::from("GH_PROMPT_DISABLED"), OsString::from("1")));
        env.push((OsString::from("NO_COLOR"), OsString::from("1")));
        let cwd = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .unwrap_or_else(std::env::temp_dir);

        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .envs(env)
            .args(["api", endpoint])
            .current_dir(cwd);

        let output =
            run_bounded(&mut command, self.timeout, MAX_STDOUT_BYTES).map_err(|err| match err {
                RunError::Spawn(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    GitHubContextError::NotAvailable
                }
                RunError::Spawn(_) => {
                    GitHubContextError::CommandFailed("Failed to start gh CLI.".to_owned())
                }
                RunError::Timeout => GitHubContextError::Timeout,
                RunError::Failed(code) => {
                    GitHubContextError::CommandFailed(format!("gh CLI execution failed ({code})."))
                }
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let code = output.status.code().unwrap_or(-1);
            let lower = stderr.to_ascii_lowercase();
            let message = if lower.contains("401")
                || lower.contains("403")
                || lower.contains("unauthorized")
                || lower.contains("not logged in")
                || lower.contains("auth login")
                || lower.contains("authentication")
            {
                "GitHub CLI authentication required. Run `gh auth login` and try again.".to_owned()
            } else if lower.contains("404") || lower.contains("not found") {
                "Requested GitHub repository or file path was not found.".to_owned()
            } else {
                format!(
                    "GitHub CLI command failed (exit code {code}). Check daemon logs for details."
                )
            };
            return Err(GitHubContextError::CommandFailed(message));
        }

        serde_json::from_slice(&output.stdout)
            .map_err(|_| GitHubContextError::BadResponse("invalid_json"))
    }

    pub(crate) fn fetch_context(
        &self,
        repo: &str,
        paths: &[String],
    ) -> Result<GitHubCodeContext, GitHubContextError> {
        let (owner, name) = validate_repo(repo)?;
        let normalized_repo = format!("{owner}/{name}");
        let mut validated_paths = Vec::with_capacity(paths.len().min(MAX_FILES));
        for raw in paths.iter().take(MAX_FILES) {
            validated_paths.push(validate_relative_path(raw)?);
        }

        let repo_payload = self.run_api(&format!("repos/{owner}/{name}"))?;
        let default_branch = repo_payload
            .get("default_branch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains("..") && !s.contains('?') && !s.contains('#'))
            .ok_or(GitHubContextError::BadResponse("missing_default_branch"))?
            .to_owned();

        let commit_payload =
            self.run_api(&format!("repos/{owner}/{name}/commits/{default_branch}"))?;
        let commit_sha = commit_payload
            .get("sha")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit()))
            .ok_or(GitHubContextError::BadResponse("missing_commit_sha"))?
            .to_owned();

        let mut files = Vec::with_capacity(validated_paths.len());
        for path in validated_paths {
            let endpoint = format!("repos/{owner}/{name}/contents/{path}?ref={commit_sha}");
            let file_payload = self.run_api(&endpoint)?;
            let encoded = file_payload
                .get("content")
                .and_then(Value::as_str)
                .ok_or(GitHubContextError::BadResponse("missing_file_content"))?;
            let compact: String = encoded.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            let decoded = STANDARD
                .decode(compact.as_bytes())
                .map_err(|_| GitHubContextError::BadResponse("invalid_base64"))?;
            let (content, truncated) = bound_utf8(&decoded, MAX_FILE_CONTENT_BYTES);
            let url = format!("https://github.com/{owner}/{name}/blob/{commit_sha}/{path}");
            files.push(GitHubContextFile {
                path,
                content,
                url,
                truncated,
            });
        }

        Ok(GitHubCodeContext {
            repo: normalized_repo,
            default_branch,
            commit_sha,
            files,
        })
    }
}

pub(crate) fn validate_repo(repo: &str) -> Result<(&str, &str), GitHubContextError> {
    let trimmed = repo.trim();
    let mut parts = trimmed.split('/');
    let Some(owner) = parts.next() else {
        return Err(GitHubContextError::InvalidInput(
            "Repository must be in owner/name format.",
        ));
    };
    let Some(name) = parts.next() else {
        return Err(GitHubContextError::InvalidInput(
            "Repository must be in owner/name format.",
        ));
    };
    if parts.next().is_some() || !valid_repo_part(owner) || !valid_repo_part(name) {
        return Err(GitHubContextError::InvalidInput(
            "Repository must be in owner/name format with alphanumeric, '-', '_', or '.' characters.",
        ));
    }
    Ok((owner, name))
}

fn valid_repo_part(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= MAX_REPO_PART_LEN
        && part != "."
        && part != ".."
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub(crate) fn validate_relative_path(raw: &str) -> Result<String, GitHubContextError> {
    let path = raw.trim();
    if path.is_empty()
        || path.len() > MAX_PATH_LEN
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('?')
        || path.contains('#')
        || path.chars().any(char::is_control)
    {
        return Err(GitHubContextError::InvalidInput(
            "File paths must be safe relative paths.",
        ));
    }
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(GitHubContextError::InvalidInput(
                "File paths must be safe relative paths without '..' segments.",
            ));
        }
        segments.push(segment);
    }
    Ok(segments.join("/"))
}

fn bound_utf8(bytes: &[u8], limit: usize) -> (String, bool) {
    if bytes.len() <= limit {
        return (String::from_utf8_lossy(bytes).into_owned(), false);
    }
    let slice = &bytes[..limit];
    let text = String::from_utf8_lossy(slice).into_owned();
    (text, true)
}
