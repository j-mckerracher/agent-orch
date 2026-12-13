//! Client behavior against loopback fake servers: no real service, credential, or gcloud is used.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::api::{Caller, Client, Endpoints, GcloudSignIn};
use crate::auth::{self, AuthorizedUser};
use crate::error::Error;
use crate::fake::{self, Recorded, Response};
use crate::source::SourceExport;
use crate::submit::{self, SubmitRequest, SubmitSource};
use crate::transport;

const INVOKER: &str = "svc-test@proj-test.iam.gserviceaccount.com";
const CONTROL_ORIGIN: &str = "https://control.example.test";
const CLIENT_ID: &str = "test-client-id";
const CLIENT_SECRET: &str = "test-client-secret";
const REFRESH_TOKEN: &str = "test-refresh-token";
const ACCESS_TOKEN: &str = "test-access-token";
const ACCESS_BEARER: &str = "Bearer test-access-token";
const ID_TOKEN: &str = "test.id.token";
pub(crate) const ID_BEARER: &str = "Bearer test.id.token";
const GCLOUD_IDENTITY_TOKEN: &str = "gcloud.id.token";
const GCLOUD_BEARER: &str = "Bearer gcloud.id.token";
const RUN_ID: &str = "run_0123456789abcdef0123456789abcdef";
const REQUEST_ID: &str = "018f0000-0000-7000-8000-000000000001";
const BASE_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const ARCHIVE: &[u8] = b"source archive bytes";

/// Answers the token refresh and the IAM ID-token mint that every control call makes first.
/// Both share one server, routed by path.
pub(crate) fn identity_server() -> fake::Server {
    fake::serve(
        |request| match (request.method.as_str(), request.target.as_str()) {
            ("POST", "/token") => Response::json(200, json!({"access_token": ACCESS_TOKEN})),
            ("POST", target) if target.ends_with(":generateIdToken") => {
                Response::json(200, json!({"token": ID_TOKEN}))
            }
            _ => not_found(),
        },
    )
}

/// The endpoints that reach the given loopback servers. The token and IAM calls go to the identity server.
fn endpoints_for(identity: &fake::Server, control: &fake::Server) -> Endpoints {
    Endpoints {
        token: format!("{}/token", identity.base),
        iam: identity.base.clone(),
        control: control.base.clone(),
        storage: control.base.clone(),
        bucket: Some("storage".to_owned()),
    }
}

/// A client whose token, IAM, and control calls reach the given loopback servers.
pub(crate) fn client_for(identity: &fake::Server, control: &fake::Server) -> Client {
    let user = AuthorizedUser::new(CLIENT_ID, CLIENT_SECRET, REFRESH_TOKEN);
    Client::with_endpoints(endpoints_for(identity, control), INVOKER, user)
        .expect("the test invoker is a service account")
}

/// A client with no invoker, whose control calls carry the identity that `sign_in` returns.
fn gcloud_client(
    identity: &fake::Server,
    control: &fake::Server,
    sign_in: fn() -> Result<String, Error>,
) -> Client {
    Client::with_caller(
        endpoints_for(identity, control),
        Caller::Gcloud(GcloudSignIn::new(sign_in)),
    )
    .expect("the test bucket is valid")
}

fn gcloud_sign_in() -> Result<String, Error> {
    Ok(GCLOUD_IDENTITY_TOKEN.to_owned())
}

fn gcloud_sign_in_refused() -> Result<String, Error> {
    Err(Error::Credentials(
        "gcloud did not issue an identity token".to_owned(),
    ))
}

/// A reply for a route the fake does not serve.
pub(crate) fn not_found() -> Response {
    Response::json(
        404,
        json!({"error": {"code": "not_found", "message": "no such route"}}),
    )
}

/// A path under this run, such as `:start` or `/status`.
fn run_path(suffix: &str) -> String {
    format!("/v1/runs/{RUN_ID}{suffix}")
}

fn run_view(state: &str) -> Value {
    json!({"run_id": RUN_ID, "state": state, "failure": null})
}

