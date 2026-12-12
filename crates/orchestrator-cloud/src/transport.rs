//! HTTPS transport. Control calls go to the approved origin with a bearer token. Signed storage
//! requests carry only their capability headers. No request follows a redirect, and no answer is
//! read past its declared size.

use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RECV_TIMEOUT: Duration = Duration::from_secs(60);
/// Control answers are JSON documents. Anything larger is refused rather than buffered.
const MAX_JSON_BYTES: u64 = 16 * 1024 * 1024;
const ORIGIN_RULE: &str = "the control URL must be an approved HTTPS origin";
const STORAGE_RULE: &str =
    "a signed storage URL must name an object in the configured bucket under the storage origin";
const BUCKET_RULE: &str = "the storage bucket name is not valid";
/// The only headers a signed upload may carry. Any other header is refused before a byte is sent,
/// so no credential header can reach storage.
pub const UPLOAD_HEADERS: [&str; 3] = [
    "content-type",
    "x-goog-if-generation-match",
    "x-goog-meta-sha256",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

/// A status, the JSON body when the answer has one, and its headers with lower-case names.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Option<Value>,
    pub headers: Vec<(String, String)>,
}

impl Reply {
    /// The JSON body of a 2xx answer. A 2xx without JSON is no usable answer, so its outcome is
    /// unknown. Any other status becomes the typed refusal the service sent.
    pub fn into_body(self) -> Result<Value> {
        if (200..300).contains(&self.status) {
            self.body.ok_or(Error::NoAnswer)
        } else {
            Err(self.refusal())
        }
    }

    /// The refusal for a non-2xx answer. The error envelope carries no retry flag, so retry follows
    /// the status. With no typed envelope, the HTTP status stands in.
    pub fn refusal(&self) -> Error {
        let error = self
            .body
            .as_ref()
            .and_then(|body| body.get("error"))
            .filter(|error| error.is_object());
        let text = |key: &str| {
            error
                .and_then(|error| error.get(key))
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        let mut message = text("message").map_or_else(
            || format!("the service answered HTTP {}", self.status),
            str::to_owned,
        );
        if let Some(fields) = refusal_fields(error) {
            message.push_str(" (fields: ");
            message.push_str(&fields);
            message.push(')');
        }
        Error::Http {
            status: self.status,
            code: text("code").map_or_else(|| format!("http_{}", self.status), str::to_owned),
            message,
            retryable: retryable_status(self.status),
        }
    }
}

/// Extracts bounded dotted field names from `error.detail.fields` so protocol refusals name
/// the rejected fields without echoing arbitrary server text.
fn refusal_fields(error: Option<&Value>) -> Option<String> {
    const MAX_FIELDS: usize = 8;
    const MAX_FIELD_LEN: usize = 64;
    let items = error?.get("detail")?.get("fields")?.as_array()?;
    let mut fields: Vec<&str> = Vec::new();
    for item in items {
        let Some(name) = item.as_str() else {
            continue;
        };
        let valid = !name.is_empty()
            && name.len() <= MAX_FIELD_LEN
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if valid && !fields.contains(&name) {
            fields.push(name);
            if fields.len() == MAX_FIELDS {
                break;
            }
        }
    }
    (!fields.is_empty()).then(|| fields.join(", "))
}

/// Rate limits, pauses, and server faults are worth retrying. Any other refusal is final.
pub fn retryable_status(status: u16) -> bool {
    status == 429 || status >= 500
}

/// The agent every call uses: bounded timeouts, no redirects, and status codes read as answers.
pub fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RECV_TIMEOUT))
            .timeout_recv_body(Some(RECV_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build(),
    )
}

/// The approved control origin: https, a host, an optional port, and no userinfo, path, query, or
/// fragment. The bearer token is minted for this exact origin and never sent anywhere else.
pub fn control_origin(value: &str) -> Result<String> {
    let refused = || Error::Refused(ORIGIN_RULE.to_owned());
    let uri: ureq::http::Uri = value.parse().map_err(|_| refused())?;
    let authority = uri.authority().ok_or_else(refused)?;
    if uri.scheme_str() != Some("https")
        || authority.host().is_empty()
        || authority.as_str().contains('@')
        || uri.path() != "/"
        || value.contains(['?', '#'])
        || authority.port_u16() == Some(0)
    {
        return Err(refused());
    }
    Ok(format!("https://{}", authority.as_str()))
}

/// A storage bucket name as Cloud Storage allows it: 3 to 222 lower-case letters, digits, `-`, `_`,
/// and `.`. The name lands in a URL prefix, so anything else is refused.
pub fn bucket_name(value: &str) -> Result<()> {
    let valid = (3..=222).contains(&value.len())
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
        });
    if valid {
        Ok(())
    } else {
        Err(Error::Refused(BUCKET_RULE.to_owned()))
    }
}

