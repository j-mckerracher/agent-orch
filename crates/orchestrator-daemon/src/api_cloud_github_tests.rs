//! The GitHub authorization mapping and status answers (DPES-1292 S7). The calls reach the controller,
//! which these tests never contact. They pin the codes the desktop keys on and the answer shapes it reads.

use orchestrator_cloud::github::{Grant, GrantStatus};
use orchestrator_cloud::Error as CloudError;
use orchestrator_ipc::RpcError;
use serde_json::json;

use super::cloud_github::{check_flow_id, github_error, is_source_off, status_answer};

fn http(status: u16, code: &str) -> CloudError {
    CloudError::Http {
        status,
        code: code.to_owned(),
        message: "refused".to_owned(),
        retryable: false,
    }
}

#[test]
fn each_github_code_on_the_owner_routes_reaches_the_desktop_unchanged() {
    let codes = [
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
    for code in codes {
        assert_eq!(
            github_error(http(403, code)),
            RpcError::InvalidParamsDetail(code.to_owned()),
            "{code}"
        );
    }
}

#[test]
fn an_unmounted_github_route_is_the_source_off_detail() {
    assert!(is_source_off(&http(404, "github_source_off")));
    assert_eq!(
        github_error(http(404, "github_source_off")),
        RpcError::InvalidParamsDetail("github_source_off".to_owned())
    );
    assert!(!is_source_off(&http(404, "http_404")));
}

#[test]
fn a_typed_missing_flow_is_not_the_source_off_answer() {
    assert!(!is_source_off(&http(404, "github_flow_unknown")));
    assert_eq!(
        github_error(http(404, "github_flow_unknown")),
        RpcError::InvalidParamsDetail("github_flow_unknown".to_owned())
    );
}

#[test]
fn a_code_outside_the_owner_routes_takes_the_cloud_mapping() {
    assert_eq!(
        github_error(http(400, "source_budget_exhausted")),
        RpcError::InvalidParamsDetail("source_budget_exhausted".to_owned())
    );
}

#[test]
fn a_refusal_without_a_typed_code_keeps_the_cloud_mapping() {
    assert_eq!(github_error(http(403, "http_403")), RpcError::Forbidden);
}

#[test]
fn a_disconnected_grant_answers_available_and_not_connected() {
    assert_eq!(
        status_answer(&GrantStatus::Disconnected).expect("the answer is built"),
        json!({
            "available": true,
            "reason": null,
            "connected": false,
            "login": null,
            "refresh_expires_at": null
        })
    );
}

#[test]
fn a_connected_grant_answers_its_login_and_expiry_and_no_account_id() {
    let grant = Grant {
        login: "octo".to_owned(),
        github_user_id: 295986266,
        refresh_expires_at: "2027-06-07T00:00:00+00:00".to_owned(),
        candidate_repairs: false,
    };
    assert_eq!(
        status_answer(&GrantStatus::Connected(grant)).expect("the answer is built"),
        json!({
            "available": true,
            "reason": null,
            "connected": true,
            "login": "octo",
            "refresh_expires_at": "2027-06-07T00:00:00+00:00"
        })
    );
}

#[test]
fn a_flow_id_must_be_a_url_safe_token_of_bounded_length() {
    assert_eq!(check_flow_id("Xy9_-abc"), Ok(()));
    assert_eq!(check_flow_id(""), Err(RpcError::InvalidParams));
    assert_eq!(check_flow_id("a/../b"), Err(RpcError::InvalidParams));
    assert_eq!(check_flow_id(&"a".repeat(65)), Err(RpcError::InvalidParams));
}