/// A create's upload capability. The control server also stands in for signed storage.
fn upload_capability(base: &str) -> Value {
    json!({
        "object_name": "source.tar",
        "method": "PUT",
        "url": format!("{base}/storage/source.tar"),
        "headers": {
            "x-goog-if-generation-match": "0",
            "x-goog-meta-sha256": sha256_hex(ARCHIVE),
        },
        "expires_at": "2026-11-26T12:10:00Z",
    })
}

/// Storage's answer to an accepted upload, naming the object generation it stored.
fn stored() -> Response {
    let mut reply = Response::empty(200);
    reply.headers = vec![("x-goog-generation".to_owned(), "7".to_owned())];
    reply
}

/// A log page at `watermark` holding one entry per seq.
fn log_page(seqs: &[u64], next_cursor: &str, watermark: u64) -> Response {
    let entries: Vec<Value> = seqs
        .iter()
        .map(|seq| json!({"seq": seq, "lines": [format!("line {seq}")]}))
        .collect();
    Response::json(
        200,
        json!({
            "run_id": RUN_ID,
            "attempt": 1,
            "entries": entries,
            "next_cursor": next_cursor,
            "watermark": watermark,
            "gap": null,
        }),
    )
}

/// A log store at watermark 3, read as two pages: seq 1 and 2, then seq 3 at `cursor-2`.
fn log_server() -> fake::Server {
    let first = run_path("/logs?limit=2");
    let second = run_path("/logs?limit=2&cursor=cursor-2");
    fake::serve(
        move |request| match (request.method.as_str(), request.target.as_str()) {
            ("GET", target) if target == first => log_page(&[1, 2], "cursor-2", 3),
            ("GET", target) if target == second => log_page(&[3], "cursor-3", 3),
            _ => not_found(),
        },
    )
}

/// The seq numbers of a logs reply's entries, in order.
fn entry_seqs(read: &Value) -> Vec<u64> {
    read["entries"]
        .as_array()
        .expect("entries are a list")
        .iter()
        .map(|entry| entry["seq"].as_u64().expect("each entry has a seq"))
        .collect()
}

