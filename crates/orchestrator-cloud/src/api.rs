//! The control API client. It turns Application Default Credentials into a bearer token and calls
//! each v1 route. Callers get the raw Reply; `Reply::into_body` turns a 2xx into JSON or a typed
//! error.

use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::auth::{self, AuthorizedUser};
use crate::error::{Error, Result};
use crate::transport::{self, IdToken, Method, Reply};

/// The production storage origin. Signed upload and download URLs must sit under it.
const STORAGE_ORIGIN: &str = "https://storage.googleapis.com";

/// How long a printed gcloud token is reused. gcloud tokens last an hour, so a pass of status reads runs gcloud once.
const GCLOUD_TOKEN_REUSE: Duration = Duration::from_secs(300);

/// Where calls go. `control` is the approved origin and the ID token audience. Production fixes the
/// token, IAM, and storage endpoints; tests point them at a fake server.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub token: String,
    pub iam: String,
    pub control: String,
    /// The origin signed storage URLs must sit under.
    pub storage: String,
    /// The one bucket signed storage URLs may name. With none, every signed transfer is refused.
    pub bucket: Option<String>,
}

impl Endpoints {
    pub fn google(control: String, bucket: Option<String>) -> Self {
        Self {
            token: auth::TOKEN_URL.to_owned(),
            iam: auth::IAM_URL.to_owned(),
            control,
            storage: STORAGE_ORIGIN.to_owned(),
            bucket,
        }
    }
}

pub struct Client {
    agent: ureq::Agent,
    endpoints: Endpoints,
    caller: Caller,
}

/// Who the control API sees as the caller. Each control call mints its ID token from this.
pub(crate) enum Caller {
    /// ADC refreshes into an access token, and IAM mints an ID token for the invoker service account.
    Invoker {
        invoker: String,
        user: AuthorizedUser,
    },
    /// The caller's own gcloud sign-in prints the ID token, reused for `GCLOUD_TOKEN_REUSE`.
    Gcloud(GcloudSignIn),
}

/// The caller's gcloud sign-in: the function that prints an ID token, and the token it printed last.
pub(crate) struct GcloudSignIn {
    sign_in: fn() -> Result<String>,
    printed: Mutex<Option<(String, Instant)>>,
}

impl GcloudSignIn {
    pub(crate) fn new(sign_in: fn() -> Result<String>) -> Self {
        Self {
            sign_in,
            printed: Mutex::new(None),
        }
    }

    /// The printed token while it is fresh, otherwise a new one from gcloud.
    fn token(&self) -> Result<String> {
        let mut printed = self.printed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((token, at)) = &*printed {
            if at.elapsed() < GCLOUD_TOKEN_REUSE {
                return Ok(token.clone());
            }
        }
        let token = (self.sign_in)()?;
        *printed = Some((token.clone(), Instant::now()));
        Ok(token)
    }

    /// Runs gcloud directly without reusing a cached token so sign-in checks observe live state.
    fn verify_token(&self) -> Result<String> {
        let mut printed = self.printed.lock().unwrap_or_else(PoisonError::into_inner);
        match (self.sign_in)() {
            Ok(token) => {
                *printed = Some((token.clone(), Instant::now()));
                Ok(token)
            }
            Err(error) => {
                *printed = None;
                Err(error)
            }
        }
    }
}

impl Client {
    /// The production client. The origin must be an approved HTTPS origin. An invoker's ADC file is read now, so a
    /// missing credential fails before any call. Without an invoker no credential file is read, and each control call
    /// runs gcloud. With no `bucket`, signed transfers are refused.
    pub fn new(origin: &str, invoker: Option<(&str, &Path)>, bucket: Option<&str>) -> Result<Self> {
        let control = transport::control_origin(origin)?;
        let endpoints = Endpoints::google(control, bucket.map(str::to_owned));
        match invoker {
            Some((invoker, adc_path)) => {
                Self::with_endpoints(endpoints, invoker, auth::load_authorized_user(adc_path)?)
            }
            None => Self::with_caller(
                endpoints,
                Caller::Gcloud(GcloudSignIn::new(auth::gcloud_identity_token)),
            ),
        }
    }

    pub fn with_endpoints(
        endpoints: Endpoints,
        invoker: &str,
        user: AuthorizedUser,
    ) -> Result<Self> {
        if !auth::is_invoker(invoker) {
            return Err(Error::Refused(
                "the invoker must be a service account email".to_owned(),
            ));
        }
        let caller = Caller::Invoker {
            invoker: invoker.to_owned(),
            user,
        };
        Self::with_caller(endpoints, caller)
    }

