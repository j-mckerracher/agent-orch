//! Application Default Credentials and the ID token the control API verifies.
//!
//! An authorized_user credential refreshes into a cloud-platform access token. That token asks IAM
//! Credentials for an ID token for the invoker service account, audience = the control origin. The
//! ID token is the only bearer sent to the control API.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::transport::{self, Method};

pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const IAM_URL: &str = "https://iamcredentials.googleapis.com";
const ADC_FILE: &str = "application_default_credentials.json";
const ADC_UNUSABLE: &str = "Application Default Credentials could not be used; sign in once with gcloud auth application-default login, or point GOOGLE_APPLICATION_CREDENTIALS at an authorized_user file";
const SERVICE_ACCOUNT_KEYS: &str = "service account key files are not supported by this client yet; use an authorized_user credential";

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