/// The request's host as an `http://` base, so a reply can name a URL on the same server.
fn base_of(request: &Recorded) -> String {
    format!("http://{}", request.header("host").unwrap_or_default())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A source export whose archive file matches the digest and size it records.
fn export(dir: &tempfile::TempDir) -> SourceExport {
    let archive_path = dir.path().join("source.tar");
    std::fs::write(&archive_path, ARCHIVE).expect("the test archive is written");
    SourceExport {
        base_sha: BASE_SHA.to_owned(),
        source_digest: sha256_hex(b"source bundle"),
        task_digest: sha256_hex(b"task text"),
        archive_path,
        archive_sha256: sha256_hex(ARCHIVE),
        archive_size: ARCHIVE.len() as u64,
    }
}

fn submit_request(source: SourceExport, request_uuid: Option<&str>) -> SubmitRequest {
    SubmitRequest {
        source: SubmitSource::Bundle(source),
        target: "target-one".to_owned(),
        harness: "deepagents".to_owned(),
        model: "gemini-3.8-flash".to_owned(),
        thinking: "high".to_owned(),
        toolchain_profile: "rust-stable".to_owned(),
        max_runtime_seconds: 3600,
        task_id: "DPES-881".to_owned(),
        workflow_correlation: "wf.test:1".to_owned(),
        origin_repository: "mc-innersource/motif-mcao".to_owned(),
        managed_assignment: None,
        assignment_id: None,
        request_uuid: request_uuid.map(str::to_owned),
        requester: None,
        dependencies: None,
    }
}

#[test]
fn token_refresh_posts_the_refresh_grant_and_returns_the_access_token() {
    let identity = identity_server();
    let user = AuthorizedUser::new(CLIENT_ID, CLIENT_SECRET, REFRESH_TOKEN);
    let token_url = format!("{}/token", identity.base);
    let token = auth::access_token(&transport::agent(), &token_url, &user)
        .expect("the refresh is answered");
    assert_eq!(token, ACCESS_TOKEN);

    let seen = identity.requests.lock().expect("recorded requests");
    assert_eq!(seen.len(), 1, "one refresh is one token request");
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.target, "/token");
    assert_eq!(
        request.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    let form = String::from_utf8_lossy(&request.body);
    let fields: Vec<&str> = form.split('&').collect();
    assert!(
        fields.contains(&"grant_type=refresh_token"),
        "the refresh-token grant is sent"
    );
    assert!(
        fields.contains(&"refresh_token=test-refresh-token"),
        "the refresh token is sent"
    );
    assert!(
        fields.contains(&"client_id=test-client-id"),
        "the client id is sent"
    );
    assert!(
        fields.contains(&"client_secret=test-client-secret"),
        "the client secret is sent"
    );
}

#[test]
fn a_refused_token_refresh_is_credentials_and_its_text_omits_both_secrets() {
    // The endpoint's body repeats both secrets, so the check would catch an echoed error body.
    let endpoint = fake::serve(|_| {
        let rejected = format!("{REFRESH_TOKEN} for {CLIENT_SECRET} was rejected");
        Response::json(
            400,
            json!({"error": "invalid_grant", "error_description": rejected}),
        )
    });
    let user = AuthorizedUser::new(CLIENT_ID, CLIENT_SECRET, REFRESH_TOKEN);
    let token_url = format!("{}/token", endpoint.base);
    let error = auth::access_token(&transport::agent(), &token_url, &user)
        .expect_err("a refused grant is an error");
    assert!(matches!(error, Error::Credentials(_)), "got {error:?}");
    let text = format!("{error} {error:?}");
    assert!(
        !text.contains(REFRESH_TOKEN),
        "the refresh token leaked into the error"
    );
    assert!(
        !text.contains(CLIENT_SECRET),
        "the client secret leaked into the error"
    );
}

#[test]
fn id_token_mint_sends_the_access_token_and_the_control_audience() {
    let identity = identity_server();
    let token = auth::id_token(
        &transport::agent(),
        &identity.base,
        ACCESS_TOKEN,
        CONTROL_ORIGIN,
        INVOKER,
    )
    .expect("the ID token is minted");
    assert_eq!(token, ID_TOKEN);
    assert!(
        auth::is_compact_jws(&token),
        "the minted token is a compact JWS"
    );

    let seen = identity.requests.lock().expect("recorded requests");
    assert_eq!(seen.len(), 1, "one mint is one IAM call");
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    let mint_path = format!("/v1/projects/-/serviceAccounts/{INVOKER}:generateIdToken");
    assert_eq!(request.target, mint_path);
    assert_eq!(request.header("authorization"), Some(ACCESS_BEARER));
    let body: Value = serde_json::from_slice(&request.body).expect("the mint body is JSON");
    assert_eq!(body["audience"], CONTROL_ORIGIN);
}

#[test]
fn a_non_https_control_origin_is_refused_before_the_credentials_are_read() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    // Nothing is written here, so reading the credentials would fail.
    let missing = dir.path().join("application_default_credentials.json");
    let error = Client::new(
        "http://control.example.invalid",
        Some((INVOKER, &missing)),
        Some("bucket-one"),
    )
    .err()
    .expect("the origin is refused");
    assert!(matches!(error, Error::Refused(_)), "got {error:?}");
}

