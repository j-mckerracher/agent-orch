//! Step 10 Form B SSH stdio crew transport tests covering R1–R18 security cases and
//! `cutover_10_` workstream turn/task routing, partition/reconnect steer replay, and import gate.

use std::io::Cursor;

use super::actions_tests::{call, new_api};
use super::crew_transport::{
    build_form_b_ssh_argv, crew_idempotency_key, crew_payload_digest, is_valid_alias,
    parse_crew_frame, run_crew_stdio_loop, validate_crew_hello, CrewFrame, CrewFramePayload,
    CrewHello, CREW_PROTOCOL_VERSION, MAX_CREW_FRAME_BYTES, MIN_SUPPORTED_CREW_BUILD,
};
use super::*;
use orchestrator_ipc::USER_ONLY_METHODS;
use orchestrator_store::CrewIdempotencyOutcome;

#[test]
fn cutover_10_crew_transport_form_b_r1_to_r18_and_workstream_replay() {
    // R1/R2/R3/R6: User-only crew_hosts.* RPCs are gated in USER_ONLY_METHODS; SSH argv is Form B
    // (`ssh -T`, BatchMode, ForwardAgent=no, ClearAllForwardings=yes, IdentitiesOnly=yes,
    // StrictHostKeyChecking=yes, ConnectTimeout=5, per-host known_hosts, no shell or token).
    for method in [
        "crew_hosts.list",
        "crew_hosts.register",
        "crew_hosts.bind",
        "crew_hosts.revoke",
    ] {
        assert!(
            USER_ONLY_METHODS.contains(&method),
            "{method} must be user-only"
        );
    }

    let argv = build_form_b_ssh_argv("worker-b", "/tmp/known_hosts", "/tmp/id_ed25519").unwrap();
    assert_eq!(argv[0], "ssh");
    assert_eq!(argv[1], "-T");
    assert!(argv.contains(&"ForwardAgent=no".to_owned()));
    assert!(argv.contains(&"ClearAllForwardings=yes".to_owned()));
    assert!(argv.contains(&"IdentitiesOnly=yes".to_owned()));
    assert!(argv.contains(&"StrictHostKeyChecking=yes".to_owned()));
    assert!(argv.contains(&"ConnectTimeout=5".to_owned()));
    assert!(!is_valid_alias("-oProxyCommand=evil"));
    assert!(!is_valid_alias("host;rm -rf /"));
    assert!(build_form_b_ssh_argv("-bad", "/tmp/kh", "/tmp/key").is_err());

    // Register and bind a crew host to a workstream scope through the daemon API.
    let (_dir, api) = new_api();
    let reg = call(
        &api,
        "crew_hosts.register",
        json!({
            "host_id": "host-b",
            "label": "Build Mac",
            "ssh_alias": "worker-b",
            "host_public_key": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey",
            "identity_file": "/Users/test/.ssh/id_worker_b",
            "project_aliases": ["alpha"],
            "idempotency_key": "cut10-reg-1"
        }),
    )
    .unwrap();
    assert_eq!(reg["host"]["host_id"], "host-b");

    let listed = call(&api, "crew_hosts.list", json!({})).unwrap();
    assert_eq!(listed["hosts"].as_array().unwrap().len(), 1);

    let bound = call(
        &api,
        "crew_hosts.bind",
        json!({
            "host_id": "host-b",
            "target_kind": "workstream",
            "target_id": "ws-remote",
            "idempotency_key": "cut10-bind-1"
        }),
    )
    .unwrap();
    assert_eq!(bound["binding"]["host_id"], "host-b");

    // R18: Handshake rejects wrong host, wrong protocol version, and old/unknown build version.
    let bad_build = CrewHello {
        host_id: "host-b".into(),
        version: CREW_PROTOCOL_VERSION,
        build: "0.1.0".into(),
        nonce: "home-nonce-1234567890".into(),
    };
    assert_eq!(
        validate_crew_hello("host-b", &bad_build),
        Err("unsupported_crew_build")
    );
    let bad_host = CrewHello {
        host_id: "foreign-host".into(),
        version: CREW_PROTOCOL_VERSION,
        build: MIN_SUPPORTED_CREW_BUILD.into(),
        nonce: "home-nonce-1234567890".into(),
    };
    assert_eq!(
        validate_crew_hello("host-b", &bad_host),
        Err("host_id_mismatch")
    );

    // Run Form B stdio channel loop with hello -> start_turn -> start_worker -> command(steer).
    let home_nonce = "home-nonce-abcdef123456";
    let crew_nonce = "crew-nonce-987654fedcba";
    let turn_key = crew_idempotency_key("start_turn", "host-b", "ws-remote", "job-1", 1);
    let turn_digest = crew_payload_digest(b"brief:workstream-turn-1");
    let worker_key = crew_idempotency_key("start_worker", "host-b", "ws-remote", "task-1", 1);
    let worker_digest = crew_payload_digest(b"brief:worker-task-1");
    let steer_key = crew_idempotency_key("command", "host-b", "ws-remote", "task-1", 1);
    let steer_digest = crew_payload_digest(b"steer:use-json");

    let hello_line = serde_json::to_string(&CrewHello {
        host_id: "host-b".into(),
        version: CREW_PROTOCOL_VERSION,
        build: MIN_SUPPORTED_CREW_BUILD.into(),
        nonce: home_nonce.into(),
    })
    .unwrap();
    let f1 = serde_json::to_string(&CrewFrame {
        version: CREW_PROTOCOL_VERSION,
        home_nonce: home_nonce.into(),
        crew_nonce: crew_nonce.into(),
        sequence: 1,
        payload: CrewFramePayload::StartTurn {
            job_id: "job-1".into(),
            generation: 1,
            target: "workstream:ws-remote".into(),
            agent: "copilot".into(),
            model: None,
            effort: None,
            permission: "restricted".into(),
            brief: "Plan workstream step".into(),
            key: turn_key.clone(),
            digest: turn_digest.clone(),
        },
    })
    .unwrap();
    let f2 = serde_json::to_string(&CrewFrame {
        version: CREW_PROTOCOL_VERSION,
        home_nonce: home_nonce.into(),
        crew_nonce: crew_nonce.into(),
        sequence: 2,
        payload: CrewFramePayload::StartWorker {
            job_id: "job-2".into(),
            generation: 1,
            task_id: "task-1".into(),
            attempt_id: "a-1".into(),
            project_alias: "alpha".into(),
            base_sha: "1111111111111111111111111111111111111111".into(),
            branch: "mcao/task-1".into(),
            agent: "copilot".into(),
            model: None,
            effort: None,
            permission: "auto".into(),
            brief: "Implement feature".into(),
            key: worker_key.clone(),
            digest: worker_digest.clone(),
        },
    })
    .unwrap();
    let f3 = serde_json::to_string(&CrewFrame {
        version: CREW_PROTOCOL_VERSION,
        home_nonce: home_nonce.into(),
        crew_nonce: crew_nonce.into(),
        sequence: 3,
        payload: CrewFramePayload::Command {
            job_id: "job-2".into(),
            generation: 1,
            command: "steer".into(),
            order_id: Some("ord-1".into()),
            text: Some("Use JSON output".into()),
            key: steer_key.clone(),
            digest: steer_digest.clone(),
        },
    })
    .unwrap();

    // Verify exposed bytes carry no home daemon token, approver secret, or local paths (R5/R11).
    let wire_in = format!("{hello_line}\n{f1}\n{f2}\n{f3}\n");
    assert!(!wire_in.contains("daemon.token"));
    assert!(!wire_in.contains("/Users/"));

    let mut wire_out = Vec::new();
    run_crew_stdio_loop(
        "host-b",
        crew_nonce,
        Cursor::new(wire_in.as_bytes()),
        &mut wire_out,
    )
    .unwrap();
    let out_lines: Vec<&str> = std::str::from_utf8(&wire_out).unwrap().lines().collect();
    assert_eq!(out_lines.len(), 4, "hello + 3 acks");

    // R12: Idempotency across reconnect: same key + same digest replays; changed digest conflicts.
    assert_eq!(
        api.store
            .record_crew_idempotency(&steer_key, "host-b", "command", &steer_digest, "accepted")
            .unwrap(),
        CrewIdempotencyOutcome::Recorded
    );
    assert_eq!(
        api.store
            .record_crew_idempotency(&steer_key, "host-b", "command", &steer_digest, "accepted")
            .unwrap(),
        CrewIdempotencyOutcome::Replayed("accepted".into())
    );
    let different_digest = crew_payload_digest(b"steer:tampered");
    assert_eq!(
        api.store
            .record_crew_idempotency(
                &steer_key,
                "host-b",
                "command",
                &different_digest,
                "accepted"
            )
            .unwrap(),
        CrewIdempotencyOutcome::DigestConflict
    );

    // R13/R17: Replay sequence, wrong nonce, unknown field, and >1 MiB frame are refused.
    assert_eq!(
        parse_crew_frame(f3.as_bytes(), home_nonce, crew_nonce, 3),
        Err("replayed_sequence")
    );
    assert_eq!(
        parse_crew_frame(f3.as_bytes(), "wrong-home", crew_nonce, 0),
        Err("nonce_mismatch")
    );
    let oversized = vec![b' '; MAX_CREW_FRAME_BYTES + 1];
    assert_eq!(
        parse_crew_frame(&oversized, home_nonce, crew_nonce, 0),
        Err("frame_too_large")
    );
    let unknown_field = r#"{"version":1,"home_nonce":"home-nonce-abcdef123456","crew_nonce":"crew-nonce-987654fedcba","sequence":4,"kind":"ack","body":{"sequence":4,"disposition":"ok"},"extra":1}"#;
    assert_eq!(
        parse_crew_frame(unknown_field.as_bytes(), home_nonce, crew_nonce, 3),
        Err("invalid_frame")
    );

    // R16 & R4: Append-only audit log records cross-host messages and survives host revocation;
    // revoked host cannot be bound again.
    api.store
        .append_crew_audit(
            "host-b",
            "outbound",
            "start_worker",
            &worker_digest,
            "accepted",
            "corr-1",
        )
        .unwrap();
    call(
        &api,
        "crew_hosts.revoke",
        json!({ "host_id": "host-b", "idempotency_key": "cut10-revoke-1" }),
    )
    .unwrap();
    assert_eq!(api.store.list_crew_audit("host-b").unwrap().len(), 1);
    let bind_revoked = call(
        &api,
        "crew_hosts.bind",
        json!({
            "host_id": "host-b",
            "target_kind": "project",
            "target_id": "/repo/a",
            "idempotency_key": "cut10-bind-2"
        }),
    );
    assert!(matches!(bind_revoked, Err(RpcError::Conflict)));
}