/// A signed URL must name an object in the expected bucket, path-style under the storage origin:
/// `<origin>/<bucket>/<object>`. Production fixes the origin to the https storage host the protocol
/// signs for; a test server injects its own. The object path may not climb out of the bucket.
pub fn under_bucket(value: &str, origin: &str, bucket: &str) -> Result<()> {
    let refused = || Error::Refused(STORAGE_RULE.to_owned());
    let object = value
        .strip_prefix(origin)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.strip_prefix(bucket))
        .and_then(|rest| rest.strip_prefix('/'))
        .ok_or_else(refused)?;
    let path = object.split(['?', '#']).next().unwrap_or_default();
    let climbs = path
        .to_ascii_lowercase()
        .replace("%2e", ".")
        .split(['/', '\\'])
        .any(|segment| segment == "." || segment == "..");
    if path.is_empty() || climbs {
        return Err(refused());
    }
    Ok(())
}

/// A bearer value: the token charset only, so it can never break out of the Authorization header.
pub fn bearer(token: &str) -> Result<&str> {
    let valid = !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte));
    if valid {
        Ok(token)
    } else {
        Err(Error::Credentials(
            "the identity returned a token that cannot be sent".to_owned(),
        ))
    }
}

/// Percent-encodes everything outside the RFC 3986 unreserved set, for path segments and values.
pub fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// An application/x-www-form-urlencoded body.
pub fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// A query string with a leading '?', or nothing when there are no pairs.
pub fn query(pairs: &[(&str, &str)]) -> String {
    if pairs.is_empty() {
        String::new()
    } else {
        format!("?{}", form(pairs))
    }
}

/// One request with explicit headers and body bytes. A missing complete answer is NoAnswer.
pub fn send(
    agent: &ureq::Agent,
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<Reply> {
    let answer = match method {
        Method::Get => headers
            .iter()
            .fold(agent.get(url), |request, (name, value)| {
                request.header(*name, *value)
            })
            .call(),
        Method::Post => headers
            .iter()
            .fold(agent.post(url), |request, (name, value)| {
                request.header(*name, *value)
            })
            .send(body),
        Method::Put => headers
            .iter()
            .fold(agent.put(url), |request, (name, value)| {
                request.header(*name, *value)
            })
            .send(body),
        Method::Delete => headers
            .iter()
            .fold(agent.delete(url), |request, (name, value)| {
                request.header(*name, *value)
            })
            .call(),
    };
    read_reply(answer.map_err(|_| Error::NoAnswer)?)
}

fn read_reply(mut response: ureq::http::Response<ureq::Body>) -> Result<Reply> {
    let status = response.status().as_u16();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_JSON_BYTES)
        .read_to_vec()
        .map_err(|_| Error::NoAnswer)?;
    let body = if bytes.is_empty() {
        None
    } else {
        serde_json::from_slice(&bytes).ok()
    };
    Ok(Reply {
        status,
        body,
        headers,
    })
}

/// The header that carries a gcloud token intact. Cloud Run IAM replaces the signature of a user token in
/// `Authorization`, so the controller verifies this copy.
const GOOGLE_ID_TOKEN_HEADER: &str = "X-Mcao-Google-Id-Token";

/// The ID token a control call presents. A gcloud token also travels intact in `GOOGLE_ID_TOKEN_HEADER`.
#[derive(Clone, Copy)]
pub enum IdToken<'a> {
    /// Minted for the invoker service account. Cloud Run keeps the signature of such a token in `Authorization`.
    Invoker(&'a str),
    /// The caller's own gcloud sign-in. Cloud Run replaces the signature of a user token in `Authorization`.
    Gcloud(&'a str),
}

/// A control call: the origin, the route, the query, and an optional JSON body, with the ID token.
pub fn control(
    agent: &ureq::Agent,
    origin: &str,
    token: IdToken<'_>,
    method: Method,
    path: &str,
    query_pairs: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<Reply> {
    let url = format!("{origin}{path}{}", query(query_pairs));
    let checked = match token {
        IdToken::Invoker(value) | IdToken::Gcloud(value) => bearer(value)?,
    };
    let authorization = format!("Bearer {checked}");
    let payload = match body {
        Some(value) => serde_json::to_vec(value)
            .map_err(|_| Error::Local("the request body could not be encoded".to_owned()))?,
        None => Vec::new(),
    };
    let mut headers = vec![
        ("Authorization", authorization.as_str()),
        ("Accept", "application/json"),
    ];
    if matches!(token, IdToken::Gcloud(_)) {
        headers.push((GOOGLE_ID_TOKEN_HEADER, checked));
    }
    if body.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    send(agent, method, &url, &headers, &payload)
}

/// A signed GET of one archive part, capped at the size its result recorded. 404 means absent.
pub fn fetch_bounded(agent: &ureq::Agent, url: &str, max_bytes: u64) -> Result<Option<Vec<u8>>> {
    let mut response = agent.get(url).call().map_err(|_| Error::NoAnswer)?;
    match response.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        status => {
            return Err(Error::Http {
                status,
                code: format!("http_{status}"),
                message: "the storage service refused the download".to_owned(),
                retryable: retryable_status(status),
            })
        }
    }
    response
        .body_mut()
        .with_config()
        .limit(max_bytes)
        .read_to_vec()
        .map(Some)
        .map_err(|error| match error {
            // A body larger than the size its result recorded is a permanent mismatch.
            ureq::Error::BodyExceedsLimit(_) => {
                Error::Local("a download was larger than the size its result recorded".to_owned())
            }
            // Any other read failure interrupted the transfer, so no complete answer arrived and the import retries.
            _ => Error::NoAnswer,
        })
}
