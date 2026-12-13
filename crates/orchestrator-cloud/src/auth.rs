//! Application Default Credentials and the ID token the control API verifies.
//!
//! With an invoker service account, an authorized_user credential refreshes into a cloud-platform access
//! token, and IAM Credentials mints an ID token for the invoker, audience = the control origin. Without an
//! invoker, the caller's own gcloud sign-in prints the ID token. The ID token is the only bearer sent to the
//! control API.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use orchestrator_git::process::{run_bounded, RunError};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::transport::{self, Method};

pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const IAM_URL: &str = "https://iamcredentials.googleapis.com";
const ADC_FILE: &str = "application_default_credentials.json";
const ADC_UNUSABLE: &str = "Application Default Credentials could not be used; sign in once with gcloud auth application-default login, or point GOOGLE_APPLICATION_CREDENTIALS at an authorized_user file";
const SERVICE_ACCOUNT_KEYS: &str = "service account key files are not supported by this client yet; use an authorized_user credential";
/// The gcloud program override. It names the executable outright, ahead of PATH and the SDK folders.
const GCLOUD_OVERRIDE: &str = "AGENT_ORCH_GCLOUD";
const GCLOUD_TIMEOUT: Duration = Duration::from_secs(30);
const GCLOUD_LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// A token is about a kilobyte, so a larger answer is not one. The cap keeps a misbehaving gcloud from filling memory.
const GCLOUD_MAX_OUTPUT: usize = 16 * 1024;
const GCLOUD_MISSING: &str = "gcloud was not found; install the Google Cloud SDK or set AGENT_ORCH_GCLOUD to its path, then run gcloud auth login";
const NO_GCLOUD_TOKEN: &str =
    "gcloud did not issue an identity token; run gcloud auth login, then try again";

/// The refresh grant from an authorized_user credential file. Debug output never shows its secrets.
pub struct AuthorizedUser {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

impl AuthorizedUser {
    pub fn new(client_id: &str, client_secret: &str, refresh_token: &str) -> Self {
        Self {
            client_id: client_id.to_owned(),
            client_secret: client_secret.to_owned(),
            refresh_token: refresh_token.to_owned(),
        }
    }
}

impl std::fmt::Debug for AuthorizedUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthorizedUser { .. }")
    }
}

/// Where Application Default Credentials live: GOOGLE_APPLICATION_CREDENTIALS first, then the gcloud
/// config directory (CLOUDSDK_CONFIG, else %APPDATA%\gcloud on Windows or ~/.config/gcloud elsewhere).
pub fn default_adc_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS") {
        return Ok(PathBuf::from(path));
    }
    let no_profile = || {
        Error::Credentials(
            "no user profile directory to look for Application Default Credentials".to_owned(),
        )
    };
    let config_dir = match std::env::var_os("CLOUDSDK_CONFIG") {
        Some(dir) => PathBuf::from(dir),
        None if cfg!(windows) => {
            PathBuf::from(std::env::var_os("APPDATA").ok_or_else(no_profile)?).join("gcloud")
        }
        None => PathBuf::from(std::env::var_os("HOME").ok_or_else(no_profile)?)
            .join(".config")
            .join("gcloud"),
    };
    Ok(config_dir.join(ADC_FILE))
}

#[derive(Deserialize)]
struct CredentialFile {
    #[serde(rename = "type")]
    kind: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
}

/// Reads an authorized_user credential file. Errors never name the path or echo the file contents.
pub fn load_authorized_user(path: &Path) -> Result<AuthorizedUser> {
    let unusable = || Error::Credentials(ADC_UNUSABLE.to_owned());
    let bytes = std::fs::read(path).map_err(|_| unusable())?;
    let file: CredentialFile = serde_json::from_slice(&bytes).map_err(|_| unusable())?;
    match file.kind.as_deref() {
        Some("authorized_user") => {}
        Some("service_account") => {
            return Err(Error::Credentials(SERVICE_ACCOUNT_KEYS.to_owned()));
        }
        _ => return Err(unusable()),
    }
    match (file.client_id, file.client_secret, file.refresh_token) {
        (Some(client_id), Some(client_secret), Some(refresh_token))
            if !client_id.is_empty() && !client_secret.is_empty() && !refresh_token.is_empty() =>
        {
            Ok(AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
            })
        }
        _ => Err(unusable()),
    }
}