#[test]
fn every_control_call_is_authorized_with_the_minted_id_token() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let identity = identity_server();
    let control = fake::serve(|request| {
        let base = base_of(request);
        match (request.method.as_str(), request.target.as_str()) {
            ("POST", "/v1/runs") => {
                let run = run_view("awaiting_upload");
                Response::json(201, json!({"run": run, "upload": upload_capability(&base)}))
            }
            ("PUT", "/storage/source.tar") => stored(),
            ("POST", target) if target == run_path(":start") => {
                Response::json(200, json!({"run_id": RUN_ID, "state": "queued"}))
            }
            ("GET", target) if target == run_path("/status") => {
                Response::json(200, run_view("running"))
            }
            ("GET", target) if target == run_path("/logs?limit=2") => {
                log_page(&[1, 2], "cursor-2", 3)
            }
            ("POST", target) if target == run_path(":cancel") => {
                Response::json(200, run_view("cancel_requested"))
            }
            _ => not_found(),
        }
    });

    let client = client_for(&identity, &control);
    submit::submit(&client, &submit_request(export(&dir), None)).expect("the run is submitted");
    submit::status(&client, RUN_ID).expect("the status is read");
    submit::logs(&client, RUN_ID, None, 2, 1).expect("the logs are read");
    submit::cancel(&client, RUN_ID).expect("the run is cancelled");

    let start_path = run_path(":start");
    let status_path = run_path("/status");
    let logs_path = run_path("/logs?limit=2");
    let cancel_path = run_path(":cancel");
    let seen = control.requests.lock().expect("recorded requests");
    let calls: Vec<(&str, &str, Option<&str>)> = seen
        .iter()
        .filter(|request| request.method != "PUT")
        .map(|request| {
            (
                request.method.as_str(),
                request.target.as_str(),
                request.header("authorization"),
            )
        })
        .collect();
    let expected = [
        ("POST", "/v1/runs", Some(ID_BEARER)),
        ("POST", start_path.as_str(), Some(ID_BEARER)),
        ("GET", status_path.as_str(), Some(ID_BEARER)),
        ("GET", logs_path.as_str(), Some(ID_BEARER)),
        ("POST", cancel_path.as_str(), Some(ID_BEARER)),
    ];
    assert_eq!(
        calls, expected,
        "each control call carries the minted ID token"
    );

    let minted = identity.requests.lock().expect("recorded requests");
    let mint_bearers: Vec<Option<&str>> = minted
        .iter()
        .filter(|request| request.target.ends_with(":generateIdToken"))
        .map(|request| request.header("authorization"))
        .collect();
    assert!(
        !mint_bearers.is_empty(),
        "control calls need minted ID tokens"
    );
    assert!(
        mint_bearers
            .iter()
            .all(|bearer| *bearer == Some(ACCESS_BEARER)),
        "the mint is authorized with the access token"
    );
}

#[test]
fn a_client_without_an_invoker_needs_no_credential_file() {
    Client::new(CONTROL_ORIGIN, None, Some("bucket-one"))
        .expect("the gcloud client is built without reading credentials");
}

#[test]
fn an_invoker_client_still_needs_its_application_default_credentials() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let no_credentials_file = dir.path().join("application_default_credentials.json");
    let error = Client::new(
        CONTROL_ORIGIN,
        Some((INVOKER, &no_credentials_file)),
        Some("bucket-one"),
    )
    .err()
    .expect("the invoker client needs its credentials");
    assert!(matches!(error, Error::Credentials(_)), "got {error:?}");
}

static GCLOUD_PRINTS: AtomicUsize = AtomicUsize::new(0);

fn counting_gcloud_sign_in() -> Result<String, Error> {
    GCLOUD_PRINTS.fetch_add(1, Ordering::SeqCst);
    Ok(GCLOUD_IDENTITY_TOKEN.to_owned())
}

#[test]
fn a_printed_gcloud_token_is_reused_so_a_pass_of_reads_runs_gcloud_once() {
    let identity = identity_server();
    let control = fake::serve(
        |request| match (request.method.as_str(), request.target.as_str()) {
            ("GET", target) if target == run_path("/status") => {
                Response::json(200, run_view("running"))
            }
            _ => not_found(),
        },
    );
    let client = Client::with_caller(
        endpoints_for(&identity, &control),
        Caller::Gcloud(GcloudSignIn::new(counting_gcloud_sign_in)),
    )
    .expect("the test bucket is valid");
    submit::status(&client, RUN_ID).expect("the status is read");
    submit::status(&client, RUN_ID).expect("the status is read");

    assert_eq!(GCLOUD_PRINTS.load(Ordering::SeqCst), 1);
    let seen = control.requests.lock().expect("recorded requests");
    assert_eq!(seen.len(), 2, "both reads are control calls");
    assert!(seen
        .iter()
        .all(|request| request.header("authorization") == Some(GCLOUD_BEARER)));
}

#[test]
fn a_control_call_without_an_invoker_carries_the_gcloud_identity_token() {
    let identity = identity_server();
    let control = fake::serve(
        |request| match (request.method.as_str(), request.target.as_str()) {
            ("GET", target) if target == run_path("/status") => {
                Response::json(200, run_view("running"))
            }
            _ => not_found(),
        },
    );
    let client = gcloud_client(&identity, &control, gcloud_sign_in);
    submit::status(&client, RUN_ID).expect("the status is read");

    let seen = control.requests.lock().expect("recorded requests");
    assert_eq!(seen.len(), 1, "one status read is one control call");
    assert_eq!(seen[0].header("authorization"), Some(GCLOUD_BEARER));
    assert!(
        identity
            .requests
            .lock()
            .expect("recorded requests")
            .is_empty(),
        "a gcloud client makes no token exchange or IAM mint"
    );
}