    pub(crate) fn with_caller(endpoints: Endpoints, caller: Caller) -> Result<Self> {
        if let Some(bucket) = &endpoints.bucket {
            transport::bucket_name(bucket)?;
        }
        Ok(Self {
            agent: transport::agent(),
            endpoints,
            caller,
        })
    }

    /// Deterministically checks that the configured credential source can mint a live identity token.
    pub fn verify_sign_in(&self) -> Result<()> {
        match &self.caller {
            Caller::Invoker { invoker, user } => {
                let access = auth::access_token(&self.agent, &self.endpoints.token, user)?;
                auth::id_token(
                    &self.agent,
                    &self.endpoints.iam,
                    &access,
                    &self.endpoints.control,
                    invoker,
                )?;
                Ok(())
            }
            Caller::Gcloud(signed_in) => signed_in.verify_token().map(|_| ()),
        }
    }

    /// Every invoker call mints its ID token afresh. A gcloud call reuses its printed token for `GCLOUD_TOKEN_REUSE`.
    /// shortcut: one token exchange and one IAM mint per invoker call; cache the invoker ID token until shortly before
    /// expiry if call volume grows.
    pub(crate) fn control(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Reply> {
        let token = match &self.caller {
            Caller::Invoker { invoker, user } => {
                let access = auth::access_token(&self.agent, &self.endpoints.token, user)?;
                auth::id_token(
                    &self.agent,
                    &self.endpoints.iam,
                    &access,
                    &self.endpoints.control,
                    invoker,
                )?
            }
            Caller::Gcloud(signed_in) => signed_in.token()?,
        };
        let id_token = match &self.caller {
            Caller::Invoker { .. } => IdToken::Invoker(&token),
            Caller::Gcloud(_) => IdToken::Gcloud(&token),
        };
        transport::control(
            &self.agent,
            &self.endpoints.control,
            id_token,
            method,
            path,
            query,
            body,
        )
    }

    fn run_path(run_id: &str, suffix: &str) -> String {
        format!("/v1/runs/{}{suffix}", transport::encode(run_id))
    }

    pub fn create_run(&self, body: &Value) -> Result<Reply> {
        self.control(Method::Post, "/v1/runs", &[], Some(body))
    }

    pub fn start_run(&self, run_id: &str, body: &Value) -> Result<Reply> {
        self.control(
            Method::Post,
            &Self::run_path(run_id, ":start"),
            &[],
            Some(body),
        )
    }

    pub fn get_run(&self, run_id: &str) -> Result<Reply> {
        self.control(Method::Get, &Self::run_path(run_id, ""), &[], None)
    }

    pub fn get_status(&self, run_id: &str) -> Result<Reply> {
        self.control(Method::Get, &Self::run_path(run_id, "/status"), &[], None)
    }

    /// The downloads reply: run facts, the result document, and one signed GET per archive part.
    pub fn get_downloads(&self, run_id: &str) -> Result<Reply> {
        self.control(
            Method::Get,
            &Self::run_path(run_id, "/artifacts"),
            &[],
            None,
        )
    }

    pub fn get_logs(&self, run_id: &str, cursor: Option<&str>, limit: u32) -> Result<Reply> {
        let limit = limit.to_string();
        let mut query = vec![("limit", limit.as_str())];
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        self.control(Method::Get, &Self::run_path(run_id, "/logs"), &query, None)
    }

    pub fn cancel_run(&self, run_id: &str) -> Result<Reply> {
        self.control(
            Method::Post,
            &Self::run_path(run_id, ":cancel"),
            &[],
            Some(&json!({"protocol_version": "v1"})),
        )
    }

    fn signed_url(&self, url: &str) -> Result<()> {
        let bucket = self.endpoints.bucket.as_deref().ok_or_else(|| {
            Error::Refused(
                "no storage bucket is configured, so no signed transfer is made".to_owned(),
            )
        })?;
        transport::under_bucket(url, &self.endpoints.storage, bucket)
    }

    /// A signed upload. It carries no credential, and only the upload capability headers are allowed.
    pub fn put_signed(&self, url: &str, headers: &[(&str, &str)], data: &[u8]) -> Result<Reply> {
        self.signed_url(url)?;
        let allowed =
            |name: &str| transport::UPLOAD_HEADERS.contains(&name.to_ascii_lowercase().as_str());
        if !headers.iter().all(|(name, _)| allowed(name)) {
            return Err(Error::Refused(
                "the upload carries a header the capability does not allow".to_owned(),
            ));
        }
        transport::send(&self.agent, Method::Put, url, headers, data)
    }

    /// A signed GET of one archive part, capped at its recorded size. None means the part is absent.
    pub fn fetch_signed(&self, url: &str, max_bytes: u64) -> Result<Option<Vec<u8>>> {
        self.signed_url(url)?;
        transport::fetch_bounded(&self.agent, url, max_bytes)
    }
}
