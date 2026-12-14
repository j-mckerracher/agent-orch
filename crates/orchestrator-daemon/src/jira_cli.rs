//! Bounded read/write wrapper around the `twg` Jira CLI for Workflows (DPES-940).
//!
//! Invokes `AGENT_ORCH_TWG_PROGRAM` (default `"twg"`) via argv only, never a shell, with an
//! allowlisted environment (`PATH`, `HOME`, `USERPROFILE`, `XDG_*`, `TWG_AGENT_DEFAULTS=1`)
//! and bounded execution time and stdout.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use orchestrator_git::env_policy::EnvPolicy;
use orchestrator_git::process::{run_bounded, RunError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Environment variable overriding the `twg` executable path (used by tests and custom installs).
pub(crate) const TWG_PROGRAM_VARIABLE: &str = "AGENT_ORCH_TWG_PROGRAM";

const READ_TIMEOUT: Duration = Duration::from_secs(20);
const CREATE_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_STDOUT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JiraProject {
    pub id: String,
    pub key: String,
    pub name: String,
    pub project_type: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JiraProjectsResponse {
    pub site: String,
    pub projects: Vec<JiraProject>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JiraIssueType {
    pub id: String,
    pub name: String,
    pub subtask: bool,
    pub hierarchy_level: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JiraField {
    pub id: String,
    pub key: String,
    pub name: String,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JiraProjectMetadata {
    pub site: String,
    pub project_key: String,
    pub issue_types: Vec<JiraIssueType>,
    pub required_fields: Vec<JiraField>,
}

#[derive(Clone, Debug)]
pub(crate) struct CreateJiraItemRequest<'a> {
    pub site: Option<&'a str>,
    pub project_key: &'a str,
    pub issue_type: &'a str,
    pub summary: &'a str,
    pub description: &'a str,
    pub creation_marker: &'a str,
    pub parent_key: Option<&'a str>,
    pub priority: Option<&'a str>,
    pub labels: &'a [String],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CreatedJiraItem {
    pub site: String,
    pub key: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JiraCliError {
    NotAvailable,
    Timeout,
    InvalidInput(&'static str),
    CommandFailed(String),
    BadResponse(&'static str),
}

impl JiraCliError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotAvailable => {
                "The twg CLI is not installed or not on PATH. Install twg and sign in before using Jira workflows.".to_owned()
            }
            Self::Timeout => "The twg Jira command timed out.".to_owned(),
            Self::InvalidInput(msg) => (*msg).to_owned(),
            Self::CommandFailed(msg) => msg.clone(),
            Self::BadResponse(msg) => format!("Unexpected response from twg Jira CLI ({msg})."),
        }
    }
}

pub(crate) struct TwgJiraCli {
    program: PathBuf,
    env: EnvPolicy,
    read_timeout: Duration,
    create_timeout: Duration,
}

impl TwgJiraCli {
    pub(crate) fn from_env() -> Self {
        let program = std::env::var_os(TWG_PROGRAM_VARIABLE)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| OsString::from("twg"));
        Self::with_program(PathBuf::from(program))
    }

    pub(crate) fn with_program(program: PathBuf) -> Self {
        Self {
            program,
            env: EnvPolicy::with_names(std::iter::empty::<&str>()),
            read_timeout: READ_TIMEOUT,
            create_timeout: CREATE_TIMEOUT,
        }
    }

    fn run_json(&self, args: &[String], timeout: Duration) -> Result<Value, JiraCliError> {
        let mut env = self.env.filter(std::env::vars_os());
        env.push((OsString::from("TWG_AGENT_DEFAULTS"), OsString::from("1")));
        let cwd = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .unwrap_or_else(std::env::temp_dir);

        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .envs(env)
            .args(args)
            .current_dir(cwd);

        let output = run_bounded(&mut command, timeout, MAX_STDOUT_BYTES).map_err(|err| match err {
            RunError::Spawn(e) if e.kind() == std::io::ErrorKind::NotFound => {
                JiraCliError::NotAvailable
            }
            RunError::Spawn(_) => JiraCliError::CommandFailed("Failed to start twg CLI.".to_owned()),
            RunError::Timeout => JiraCliError::Timeout,
            RunError::Failed(code) => {
                JiraCliError::CommandFailed(format!("twg CLI execution failed ({code})."))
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
                "Jira CLI authentication required. Run `twg auth login` and try again.".to_owned()
            } else if lower.contains("404") || lower.contains("not found") {
                "Requested Jira project or work item was not found.".to_owned()
            } else {
                format!("Jira CLI command failed (exit code {code}). Check daemon logs for details.")
            };
            return Err(JiraCliError::CommandFailed(message));
        }

        serde_json::from_slice(&output.stdout).map_err(|_| JiraCliError::BadResponse("invalid_json"))
    }

    pub(crate) fn list_projects(&self) -> Result<JiraProjectsResponse, JiraCliError> {
        let args = vec![
            "jira".to_owned(),
            "space".to_owned(),
            "list".to_owned(),
            "-o".to_owned(),
            "json".to_owned(),
            "--output-summary".to_owned(),
            "none".to_owned(),
        ];
        let payload = self.run_json(&args, self.read_timeout)?;
        let site = extract_site(&payload);
        let raw_projects = payload
            .pointer("/data/projects")
            .or_else(|| payload.pointer("/data/values"))
            .or_else(|| payload.get("data").filter(|v| v.is_array()))
            .or_else(|| payload.get("projects"))
            .and_then(Value::as_array)
            .ok_or(JiraCliError::BadResponse("missing_projects"))?;

        let mut projects = Vec::with_capacity(raw_projects.len());
        for entry in raw_projects {
            let key = entry
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if key.is_empty() {
                continue;
            }
            let id = value_as_string(entry.get("id")).unwrap_or_else(|| key.clone());
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&key)
                .to_owned();
            let project_type = entry
                .get("projectTypeKey")
                .or_else(|| entry.get("project_type"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            projects.push(JiraProject {
                id,
                key,
                name,
                project_type,
            });
        }
        Ok(JiraProjectsResponse { site, projects })
    }

    pub(crate) fn project_metadata(
        &self,
        project_key: &str,
        issue_type: Option<&str>,
    ) -> Result<JiraProjectMetadata, JiraCliError> {
        validate_project_key(project_key)?;
        let types_args = vec![
            "jira".to_owned(),
            "space".to_owned(),
            "issue-types".to_owned(),
            "--id-or-key".to_owned(),
            project_key.to_owned(),
            "-o".to_owned(),
            "json".to_owned(),
            "--output-summary".to_owned(),
            "none".to_owned(),
        ];
        let types_payload = self.run_json(&types_args, self.read_timeout)?;
        let mut site = extract_site(&types_payload);

        let raw_types = types_payload
            .pointer("/data/issueTypes")
            .or_else(|| types_payload.pointer("/data/issue_types"))
            .or_else(|| types_payload.get("data").filter(|v| v.is_array()))
            .or_else(|| types_payload.get("issueTypes"))
            .or_else(|| types_payload.get("issue_types"))
            .and_then(Value::as_array)
            .ok_or(JiraCliError::BadResponse("missing_issue_types"))?;

        let mut issue_types = Vec::with_capacity(raw_types.len());
        for entry in raw_types {
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if name.is_empty() {
                continue;
            }
            let id = value_as_string(entry.get("id")).unwrap_or_else(|| name.clone());
            let subtask = entry
                .get("subtask")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let hierarchy_level = entry
                .get("hierarchyLevel")
                .or_else(|| entry.get("hierarchy_level"))
                .and_then(Value::as_i64);
            issue_types.push(JiraIssueType {
                id,
                name,
                subtask,
                hierarchy_level,
            });
        }

        let target_type = issue_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                issue_types
                    .iter()
                    .find(|t| !t.subtask)
                    .or_else(|| issue_types.first())
                    .map(|t| t.name.clone())
            });

        let mut required_fields = Vec::new();
        if let Some(target_type) = target_type {
            let fields_args = vec![
                "jira".to_owned(),
                "workitem".to_owned(),
                "field".to_owned(),
                "create-metadata".to_owned(),
                "--space".to_owned(),
                project_key.to_owned(),
                "--type".to_owned(),
                target_type,
                "-o".to_owned(),
                "json".to_owned(),
                "--output-summary".to_owned(),
                "none".to_owned(),
            ];
            let fields_payload = self.run_json(&fields_args, self.read_timeout)?;
            if site.is_empty() {
                site = extract_site(&fields_payload);
            }
            required_fields = parse_required_fields(&fields_payload);
        }

        Ok(JiraProjectMetadata {
            site,
            project_key: project_key.to_owned(),
            issue_types,
            required_fields,
        })
    }

    pub(crate) fn create_item(
        &self,
        req: &CreateJiraItemRequest<'_>,
    ) -> Result<CreatedJiraItem, JiraCliError> {
        validate_project_key(req.project_key)?;
        if req.issue_type.trim().is_empty() {
            return Err(JiraCliError::InvalidInput("Issue type is required."));
        }
        if req.summary.trim().is_empty() {
            return Err(JiraCliError::InvalidInput("Summary is required."));
        }

        let mut args = vec![
            "jira".to_owned(),
            "workitem".to_owned(),
            "create".to_owned(),
            "--space".to_owned(),
            req.project_key.to_owned(),
            "--type".to_owned(),
            req.issue_type.trim().to_owned(),
            "--summary".to_owned(),
            req.summary.trim().to_owned(),
            "--description".to_owned(),
            req.description.to_owned(),
            "--description-format".to_owned(),
            "markdown".to_owned(),
        ];
        if let Some(site) = req.site.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--site".to_owned());
            args.push(site.to_owned());
        }
        if let Some(parent) = req.parent_key.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--parent".to_owned());
            args.push(parent.to_owned());
        }
        if let Some(priority) = req.priority.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--priority".to_owned());
            args.push(priority.to_owned());
        }
        let non_empty_labels: Vec<&str> = req
            .labels
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if !non_empty_labels.is_empty() {
            args.push("--labels".to_owned());
            args.push(non_empty_labels.join(","));
        }
        args.extend([
            "-y".to_owned(),
            "-o".to_owned(),
            "json".to_owned(),
            "--output-summary".to_owned(),
            "none".to_owned(),
        ]);

        match self.run_json(&args, self.create_timeout) {
            Ok(payload) => parse_created_item(&payload, req.site),
            Err(JiraCliError::Timeout) => {
                // On timeout, reconcile only against the unique per-item creation marker so an
                // older issue with a matching summary can never be misreported as newly created.
                if let Ok(Some(found)) = self.find_created_after_timeout(
                    req.site,
                    req.project_key,
                    req.creation_marker,
                ) {
                    return Ok(found);
                }
                Err(JiraCliError::Timeout)
            }
            Err(err) => Err(err),
        }
    }

    fn find_created_after_timeout(
        &self,
        site: Option<&str>,
        project_key: &str,
        creation_marker: &str,
    ) -> Result<Option<CreatedJiraItem>, JiraCliError> {
        let escaped = escape_jql_string(creation_marker);
        let jql = format!("project = {project_key} AND text ~ \"\\\"{escaped}\\\"\"");
        let mut args = vec![
            "jira".to_owned(),
            "workitem".to_owned(),
            "query".to_owned(),
            "--jql".to_owned(),
            jql,
        ];
        if let Some(site) = site.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--site".to_owned());
            args.push(site.to_owned());
        }
        args.extend([
            "-o".to_owned(),
            "json".to_owned(),
            "--output-summary".to_owned(),
            "none".to_owned(),
        ]);

        let payload = self.run_json(&args, self.read_timeout)?;
        let resolved_site = resolved_site(&payload, site);
        let issues = payload
            .pointer("/data/issues")
            .or_else(|| payload.pointer("/data/items"))
            .or_else(|| payload.get("data").filter(|v| v.is_array()))
            .or_else(|| payload.get("issues"))
            .and_then(Value::as_array);
        let Some(issues) = issues else {
            return Ok(None);
        };
        let matched = issues.iter().find(|item| {
            let desc = item
                .pointer("/fields/description")
                .or_else(|| item.get("description"))
                .and_then(Value::as_str);
            desc.is_some_and(|text| text.contains(creation_marker))
        });
        let Some(item) = matched else {
            return Ok(None);
        };
        let Some(key) = item.get("key").and_then(Value::as_str).filter(|k| !k.is_empty()) else {
            return Ok(None);
        };
        let url = item
            .get("url")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| build_browse_url(&resolved_site, key));
        Ok(Some(CreatedJiraItem {
            site: resolved_site,
            key: key.to_owned(),
            url,
        }))
    }
}