#[test]
fn only_a_gcloud_control_call_also_sends_its_id_token_intact() {
    let identity = identity_server();
    let control = fake::serve(
        |request| match (request.method.as_str(), request.target.as_str()) {
            ("GET", target) if target == run_path("/status") => {
                Response::json(200, run_view("running"))
            }
            _ => not_found(),
        },
    );
    let gcloud = gcloud_client(&identity, &control, gcloud_sign_in);
    let invoker = client_for(&identity, &control);
    submit::status(&gcloud, RUN_ID).expect("the status is read");
    submit::status(&invoker, RUN_ID).expect("the status is read");

    let seen = control.requests.lock().expect("recorded requests");
    assert_eq!(seen.len(), 2, "both reads are control calls");
    let (gcloud_call, invoker_call) = (&seen[0], &seen[1]);
    assert_eq!(gcloud_call.header("authorization"), Some(GCLOUD_BEARER));
    assert_eq!(gcloud_call.header("x-mcao-google-id-token"), Some(GCLOUD_IDENTITY_TOKEN));
    assert_eq!(invoker_call.header("authorization"), Some(ID_BEARER));
    assert_eq!(invoker_call.header("x-mcao-google-id-token"), None);
}

#[test]
fn a_refused_gcloud_sign_in_sends_no_control_call() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, run_view("running")));
    let client = gcloud_client(&identity, &control, gcloud_sign_in_refused);
    let error = submit::status(&client, RUN_ID)
        .err()
        .expect("the sign-in is refused");
    assert!(matches!(error, Error::Credentials(_)), "got {error:?}");
    assert!(
        control
            .requests
            .lock()
            .expect("recorded requests")
            .is_empty(),
        "no control call is sent without a token"
    );
}

#[test]
fn verify_sign_in_checks_gcloud_fresh_and_clears_cache_on_failure() {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn alternating_gcloud() -> Result<String, Error> {
        match CALLS.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(GCLOUD_IDENTITY_TOKEN.to_owned()),
            _ => Err(Error::Credentials("expired".to_owned())),
        }
    }
    CALLS.store(0, Ordering::SeqCst);
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, run_view("running")));
    let client = gcloud_client(&identity, &control, alternating_gcloud);
    client.verify_sign_in().expect("first check succeeds");
    let second = client
        .verify_sign_in()
        .expect_err("second check bypasses cache and observes expiry");
    assert!(matches!(second, Error::Credentials(_)), "got {second:?}");
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
}

#[test]
fn verify_sign_in_checks_invoker_token_exchange() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, run_view("running")));
    let client = client_for(&identity, &control);
    client
        .verify_sign_in()
        .expect("invoker token exchange succeeds");
    assert!(
        control
            .requests
            .lock()
            .expect("recorded requests")
            .is_empty(),
        "verify_sign_in sends no control call"
    );
}

#[test]
fn verify_sign_in_treats_oauth_503_as_retryable_http_not_credentials() {
    let identity = fake::serve(|_| Response::json(503, json!({"error": "temporarily_unavailable"})));
    let control = fake::serve(|_| Response::json(200, run_view("running")));
    let client = client_for(&identity, &control);
    let error = client
        .verify_sign_in()
        .expect_err("503 from token endpoint fails verification");
    assert!(
        matches!(error, Error::Http { status: 503, retryable: true, .. }),
        "expected retryable Http 503, got {error:?}"
    );
}

#[test]
fn status_returns_the_service_body_on_a_200() {
    let identity = identity_server();
    let control = fake::serve(|request| {
        if request.method == "GET" && request.target == run_path("/status") {
            Response::json(200, run_view("running"))
        } else {
            not_found()
        }
    });
    let status =
        submit::status(&client_for(&identity, &control), RUN_ID).expect("the status is read");
    assert_eq!(status, run_view("running"));
}

