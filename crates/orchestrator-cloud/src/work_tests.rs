use std::fs;

use serde_json::{json, Value};

use crate::client_tests::{client_for, identity_server, not_found};
use crate::fake::{self, Response};
use crate::source::{sha256_hex, tar_archive};
use crate::work::{self, Draft, WorkReference};

const RUN: &str = "run_0123456789abcdef0123456789abcdef";
const REPORT: &[u8] = b"# Findings\n\n## Sources\n- Input file\n\n## Open questions\n- None\n";

#[test]
fn sends_only_attested_bytes_and_replays_the_same_repo_less_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("example.txt");
    fs::write(&path, "original").unwrap();
    let draft: Draft = serde_json::from_value(json!({
        "kind": "report", "input_policy": "synthetic", "task": "Summarize the input",
        "inputs": [path], "outputs": []
    }))
    .unwrap();
    let preview = work::prepare(&draft).unwrap().preview();
    assert_eq!(preview.inputs[0].path, path);
    assert_eq!(preview.inputs[0].file.sha256, sha256_hex(b"original"));
    let identity = identity_server();
    let mut created = false;
    let cloud = fake::serve(
        move |call| match (call.method.as_str(), call.target.as_str()) {
            ("POST", "/v1/runs") if created => {
                Response::json(200, json!({"run": {"run_id": RUN, "state": "running"}}))
            }
            ("POST", "/v1/runs") => {
                created = true;
                Response::json(
                    201,
                    json!({
                        "run": {"run_id": RUN, "state": "awaiting_upload"},
                        "upload": {"url": format!("http://{}/storage/source.tar", call.header("host").unwrap()), "headers": {}}
                    }),
                )
            }
            ("PUT", "/storage/source.tar") => {
                let mut reply = Response::empty(200);
                reply.headers.push(("x-goog-generation".into(), "7".into()));
                reply
            }
            ("POST", target) if target.ends_with(":start") => {
                Response::json(200, json!({"run_id": RUN, "state": "queued"}))
            }
            _ => not_found(),
        },
    );
    let client = client_for(&identity, &cloud);
    fs::write(&path, "changed!").unwrap();
    assert!(work::submit(
        &client,
        &draft,
        &preview.approval,
        "test-target",
        "standard"
    )
    .is_err());
    assert!(cloud.requests.lock().unwrap().is_empty());
    fs::write(&path, "original").unwrap();
    let accepted = work::submit(
        &client,
        &draft,
        &preview.approval,
        "test-target",
        "standard",
    )
    .unwrap();
    let replay = work::submit(
        &client,
        &draft,
        &preview.approval,
        "test-target",
        "standard",
    )
    .unwrap();
    assert_eq!(accepted.reference, replay.reference);
    let calls = cloud.requests.lock().unwrap();
    let create: Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(calls[0].body, calls[3].body);
    for key in [
        "source",
        "source_reference",
        "origin_repository",
        "dependencies",
        "assignment_id",
    ] {
        assert!(create.get(key).is_none(), "unexpected {key}");
    }
    assert_eq!(
        create["work"],
        json!({"kind": "report", "input_policy": "synthetic", "inputs": [{
        "name": "example.txt", "media_type": "text/plain", "size_bytes": 8, "sha256": sha256_hex(b"original")
    }], "outputs": []})
    );
    assert_eq!(
        calls[1].body,
        tar_archive(&[
            ("task.md", b"Summarize the input"),
            ("inputs/example.txt", b"original")
        ])
    );
    assert_eq!(calls[1].header("authorization"), None);
    let start: Value = serde_json::from_slice(&calls[2].body).unwrap();
    assert_eq!(start["source_upload"]["object_generation"], 7);
    assert_eq!(start["source_upload"]["sha256"], sha256_hex(&calls[1].body));
}

#[test]
fn preview_refuses_non_files_oversize_invalid_json_and_unsafe_names() {
    let dir = tempfile::tempdir().unwrap();
    let large = dir.path().join("large.txt");
    fs::File::create(&large)
        .unwrap()
        .set_len(1024 * 1024 + 1)
        .unwrap();
    let invalid = dir.path().join("invalid.json");
    fs::write(&invalid, b"{missing:}").unwrap();
    for (inputs, outputs) in [
        (json!([dir.path()]), json!(["safe.txt"])),
        (json!([large]), json!(["safe.txt"])),
        (json!([invalid]), json!(["safe.txt"])),
        (json!([]), json!(["../escape.txt"])),
        (json!([]), json!(["SAFE.txt", "safe.txt"])),
        (json!([]), json!(["NUL.txt"])),
        (json!([]), json!([format!("{}.txt", "a".repeat(77))])),
        (json!([]), json!([])),
    ] {
        let draft = serde_json::from_value(json!({
            "kind":"files", "input_policy":"approved", "task":"Review the sample",
            "inputs": inputs, "outputs": outputs,
        }))
        .unwrap();
        assert!(work::prepare(&draft).is_err());
    }
}

