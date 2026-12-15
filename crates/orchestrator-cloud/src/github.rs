//! The controller's GitHub user-authorization routes (DPES-1292 S4): start, poll, status and disconnect.
//!
//! The controller holds the device code and every user token. This client sees the code and URL to
//! show, the poll's status, and the grant's public facts. No token is part of any answer, so none can
//! reach an error or a log.
//!
//! The routes exist only while the controller's GitHub source is on. With it off the controller
//! answers HTTP 404 with no typed envelope, which surfaces as the refusal code `http_404`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::Client;
use crate::error::{Error, Result};
use crate::transport::{encode, retryable_status, Method};

const AUTHORIZATIONS: &str = "/v1/github/authorizations";
const AUTHORIZATION: &str = "/v1/github/authorization";

/// The controller's code and status for a 2xx answer whose shape this client does not know.
const UNEXPECTED_CODE: &str = "github_unexpected_response";
const UNEXPECTED_STATUS: u16 = 502;
/// Dedicated code for an unmounted GitHub route on the controller (distinguished from an IAM 404).
pub const SOURCE_OFF_CODE: &str = "github_source_off";
/// What the owner types at GitHub. The device code stays on the controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authorization {
    pub flow_id: String,
    pub app_slug: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// One poll of a pending flow. `Pending` names the interval the next poll should wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Poll {
    Pending { interval: u64 },
    Connected { login: String, github_user_id: u64 },
    Expired,
    Denied,
}

/// The owner's grant as the controller reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantStatus {
    Disconnected,
    Connected(Grant),
}

/// A connected grant's public facts. A connected answer always carries all three.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub login: String,
    pub github_user_id: u64,
    pub refresh_expires_at: String,
    pub candidate_repairs: bool,
}

/// The disconnect answer. `revoked_at_github` is absent when no grant existed to revoke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    pub connected: bool,
    #[serde(default)]
    pub revoked_at_github: Option<bool>,
}

/// The status answer as it arrives. `GrantStatus::from_wire` checks that a connected answer has its facts.
#[derive(Deserialize)]
struct StatusWire {
    connected: bool,
    #[serde(default)]
    login: Option<String>,
    #[serde(default)]
    github_user_id: Option<u64>,
    #[serde(default)]
    refresh_expires_at: Option<String>,
    #[serde(default)]
    candidate_repairs: bool,
}

impl GrantStatus {
    fn from_wire(wire: StatusWire) -> Result<Self> {
        if !wire.connected {
            return Ok(Self::Disconnected);
        }
        match (wire.login, wire.github_user_id, wire.refresh_expires_at) {
            (Some(login), Some(github_user_id), Some(refresh_expires_at)) => {
                Ok(Self::Connected(Grant {
                    login,
                    github_user_id,
                    refresh_expires_at,
                    candidate_repairs: wire.candidate_repairs,
                }))
            }
            _ => Err(unexpected()),
        }
    }
}

impl Client {
    /// Calls a controller GitHub route, tagging an untyped 404 from the controller itself as
    /// `github_source_off` so an IAM 404 from `Client::control` is never misclassified as source-off.
    fn github_control(&self, method: Method, path: &str) -> Result<Value> {
        let reply = self.control(method, path, &[], None)?;
        match reply.into_body() {
            Ok(body) => Ok(body),
            Err(Error::Http {
                status: 404,
                ref code,
                ..
            }) if code == "http_404" => Err(Error::Http {
                status: 404,
                code: SOURCE_OFF_CODE.to_owned(),
                message: "the controller's GitHub routes are not mounted".to_owned(),
                retryable: false,
            }),
            Err(other) => Err(other),
        }
    }

    /// Starts a device authorization for the owner: `POST /v1/github/authorizations`.
    pub fn github_start(&self) -> Result<Authorization> {
        decode(self.github_control(Method::Post, AUTHORIZATIONS)?)
    }

    /// Polls a pending flow: `POST /v1/github/authorizations/{flow_id}:poll`. The controller answers
    /// `pending` without calling GitHub when the poll comes sooner than the interval.
    pub fn github_poll(&self, flow_id: &str) -> Result<Poll> {
        let path = format!("{AUTHORIZATIONS}/{}:poll", encode(flow_id));
        decode(self.github_control(Method::Post, &path)?)
    }

    /// The owner's grant: `GET /v1/github/authorization`.
    pub fn github_status(&self) -> Result<GrantStatus> {
        let wire: StatusWire = decode(self.github_control(Method::Get, AUTHORIZATION)?)?;
        GrantStatus::from_wire(wire)
    }

    /// Revokes the grant's live tokens at GitHub, then deletes the grant: `DELETE /v1/github/authorization`.
    pub fn github_disconnect(&self) -> Result<Revocation> {
        decode(self.github_control(Method::Delete, AUTHORIZATION)?)
    }
}

fn decode<T: DeserializeOwned>(body: Value) -> Result<T> {
    serde_json::from_value(body).map_err(|_| unexpected())
}

/// A 2xx answer whose shape this client does not know. The status is the controller's own for this code.
fn unexpected() -> Error {
    Error::Http {
        status: UNEXPECTED_STATUS,
        code: UNEXPECTED_CODE.to_owned(),
        message: "the controller answered in a shape this client does not recognise".to_owned(),
        retryable: retryable_status(UNEXPECTED_STATUS),
    }
}
