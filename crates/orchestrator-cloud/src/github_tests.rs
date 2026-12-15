//! The GitHub authorization routes against loopback fake servers (DPES-1292 S4). Each fake controller
//! answers the route it is given and records the request. No real service, credential or token is used.

use serde_json::json;

use crate::client_tests::{client_for, identity_server, not_found, ID_BEARER};
use crate::error::Error;
use crate::fake::{self, Response};
use crate::github::{Authorization, Grant, GrantStatus, Poll, Revocation};

const AUTHORIZATIONS: &str = "/v1/github/authorizations";
const AUTHORIZATION: &str = "/v1/github/authorization";

/// The status and typed code of a refusal. Any other error fails the test.
fn refusal(error: Error) -> (u16, String) {
    match error {
        Error::Http { status, code, .. } => (status, code),
        other => panic!("expected a typed refusal, got {other}"),
    }
}

#[test]
fn start_returns_the_code_and_address_the_owner_enters() {
    let identity = identity_server();
    let control = fake::serve(|request| {
        if request.method == "POST" && request.target == AUTHORIZATIONS {
            Response::json(
                200,
                json!({
                    "flow_id": "flow_abc-123",
                    "app_slug": "mcao-cloud-agent-dev",
                    "user_code": "WDJB-MJHT",
                    "verification_uri": "https://github.com/login/device",
                    "expires_in": 900,
                    "interval": 5
                }),
            )
        } else {
            not_found()
        }
    });
    let client = client_for(&identity, &control);

    let started = client.github_start().expect("the flow starts");

    assert_eq!(
        started,
        Authorization {
            flow_id: "flow_abc-123".to_owned(),
            app_slug: "mcao-cloud-agent-dev".to_owned(),
            user_code: "WDJB-MJHT".to_owned(),
            verification_uri: "https://github.com/login/device".to_owned(),
            expires_in: 900,
            interval: 5,
        }
    );
    let seen = control.requests.lock().expect("recorded requests");
    assert_eq!(seen[0].header("authorization"), Some(ID_BEARER));
}

#[test]
fn each_poll_reads_the_status_of_the_flow_it_names() {
    let identity = identity_server();
    let control = fake::serve(|request| match request.target.as_str() {
        "/v1/github/authorizations/flow_pending:poll" => {
            Response::json(200, json!({"status": "pending", "interval": 10}))
        }
        "/v1/github/authorizations/flow_connected:poll" => Response::json(
            200,
            json!({"status": "connected", "login": "octo", "github_user_id": 295986266}),
        ),
        "/v1/github/authorizations/flow_expired:poll" => {
            Response::json(200, json!({"status": "expired"}))
        }
        "/v1/github/authorizations/flow_denied:poll" => {
            Response::json(200, json!({"status": "denied"}))
        }
        _ => not_found(),
    });
    let client = client_for(&identity, &control);

    assert_eq!(
        client.github_poll("flow_pending").expect("pending"),
        Poll::Pending { interval: 10 }
    );
    assert_eq!(
        client.github_poll("flow_connected").expect("connected"),
        Poll::Connected {
            login: "octo".to_owned(),
            github_user_id: 295986266,
        }
    );
    assert_eq!(
        client.github_poll("flow_expired").expect("expired"),
        Poll::Expired
    );
    assert_eq!(
        client.github_poll("flow_denied").expect("denied"),
        Poll::Denied
    );
}

#[test]
fn status_of_a_connected_grant_carries_its_login_and_expiry() {
    let identity = identity_server();
    let control = fake::serve(|request| {
        if request.method == "GET" && request.target == AUTHORIZATION {
            Response::json(
                200,
                json!({
                    "connected": true,
                    "login": "octo",
                    "github_user_id": 295986266,
                    "refresh_expires_at": "2027-06-07T00:00:00+00:00"
                }),
            )
        } else {
            not_found()
        }
    });

    let status = client_for(&identity, &control)
        .github_status()
        .expect("the grant is read");

    assert_eq!(
        status,
        GrantStatus::Connected(Grant {
            login: "octo".to_owned(),
            github_user_id: 295986266,
            refresh_expires_at: "2027-06-07T00:00:00+00:00".to_owned(),
            candidate_repairs: false,
        })
    );
}

#[test]
fn only_an_explicitly_advertised_cloud_repair_capability_is_enabled() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, json!({
        "connected": true,
        "login": "octo",
        "github_user_id": 295986266,
        "refresh_expires_at": "2027-06-07T00:00:00+00:00",
        "candidate_repairs": true,
    })));
    let grant = client_for(&identity, &control).github_status().unwrap();
    assert!(matches!(grant, GrantStatus::Connected(grant) if grant.candidate_repairs));
}

#[test]
fn status_with_no_grant_is_disconnected() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, json!({"connected": false})));

    let status = client_for(&identity, &control)
        .github_status()
        .expect("the grant is read");

    assert_eq!(status, GrantStatus::Disconnected);
}

#[test]
fn a_connected_status_without_its_facts_is_an_unexpected_answer() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, json!({"connected": true, "login": "octo"})));

    let error = client_for(&identity, &control)
        .github_status()
        .expect_err("the grant is incomplete");

    assert_eq!(
        refusal(error),
        (502, "github_unexpected_response".to_owned())
    );
}

#[test]
fn a_poll_answer_with_an_unknown_status_is_an_unexpected_answer() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, json!({"status": "maybe"})));

    let error = client_for(&identity, &control)
        .github_poll("flow_abc")
        .expect_err("the status is not one the controller sends");

    assert_eq!(
        refusal(error),
        (502, "github_unexpected_response".to_owned())
    );
}

#[test]
fn a_typed_refusal_on_poll_keeps_its_status_and_code() {
    let identity = identity_server();
    let control = fake::serve(|_| {
        Response::json(
            403,
            json!({"error": {"code": "github_account_mismatch", "message": "another account"}}),
        )
    });

    let error = client_for(&identity, &control)
        .github_poll("flow_abc")
        .expect_err("the account is refused");

    assert_eq!(refusal(error), (403, "github_account_mismatch".to_owned()));
}

#[test]
fn an_unmounted_github_route_is_an_untyped_404() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(404, json!({"detail": "Not Found"})));

    let error = client_for(&identity, &control)
        .github_status()
        .expect_err("the route is not mounted");

    assert_eq!(refusal(error), (404, "github_source_off".to_owned()));
}

#[test]
fn disconnect_deletes_the_grant_and_reports_whether_github_revoked_it() {
    let identity = identity_server();
    let control = fake::serve(|request| {
        if request.method == "DELETE" && request.target == AUTHORIZATION {
            Response::json(200, json!({"connected": false, "revoked_at_github": true}))
        } else {
            not_found()
        }
    });

    let revoked = client_for(&identity, &control)
        .github_disconnect()
        .expect("the grant is deleted");

    assert_eq!(
        revoked,
        Revocation {
            connected: false,
            revoked_at_github: Some(true),
        }
    );
    let seen = control.requests.lock().expect("recorded requests");
    assert_eq!(seen[0].method, "DELETE");
}

#[test]
fn disconnect_with_no_grant_reports_nothing_to_revoke() {
    let identity = identity_server();
    let control = fake::serve(|_| Response::json(200, json!({"connected": false})));

    let revoked = client_for(&identity, &control)
        .github_disconnect()
        .expect("nothing is connected");

    assert_eq!(
        revoked,
        Revocation {
            connected: false,
            revoked_at_github: None,
        }
    );
}