fn sample_report_draft() -> Draft {
    serde_json::from_value(json!({
        "kind":"report", "input_policy":"synthetic", "task":"Review the sample",
        "inputs": [], "outputs": [],
    }))
    .unwrap()
}

#[test]
fn replays_work_start_without_resending_bytes_after_a_lost_reply_or_storage_conflict() {
    for first_failure in ["put", "start", "conflict"] {
        let draft = sample_report_draft();
        let preview = work::prepare(&draft).unwrap().preview();
        let identity = identity_server();
        let mut uploaded = false;
        let mut replayed = false;
        let cloud = fake::serve(
            move |call| match (call.method.as_str(), call.target.as_str()) {
                ("POST", "/v1/runs") if uploaded => {
                    replayed = true;
                    Response::json(
                        200,
                        json!({
                            "run": {"run_id": RUN, "state": "awaiting_upload"},
                            "work_upload_generation": 7,
                        }),
                    )
                }
                ("POST", "/v1/runs") => Response::json(
                    201,
                    json!({
                        "run": {"run_id": RUN, "state": "awaiting_upload"},
                        "upload": {"url": format!("http://{}/storage/source.tar", call.header("host").unwrap()), "headers": {}}
                    }),
                ),
                ("PUT", "/storage/source.tar") => {
                    assert!(!uploaded, "the uploaded archive was sent again");
                    uploaded = true;
                    match first_failure {
                        "put" => Response::hang_up(),
                        "conflict" => Response::empty(412),
                        _ => {
                            let mut reply = Response::empty(200);
                            reply.headers.push(("x-goog-generation".into(), "7".into()));
                            reply
                        }
                    }
                }
                ("POST", target) if target.ends_with(":start") => {
                    if replayed {
                        Response::json(200, json!({"run_id": RUN, "state": "queued"}))
                    } else {
                        Response::hang_up()
                    }
                }
                _ => not_found(),
            },
        );
        let client = client_for(&identity, &cloud);
        let submit = || {
            work::submit(
                &client,
                &draft,
                &preview.approval,
                "test-target",
                "standard",
            )
            .unwrap()
        };
        let first = submit();
        let accepted = if first_failure == "conflict" {
            first
        } else {
            assert_eq!(first.status, "submission_unconfirmed");
            let replay = submit();
            assert_eq!(first.reference, replay.reference);
            replay
        };
        assert_eq!(accepted.status, "queued");
        assert_eq!(
            serde_json::to_value(accepted).unwrap()["reference"]["run_id"],
            RUN
        );
        let calls = cloud.requests.lock().unwrap();
        assert_eq!(calls.iter().filter(|call| call.method == "PUT").count(), 1);
        let replay = calls
            .iter()
            .skip(1)
            .find(|call| call.target == "/v1/runs")
            .unwrap();
        assert_eq!(calls[0].body, replay.body);
        let start: Value = serde_json::from_slice(&calls.last().unwrap().body).unwrap();
        let create: Value = serde_json::from_slice(&replay.body).unwrap();
        assert_eq!(start["canonical_digest"], create["canonical_digest"]);
        assert_eq!(start["source_upload"]["object_generation"], 7);
        assert_eq!(start["source_upload"]["sha256"], sha256_hex(&calls[1].body));
        assert_eq!(start["source_upload"]["size_bytes"], calls[1].body.len());
    }
}