pub(crate) fn validate_project_key(key: &str) -> Result<(), JiraCliError> {
    if key.is_empty()
        || key.len() > 32
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(JiraCliError::InvalidInput("Invalid Jira project key."));
    }
    Ok(())
}

fn escape_jql_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

fn extract_site(payload: &Value) -> String {
    payload
        .pointer("/request/site")
        .or_else(|| payload.pointer("/data/site"))
        .or_else(|| payload.get("site"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn resolved_site(payload: &Value, fallback: Option<&str>) -> String {
    let from_payload = extract_site(payload);
    if !from_payload.is_empty() {
        return from_payload;
    }
    fallback
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn value_as_string(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn build_browse_url(site: &str, key: &str) -> String {
    if site.is_empty() {
        return String::new();
    }
    let host = site
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    format!("https://{host}/browse/{key}")
}

fn parse_created_item(
    payload: &Value,
    fallback_site: Option<&str>,
) -> Result<CreatedJiraItem, JiraCliError> {
    let site = resolved_site(payload, fallback_site);
    let key = payload
        .pointer("/data/key")
        .or_else(|| payload.pointer("/data/issue/key"))
        .or_else(|| payload.get("key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(JiraCliError::BadResponse("missing_created_key"))?
        .to_owned();
    let url = payload
        .pointer("/data/url")
        .or_else(|| payload.pointer("/data/webUrl"))
        .or_else(|| payload.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| build_browse_url(&site, &key));
    Ok(CreatedJiraItem { site, key, url })
}

fn parse_required_fields(payload: &Value) -> Vec<JiraField> {
    let container = payload
        .pointer("/data/fields")
        .or_else(|| payload.pointer("/data/values"))
        .or_else(|| payload.get("data"))
        .or_else(|| payload.get("fields"));

    let mut fields = Vec::new();
    match container {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(field) = parse_field_entry(None, item) {
                    if field.required {
                        fields.push(field);
                    }
                }
            }
        }
        Some(Value::Object(map)) => {
            for (map_key, item) in map {
                if let Some(field) = parse_field_entry(Some(map_key), item) {
                    if field.required {
                        fields.push(field);
                    }
                }
            }
        }
        _ => {}
    }
    fields.sort_by(|a, b| a.key.cmp(&b.key));
    fields
}

fn parse_field_entry(map_key: Option<&str>, item: &Value) -> Option<JiraField> {
    let required = item.get("required").and_then(Value::as_bool).unwrap_or(false);
    let key = item
        .get("key")
        .or_else(|| item.get("fieldId"))
        .and_then(Value::as_str)
        .or(map_key)?
        .trim()
        .to_owned();
    if key.is_empty() {
        return None;
    }
    let id = value_as_string(item.get("id"))
        .or_else(|| value_as_string(item.get("fieldId")))
        .unwrap_or_else(|| key.clone());
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&key)
        .trim()
        .to_owned();
    Some(JiraField {
        id,
        key,
        name,
        required,
    })
}