#[test]
fn a_typed_409_refusal_keeps_its_code_and_is_not_retryable() {
    let identity = identity_server();
    let control = fake::serve(|_| {
        let envelope =
            json!({"error": {"code": "assignment_conflict", "message": "bound elsewhere"}});
        Response::json(409, envelope)
    });
    let client = client_for(&identity, &control);
    let error = submit::status(&client, RUN_ID).expect_err("the status is refused");
    match error {
        Error::Http {
            status,
            code,
            retryable,
            ..
        } => {
            assert_eq!(status, 409);
            assert_eq!(code, "assignment_conflict");
            assert!(!retryable, "a 409 is not retried");
        }
        other => panic!("expected the service's typed refusal, got {other:?}"),
    }
}

#[test]
fn a_503_refusal_is_retryable() {
    let identity = identity_server();
    let control = fake::serve(|_| {
        Response::json(
            503,
            json!({"error": {"code": "unavailable", "message": "try again"}}),
        )
    });
    let client = client_for(&identity, &control);
    let error = submit::status(&client, RUN_ID).expect_err("the status is refused");
    match error {
        Error::Http {
            status,
            code,
            retryable,
            ..
        } => {
            assert_eq!(status, 503);
            assert_eq!(code, "unavailable");
            assert!(retryable, "a 503 is worth retrying");
        }
        other => panic!("expected the service's typed refusal, got {other:?}"),
    }
}

#[test]
fn a_retried_submit_sends_the_same_request_id_on_the_create_call() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let identity = identity_server();
    let start_path = run_path(":start");
    let mut attempts = 0;
    let control = fake::serve(move |request| {
        let base = base_of(request);
        match (request.method.as_str(), request.target.as_str()) {
            ("POST", "/v1/runs") => {
                attempts += 1;
                if attempts == 1 {
                    // The first create's answer is lost, so the client sees no outcome.
                    Response::hang_up()
                } else {
                    let run = run_view("awaiting_upload");
                    Response::json(201, json!({"run": run, "upload": upload_capability(&base)}))
                }
            }
            ("PUT", "/storage/source.tar") => stored(),
            ("POST", target) if target == start_path => {
                Response::json(200, json!({"run_id": RUN_ID, "state": "queued"}))
            }
            _ => not_found(),
        }
    });

    let client = client_for(&identity, &control);
    let lost = submit::submit(&client, &submit_request(export(&dir), Some(REQUEST_ID)))
        .expect_err("the create's answer is lost");
    assert!(matches!(lost, Error::NoAnswer), "got {lost:?}");

    let receipt = submit::submit(&client, &submit_request(export(&dir), Some(REQUEST_ID)))
        .expect("the retry completes the submit");
    assert_eq!(receipt["request_uuid"], REQUEST_ID);
    assert_eq!(receipt["status"], "queued");

    let seen = control.requests.lock().expect("recorded requests");
    let create_bodies: Vec<&[u8]> = seen
        .iter()
        .filter(|request| request.method == "POST" && request.target == "/v1/runs")
        .map(|request| request.body.as_slice())
        .collect();
    assert_eq!(create_bodies.len(), 2, "the lost create, then its retry");
    assert_eq!(
        create_bodies[0], create_bodies[1],
        "the retry sends the same create body"
    );
    let sent: Value = serde_json::from_slice(create_bodies[1]).expect("the create body is JSON");
    assert_eq!(sent["request_uuid"], REQUEST_ID);
    assert_eq!(sent["source"]["base_sha"], BASE_SHA);
    assert!(sent.get("work").is_none());
}

#[test]
fn cancel_posts_the_cancel_action_and_returns_the_run_view() {
    let identity = identity_server();
    let control = fake::serve(|request| {
        if request.method == "POST" && request.target == run_path(":cancel") {
            Response::json(200, run_view("cancel_requested"))
        } else {
            not_found()
        }
    });
    let client = client_for(&identity, &control);
    let view = submit::cancel(&client, RUN_ID).expect("the cancel is answered");
    assert_eq!(view, run_view("cancel_requested"));

    let seen = control.requests.lock().expect("recorded requests");
    assert_eq!(seen.len(), 1, "one cancel is one control call");
    let sent = &seen[0];
    assert_eq!(sent.target, run_path(":cancel"));
    assert_eq!(sent.header("authorization"), Some(ID_BEARER));
    let body: Value = serde_json::from_slice(&sent.body).expect("the cancel body is JSON");
    assert_eq!(body, json!({"protocol_version": "v1"}));
}