#[test]
fn unusable_work_replies_keep_the_original_run_and_approval_for_replay() {
    for fault in [
        "create_upload",
        "create_state",
        "upload_generation",
        "refresh_auth",
        "start_auth",
        "start_http_auth",
        "start_body",
        "missing_run",
        "empty_state",
        "unknown_state",
        "awaiting_upload",
        "wrong_run",
        "no_upload",
    ] {
        let draft = sample_report_draft();
        let preview = work::prepare(&draft).unwrap().preview();
        let mut token_requests = 0;
        let identity = fake::serve(move |call| match call.target.as_str() {
            "/token" => {
                token_requests += 1;
                if token_requests == 2 && matches!(fault, "start_auth" | "refresh_auth") {
                    Response::empty(401)
                } else {
                    Response::json(200, json!({"access_token": "test-access-token"}))
                }
            }
            target if target.ends_with(":generateIdToken") => {
                Response::json(200, json!({"token": "test.id.token"}))
            }
            _ => not_found(),
        });
        let mut created = false;
        let cloud = fake::serve(move |call| match (call.method.as_str(), call.target.as_str()) {
            ("POST", "/v1/runs") if created => {
                Response::json(200, json!({"run": {"run_id": RUN, "state": "running"}}))
            }
            ("POST", "/v1/runs") => {
                created = true;
                let mut receipt = json!({
                    "run": {"run_id": RUN, "state": "awaiting_upload"},
                    "work_upload_generation": 7,
                });
                match fault {
                    "create_upload" => receipt["work_upload_generation"] = json!("private detail"),
                    "create_state" => receipt["run"]["state"] = json!("private detail"),
                    "no_upload" => {
                        receipt.as_object_mut().unwrap().remove("work_upload_generation");
                    }
                    "upload_generation" | "refresh_auth" => {
                        receipt.as_object_mut().unwrap().remove("work_upload_generation");
                        receipt["upload"] = json!({
                            "url": format!("http://{}/storage/source.tar", call.header("host").unwrap()),
                            "headers": {},
                        });
                        return Response::json(201, receipt);
                    }
                    _ => {}
                }
                Response::json(200, receipt)
            }
            ("PUT", "/storage/source.tar") if fault == "refresh_auth" => Response::empty(412),
            ("PUT", "/storage/source.tar") => Response::empty(200),
            ("POST", target) if target.ends_with(":start") && fault == "start_http_auth" => {
                Response::empty(403)
            }
            ("POST", target) if target.ends_with(":start") => {
                let receipt = match fault {
                    "start_body" => json!({"run_id": RUN}),
                    "missing_run" => json!({"state": "queued"}),
                    "empty_state" => json!({"run_id": RUN, "state": ""}),
                    "unknown_state" => json!({"run_id": RUN, "state": "private detail"}),
                    "awaiting_upload" => json!({"run_id": RUN, "state": "awaiting_upload"}),
                    "wrong_run" => json!({
                        "run_id": "run_1123456789abcdef0123456789abcdef", "state": "queued",
                    }),
                    other => panic!("{other}: unexpectedly sent a start"),
                };
                Response::json(200, receipt)
            }
            _ => not_found(),
        });
        let client = client_for(&identity, &cloud);
        let submit = || {
            serde_json::to_value(
                work::submit(&client, &draft, &preview.approval, "test-target", "standard").unwrap(),
            )
            .unwrap()
        };
        let first = submit();
        assert_eq!(first["status"], "submission_unconfirmed", "{fault}");
        assert_eq!(first["reference"]["run_id"], RUN, "{fault}");
        assert!(!first.to_string().contains("private detail"), "{fault}");
        let replay = submit();
        assert_eq!(replay["status"], "running", "{fault}");
        assert_eq!(replay["reference"], first["reference"], "{fault}");
        let approval = serde_json::to_value(&preview.approval).unwrap();
        assert_eq!(first["request_uuid"], approval["request_uuid"], "{fault}");
        assert_eq!(replay["request_uuid"], first["request_uuid"], "{fault}");
        let calls = cloud.requests.lock().unwrap();
        assert_eq!(calls.first().unwrap().body, calls.last().unwrap().body, "{fault}");
    }
}

#[test]
fn reports_definitive_start_refusal_with_the_original_run_reference() {
    let draft = sample_report_draft();
    let preview = work::prepare(&draft).unwrap().preview();
    let identity = identity_server();
    let cloud = fake::serve(|call| match (call.method.as_str(), call.target.as_str()) {
        ("POST", "/v1/runs") => Response::json(
            200,
            json!({
                "run": {"run_id": RUN, "state": "awaiting_upload"},
                "work_upload_generation": 7,
            }),
        ),
        ("POST", target) if target.ends_with(":start") => Response::json(
            409,
            json!({"error": {"code": "upload_mismatch", "message": "private detail"}}),
        ),
        _ => not_found(),
    });
    let client = client_for(&identity, &cloud);
    let receipt = work::submit(
        &client,
        &draft,
        &preview.approval,
        "test-target",
        "standard",
    )
    .unwrap();
    let receipt = serde_json::to_value(receipt).unwrap();
    assert_eq!(receipt["reference"]["run_id"], RUN);
    assert_eq!(
        receipt["request_uuid"],
        serde_json::to_value(&preview.approval).unwrap()["request_uuid"]
    );
    assert_eq!(receipt["status"], "start_not_accepted");
    assert!(!receipt.to_string().contains("private detail"));
    assert_eq!(cloud.requests.lock().unwrap().len(), 2);
}

