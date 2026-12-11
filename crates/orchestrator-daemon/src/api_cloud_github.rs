//! DPES-1292 S7: the GitHub user-authorization calls over IPC. Each call is one controller call, made
//! from the daemon with the same bearer as every `cloud.*` call. The daemon keeps no token and no device
//! code: the controller holds both. A refusal travels as the controller's typed code, so the desktop
//! keys on the code and never on a sentence. With the controller's GitHub source off its GitHub routes
//! are not mounted: status answers `available: false`, and the other calls refuse `github_source_off`.

use orchestrator_cloud::github::GrantStatus;
use orchestrator_cloud::Error as CloudError;
use orchestrator_ipc::RpcError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::cloud::{cloud_error, connect, not_configured};
use super::*;

/// The controller codes on the GitHub routes. Each passes through unchanged, so the desktop keys on it.
const CONTROLLER_CODES: [&str; 11] = [
    "github_not_connected",
    "github_authorization_expired",
    "github_account_mismatch",
    "github_app_not_installed",
    "github_unreachable",
    "github_rate_limited",
    "github_unexpected_response",
    "github_not_mapped",
    "github_flow_unknown",
    "github_grant_busy",
    "unavailable",
];

/// The detail for a controller whose GitHub source is off, so none of its GitHub routes are mounted.
pub(super) const SOURCE_OFF: &str = "github_source_off";
/// Why a status answer is unavailable.
const REASON_SOURCE_OFF: &str = "source_off";
const REASON_NOT_CONFIGURED: &str = "cloud_not_configured";
/// The longest flow id the daemon forwards. The controller's ids are 22 URL-safe characters.
const MAX_FLOW_ID_LEN: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowParams {
    flow_id: String,
}

/// The status answer. `reason` is set only when the feature is unavailable here.
#[derive(Serialize)]
struct StatusAnswer<'a> {
    available: bool,
    reason: Option<&'static str>,
    connected: bool,
    login: Option<&'a str>,
    refresh_expires_at: Option<&'a str>,
}

impl DaemonApi {
    /// `cloud.github.connect`: starts a device authorization. The answer holds the code and where to enter it.
    pub(super) fn cloud_github_connect(&self, params: Value) -> Result<Value, RpcError> {
        parse_params::<NoParams>(params)?;
        let client = connect(&self.config.cloud)?;
        let authorization = client.github_start().map_err(github_error)?;
        to_value(&authorization)
    }

    /// `cloud.github.poll`: one poll of the flow. The controller enforces the interval, and a poll that
    /// comes early gets `pending` without a GitHub call.
    pub(super) fn cloud_github_poll(&self, params: Value) -> Result<Value, RpcError> {
        let params: FlowParams = parse_params(params)?;
        check_flow_id(&params.flow_id)?;
        let client = connect(&self.config.cloud)?;
        let poll = client.github_poll(&params.flow_id).map_err(github_error)?;
        to_value(&poll)
    }

    /// `cloud.github.status`: whether GitHub sign-in is available here, and the connected login. An
    /// unavailable feature is an answer, not a refusal, so the desktop can show it as such.
    pub(super) fn cloud_github_status(&self, params: Value) -> Result<Value, RpcError> {
        parse_params::<NoParams>(params)?;
        let client = match connect(&self.config.cloud) {
            Ok(client) => client,
            Err(error) if error == not_configured() => {
                return unavailable(REASON_NOT_CONFIGURED);
            }
            Err(error) => return Err(error),
        };
        match client.github_status() {
            Ok(grant) => {
                self.config.cloud_dispatch_hold.clear();
                status_answer(&grant)
            }
            Err(error) if is_source_off(&error) => {
                self.config.cloud_dispatch_hold.clear();
                unavailable(REASON_SOURCE_OFF)
            }
            Err(error) => Err(github_error(error)),
        }
    }

    /// `cloud.github.disconnect`: revokes the grant's live tokens at GitHub, then deletes the grant.
    pub(super) fn cloud_github_disconnect(&self, params: Value) -> Result<Value, RpcError> {
        parse_params::<NoParams>(params)?;
        let client = connect(&self.config.cloud)?;
        let revocation = client.github_disconnect().map_err(github_error)?;
        to_value(&revocation)
    }
}

/// The IPC failure for a GitHub authorization call. A controller code, or the switch-off answer, travels
/// as the detail. Anything else takes the cloud mapping.
pub(super) fn github_error(error: CloudError) -> RpcError {
    if is_source_off(&error) {
        return RpcError::InvalidParamsDetail(SOURCE_OFF.to_owned());
    }
    if let CloudError::Http { code, .. } = &error {
        if CONTROLLER_CODES.contains(&code.as_str()) {
            return RpcError::InvalidParamsDetail(code.clone());
        }
    }
    cloud_error(error)
}

/// Whether the controller answered a GitHub route as unmounted (`github_source_off`), as tagged by
/// `orchestrator_cloud::Client::github_control`. An IAM 404 (`http_404`) or a typed 404 such as
/// `github_flow_unknown` is a different answer.
pub(super) fn is_source_off(error: &CloudError) -> bool {
    matches!(error, CloudError::Http { status: 404, code, .. } if code.as_str() == SOURCE_OFF)
}

/// The status answer for a grant. It holds the login and expiry only, never a token or an account id.
pub(super) fn status_answer(grant: &GrantStatus) -> Result<Value, RpcError> {
    let answer = match grant {
        GrantStatus::Disconnected => StatusAnswer {
            available: true,
            reason: None,
            connected: false,
            login: None,
            refresh_expires_at: None,
        },
        GrantStatus::Connected(grant) => StatusAnswer {
            available: true,
            reason: None,
            connected: true,
            login: Some(grant.login.as_str()),
            refresh_expires_at: Some(grant.refresh_expires_at.as_str()),
        },
    };
    to_value(&answer)
}

fn unavailable(reason: &'static str) -> Result<Value, RpcError> {
    to_value(&StatusAnswer {
        available: false,
        reason: Some(reason),
        connected: false,
        login: None,
        refresh_expires_at: None,
    })
}

fn to_value<T: Serialize>(answer: &T) -> Result<Value, RpcError> {
    serde_json::to_value(answer).map_err(|error| internal("cloud", &error))
}

/// A flow id is the controller's URL-safe token. Anything else is refused before the controller sees it.
pub(super) fn check_flow_id(flow_id: &str) -> Result<(), RpcError> {
    let url_safe = flow_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !flow_id.is_empty() && flow_id.len() <= MAX_FLOW_ID_LEN && url_safe {
        Ok(())
    } else {
        Err(RpcError::InvalidParams)
    }
}