#[test]
fn cancel_refused_with_404_is_an_http_error_with_that_status() {
    let identity = identity_server();
    let control = fake::serve(|_| not_found());
    let client = client_for(&identity, &control);
    let error = submit::cancel(&client, RUN_ID).expect_err("the cancel is refused");
    match error {
        Error::Http {
            status,
            code,
            retryable,
            ..
        } => {
            assert_eq!(status, 404);
            assert_eq!(code, "not_found");
            assert!(!retryable, "a 404 is final");
        }
        other => panic!("expected the service's 404, got {other:?}"),
    }
}

#[test]
fn logs_follow_the_next_cursor_to_page_two_and_stop_at_the_watermark() {
    let identity = identity_server();
    let control = log_server();
    let client = client_for(&identity, &control);
    let read = submit::logs(&client, RUN_ID, None, 2, 2).expect("the logs are read");
    assert_eq!(entry_seqs(&read), vec![1, 2, 3]);
    assert_eq!(read["caught_up"], true);
    assert_eq!(read["next_cursor"], "cursor-3");

    let first = run_path("/logs?limit=2");
    let second = run_path("/logs?limit=2&cursor=cursor-2");
    let seen = control.requests.lock().expect("recorded requests");
    let targets: Vec<&str> = seen.iter().map(|request| request.target.as_str()).collect();
    assert_eq!(targets, [first.as_str(), second.as_str()]);
}

#[test]
fn logs_with_one_page_report_the_next_cursor_to_resume_from() {
    let identity = identity_server();
    let control = log_server();
    let client = client_for(&identity, &control);
    let first = submit::logs(&client, RUN_ID, None, 2, 1).expect("the first page is read");
    assert_eq!(entry_seqs(&first), vec![1, 2]);
    assert_eq!(first["caught_up"], false);
    assert_eq!(first["next_cursor"], "cursor-2");

    let cursor = first["next_cursor"]
        .as_str()
        .expect("the page names a cursor");
    let rest = submit::logs(&client, RUN_ID, Some(cursor), 2, 1).expect("the rest is read");
    assert_eq!(entry_seqs(&rest), vec![3]);
    assert_eq!(rest["caught_up"], true);

    let seen = control.requests.lock().expect("recorded requests");
    assert_eq!(seen.len(), 2, "one request per read");
    assert_eq!(seen[1].target, run_path("/logs?limit=2&cursor=cursor-2"));
}

#[test]
fn a_zero_log_limit_is_refused_before_any_request_is_sent() {
    let identity = identity_server();
    let control = fake::serve(|_| not_found());
    let client = client_for(&identity, &control);
    let error = submit::logs(&client, RUN_ID, None, 0, 1).expect_err("the limit is refused");
    assert!(matches!(error, Error::Refused(_)), "got {error:?}");
    let sent = identity.requests.lock().expect("recorded requests").len()
        + control.requests.lock().expect("recorded requests").len();
    assert_eq!(sent, 0, "nothing reached the token or control endpoint");
}

#[test]
fn logs_stop_at_the_watermark_before_the_page_limit() {
    let identity = identity_server();
    let control = log_server();
    let client = client_for(&identity, &control);
    let read = submit::logs(&client, RUN_ID, None, 2, 4).expect("the logs are read");
    assert_eq!(read["caught_up"], true);
    let requests = control.requests.lock().expect("recorded requests").len();
    assert_eq!(
        requests, 2,
        "the read stops once caught up, not at its four-page limit"
    );
}

fn storage_client(bucket: Option<&str>) -> Result<Client, Error> {
    let endpoints = Endpoints {
        token: "https://token.example.invalid/token".to_owned(),
        iam: "https://iam.example.invalid".to_owned(),
        control: CONTROL_ORIGIN.to_owned(),
        storage: "https://storage.googleapis.com".to_owned(),
        bucket: bucket.map(str::to_owned),
    };
    let user = AuthorizedUser::new(CLIENT_ID, CLIENT_SECRET, REFRESH_TOKEN);
    Client::with_endpoints(endpoints, INVOKER, user)
}