#[test]
fn preserves_only_the_typed_expiry_without_the_service_body() {
    for (status, upstream, expected) in [
        (410, "idempotency_expired", "idempotency_expired"),
        (409, "private-detail-in-code", "http_409"),
    ] {
        let draft = sample_report_draft();
        let preview = work::prepare(&draft).unwrap().preview();
        let identity = identity_server();
        let cloud = fake::serve(move |_| {
            Response::json(
                status,
                json!({"error": {"code": upstream, "message": "private detail", "detail": {"fields": ["private-field"]}}}),
            )
        });
        let client = client_for(&identity, &cloud);
        let Err(crate::Error::Http {
            status: actual_status,
            code,
            message,
            retryable: false,
        }) = work::submit(
            &client,
            &draft,
            &preview.approval,
            "test-target",
            "standard",
        )
        else {
            panic!("expected a definitive HTTP refusal");
        };
        assert_eq!(actual_status, status);
        assert_eq!(code, expected);
        assert!(!message.contains("private"));
        assert_eq!(cloud.requests.lock().unwrap().len(), 1);
    }
}

#[test]
fn verifies_owner_attempt_package_and_file_digests_before_exposing_a_result() {
    let source = "a".repeat(64);
    let reference: WorkReference = serde_json::from_value(json!({
        "run_id": RUN, "source_sha256": source, "kind": "files", "outputs": [{"name":"out.json", "media_type":"application/json"}]
    })).unwrap();
    let output = b"{\"answer\":42}";
    let manifest = |report: &[u8], digest| {
        serde_json::to_vec(&json!({
        "schema_version": "mao-work-result/v1", "work_kind": "files",
        "report": {"name":"report.md", "media_type":"text/markdown", "sha256":sha256_hex(report), "size_bytes": report.len()},
        "outputs": [{"name":"out.json", "media_type":"application/json", "sha256":digest, "size_bytes": output.len()}]
    })).unwrap()
    };
    for fault in [
        "none", "owner", "attempt", "fence", "package", "file", "path", "report",
    ] {
        let report = if fault == "report" {
            b"```markdown\n## Sources\n## Open questions\n```\n".as_slice()
        } else {
            REPORT
        };
        let manifest = manifest(
            report,
            sha256_hex(if fault == "file" {
                b"different"
            } else {
                output
            }),
        );
        let output_path = if fault == "path" {
            "outputs/../out.json"
        } else {
            "outputs/out.json"
        };
        let tar = tar_archive(&[
            ("manifest.json", &manifest),
            ("report.md", report),
            (output_path, output),
        ]);
        let identity = identity_server();
        let source = source.clone();
        let run = json!({"run_id": RUN, "owner_id": "owner", "attempt": 1, "fence": 2,
            "state": "succeeded", "claim_id": "claim", "failure": {"message": "do not display"}});
        let control = fake::serve(move |call| {
            if call.target.ends_with("/artifacts") {
                let mut download_run = run.clone();
                match fault {
                    "owner" => download_run["owner_id"] = json!("someone else"),
                    "attempt" => download_run["attempt"] = json!(3),
                    "fence" => download_run["fence"] = json!(4),
                    _ => {}
                }
                let digest = sha256_hex(if fault == "package" {
                    b"different"
                } else {
                    &tar
                });
                Response::json(
                    200,
                    json!({
                        "run":download_run, "source_sha256":source, "base_sha":null,
                        "result":{"run_id":RUN,"attempt":1,"fence":2,"claim_id":"claim","outcome":"succeeded",
                            "work_kind":"files","commit_sha":null,"artifacts":[{"name":"deliverables.tar","sha256":digest,"size_bytes":tar.len()}]},
                        "downloads":{"deliverables.tar":{"url":format!("http://{}/storage/deliverables.tar", call.header("host").unwrap())}}
                    }),
                )
            } else if call.target == "/storage/deliverables.tar" {
                Response::bytes(200, tar.clone())
            } else {
                Response::json(200, run.clone())
            }
        });
        let client = client_for(&identity, &control);
        let status = serde_json::to_value(work::status(&client, &reference).unwrap()).unwrap();
        assert_eq!(
            status,
            json!({"run_id":RUN,"state":"succeeded","attempt":1})
        );
        let result = work::fetch(&client, &reference);
        if fault != "none" {
            assert!(result.is_err(), "accepted mismatched {fault}");
        } else {
            let result = result.unwrap();
            assert_eq!(result.report().as_bytes(), REPORT);
            assert_eq!(result.output("out.json"), Some(output.as_slice()));
        }
    }
}