/// Refreshes the grant into an access token. The production endpoint is fixed in `Endpoints::google`.
pub fn access_token(agent: &ureq::Agent, token_url: &str, user: &AuthorizedUser) -> Result<String> {
    let form = transport::form(&[
        ("grant_type", "refresh_token"),
        ("client_id", user.client_id.as_str()),
        ("client_secret", user.client_secret.as_str()),
        ("refresh_token", user.refresh_token.as_str()),
    ]);
    let reply = transport::send(
        agent,
        Method::Post,
        token_url,
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Accept", "application/json"),
        ],
        form.as_bytes(),
    )?;
    let token = reply
        .body
        .as_ref()
        .and_then(|body| body.get("access_token"))
        .and_then(Value::as_str);
    match token {
        Some(token) if reply.status == 200 => Ok(transport::bearer(token)?.to_owned()),
        _ if reply.status == 429 || (500..=599).contains(&reply.status) => Err(Error::Http {
            status: reply.status,
            code: format!("http_{}", reply.status),
            message: "the token endpoint is temporarily unavailable".to_owned(),
            retryable: true,
        }),
        _ => Err(Error::Credentials(
            "the token endpoint did not issue an access token; sign in again with gcloud auth application-default login".to_owned(),
        )),
    }
}

/// Mints an ID token for the invoker service account with audience = the control origin. The IAM
/// call carries the access token. The returned value is checked for compact JWS shape.
pub fn id_token(
    agent: &ureq::Agent,
    iam_url: &str,
    access: &str,
    audience: &str,
    invoker: &str,
) -> Result<String> {
    if !is_invoker(invoker) {
        return Err(Error::Refused(
            "the invoker must be a service account email".to_owned(),
        ));
    }
    let url = format!("{iam_url}/v1/projects/-/serviceAccounts/{invoker}:generateIdToken");
    let authorization = format!("Bearer {}", transport::bearer(access)?);
    let body = serde_json::to_vec(&json!({"audience": audience, "includeEmail": true}))
        .map_err(|_| Error::Local("the token request could not be encoded".to_owned()))?;
    let reply = transport::send(
        agent,
        Method::Post,
        &url,
        &[
            ("Authorization", authorization.as_str()),
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
        ],
        &body,
    )?;
    if reply.status != 200 {
        return Err(reply.refusal());
    }
    let token = reply
        .body
        .as_ref()
        .and_then(|body| body.get("token"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if is_compact_jws(token) {
        Ok(token.to_owned())
    } else {
        Err(Error::Credentials(
            "generateIdToken returned no ID token".to_owned(),
        ))
    }
}

/// A service account email as IAM names it: `[a-z][a-z0-9-]{4,62}@<project>.iam.gserviceaccount.com`.
/// The value lands in a URL path, so anything else is refused before the call.
pub fn is_invoker(value: &str) -> bool {
    value
        .split_once('@')
        .and_then(|(name, domain)| Some((name, domain.strip_suffix(".iam.gserviceaccount.com")?)))
        .is_some_and(|(name, project)| is_label(name) && is_label(project))
}

fn is_label(value: &str) -> bool {
    let mut bytes = value.bytes();
    (5..=63).contains(&value.len())
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Three non-empty base64url segments, as a compact JWS has.
pub fn is_compact_jws(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
}

/// The ID token of the caller's own gcloud sign-in, for the control API. gcloud refuses `--audiences` for a user
/// account, so this token carries gcloud's own audience, not the control origin.
pub fn gcloud_identity_token() -> Result<String> {
    run_gcloud_identity_token(&gcloud_program())
}

pub(crate) fn run_gcloud_identity_token(program: &Path) -> Result<String> {
    let mut command = Command::new(program);
    command.args(["auth", "print-identity-token", "--quiet"]);
    match run_bounded(&mut command, GCLOUD_TIMEOUT, GCLOUD_MAX_OUTPUT) {
        Ok(output) if output.status.success() => parse_identity_token(&output.stdout),
        Err(RunError::Timeout) => Err(Error::NoAnswer),
        Ok(_) | Err(RunError::Failed(_)) => Err(no_gcloud_token()),
        Err(RunError::Spawn(_)) => Err(Error::Credentials(GCLOUD_MISSING.to_owned())),
    }
}

/// The credential store to update with a browser sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcloudLoginMode {
    Cli,
    ApplicationDefault,
}

/// A browser sign-in failure. No variant carries child process output.
#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum GcloudLoginError {
    #[error("gcloud could not be started")]
    Unavailable,
    #[error("Google Cloud sign-in timed out")]
    TimedOut,
    #[error("gcloud did not complete sign-in")]
    Failed,
}

/// Opens a browser for Google Cloud sign-in and waits for gcloud to finish. The process
/// output is discarded, and gcloud writes credentials to its own configured store.
pub fn gcloud_login(mode: GcloudLoginMode) -> Result<(), GcloudLoginError> {
    let mut command = Command::new(gcloud_program());
    // Omit the account so gcloud opens a fresh OAuth flow rather than reusing saved credentials.
    let subcommand: &[&str] = match mode {
        GcloudLoginMode::Cli => &["auth", "login"],
        GcloudLoginMode::ApplicationDefault => &["auth", "application-default", "login"],
    };
    command
        .args(subcommand)
        .args(["--quiet", "--launch-browser"]);
    match run_bounded(&mut command, GCLOUD_LOGIN_TIMEOUT, GCLOUD_MAX_OUTPUT) {
        Ok(output) if output.status.success() => Ok(()),
        Err(RunError::Spawn(_)) => Err(GcloudLoginError::Unavailable),
        Err(RunError::Timeout) => Err(GcloudLoginError::TimedOut),
        Ok(_) | Err(RunError::Failed(_)) => Err(GcloudLoginError::Failed),
    }
}

/// The token gcloud printed, with its surrounding whitespace trimmed. Anything that is not a compact JWS is
/// refused, and the output is never echoed into the error.
pub fn parse_identity_token(stdout: &[u8]) -> Result<String> {
    std::str::from_utf8(stdout)
        .ok()
        .map(str::trim)
        .filter(|token| is_compact_jws(token))
        .map(str::to_owned)
        .ok_or_else(no_gcloud_token)
}

fn no_gcloud_token() -> Error {
    Error::Credentials(NO_GCLOUD_TOKEN.to_owned())
}

/// `AGENT_ORCH_GCLOUD` when set, else the first `gcloud` on PATH, else the first one in the standard SDK folders.
/// A desktop-launched daemon often inherits a PATH with neither.
fn gcloud_program() -> PathBuf {
    locate_gcloud(
        std::env::var_os(GCLOUD_OVERRIDE).filter(|value| !value.is_empty()),
        std::env::var_os("PATH").as_deref(),
        &sdk_install_dirs(),
        cfg!(windows),
    )
}

/// The first existing gcloud in preference order. A bare name found nowhere is returned as it is, so the spawn
/// reports it missing.
pub(crate) fn locate_gcloud(
    explicit: Option<OsString>,
    path: Option<&OsStr>,
    install_dirs: &[PathBuf],
    windows: bool,
) -> PathBuf {
    if let Some(explicit) = explicit {
        return PathBuf::from(explicit);
    }
    let name = if windows { "gcloud.cmd" } else { "gcloud" };
    path.into_iter()
        .flat_map(std::env::split_paths)
        .chain(install_dirs.iter().cloned())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn sdk_install_dirs() -> Vec<PathBuf> {
    if cfg!(windows) {
        ["LOCALAPPDATA", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(std::env::var_os)
            .filter(|base| !base.is_empty())
            .map(|base| PathBuf::from(base).join(r"Google\Cloud SDK\google-cloud-sdk\bin"))
            .collect()
    } else {
        std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join("google-cloud-sdk/bin"))
            .into_iter()
            .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
            .collect()
    }
}