#[test]
fn a_signed_url_outside_the_configured_bucket_is_refused_for_upload_and_download() {
    let client = storage_client(Some("bucket-one")).expect("a client with one bucket");
    let refused = [
        "http://storage.googleapis.com/bucket-one/source.tar",
        "https://evil.example/bucket-one/source.tar",
        "https://storage.googleapis.com/other-bucket/source.tar",
        "https://storage.googleapis.com/bucket-one-evil/source.tar",
        "https://storage.googleapis.com/bucket-one",
        "https://storage.googleapis.com/bucket-one/",
        "https://storage.googleapis.com.evil.example/bucket-one/source.tar",
        "https://storage.googleapis.com@evil.example/bucket-one/source.tar",
        "https://storage.googleapis.com:8443/bucket-one/source.tar",
        "https://bucket-one.storage.googleapis.com/source.tar",
        "https://evil.example/https://storage.googleapis.com/bucket-one/source.tar",
        "https://storage.googleapis.com/bucket-one/../other-bucket/source.tar",
        "https://storage.googleapis.com/bucket-one/%2e%2E/other-bucket/source.tar",
        "https://storage.googleapis.com/bucket-one/a/./source.tar",
    ];
    for url in refused {
        let upload = client.put_signed(url, &[], ARCHIVE);
        assert!(
            matches!(upload, Err(Error::Refused(_))),
            "upload to {url} gave {upload:?}"
        );
        let download = client.fetch_signed(url, 1024);
        assert!(
            matches!(download, Err(Error::Refused(_))),
            "download from {url} gave {download:?}"
        );
    }
}

#[test]
fn with_no_configured_bucket_every_signed_transfer_is_refused() {
    let client = storage_client(None).expect("a client with no bucket still serves control calls");
    let url = "https://storage.googleapis.com/bucket-one/source.tar";
    assert!(matches!(
        client.put_signed(url, &[], ARCHIVE),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        client.fetch_signed(url, 1024),
        Err(Error::Refused(_))
    ));
}

#[test]
fn a_bucket_name_that_could_reshape_the_url_prefix_is_refused() {
    for bucket in [
        "",
        "ab",
        "Bucket-One",
        "bucket/one",
        "bucket?x",
        "bucket one",
    ] {
        let error = storage_client(Some(bucket)).err();
        assert!(
            matches!(error, Some(Error::Refused(_))),
            "bucket {bucket:?} gave {error:?}"
        );
    }
}

#[test]
fn a_resumed_tail_read_with_an_empty_page_is_caught_up_and_stops() {
    let identity = identity_server();
    let tail = run_path("/logs?limit=2&cursor=cursor-3");
    let control =
        fake::serve(
            move |request| match (request.method.as_str(), request.target.as_str()) {
                ("GET", target) if target == tail => log_page(&[], "cursor-3", 3),
                _ => not_found(),
            },
        );
    let client = client_for(&identity, &control);

    let single = submit::logs(&client, RUN_ID, Some("cursor-3"), 2, 1).expect("the tail is read");
    assert!(entry_seqs(&single).is_empty());
    assert_eq!(single["caught_up"], true);
    assert_eq!(single["next_cursor"], "cursor-3");

    let many = submit::logs(&client, RUN_ID, Some("cursor-3"), 2, 5).expect("the tail is read");
    assert_eq!(many["caught_up"], true);
    let requests = control.requests.lock().expect("recorded requests").len();
    assert_eq!(
        requests, 2,
        "one request per read; an empty page is never re-requested"
    );
}

#[test]
fn refusal_appends_protocol_detail_fields_to_http_error_message() {
    let reply = crate::transport::Reply {
        status: 400,
        body: Some(json!({
            "error": {
                "code": "invalid_request",
                "message": "request does not match protocol v1",
                "detail": {
                    "fields": ["model", "source.base_sha", "model", "bad field!", ""]
                }
            }
        })),
        headers: Vec::new(),
    };

    let error = reply.refusal();
    assert_eq!(
        error.to_string(),
        "the service refused (invalid_request): request does not match protocol v1 (fields: model, source.base_sha)"
    );
}
