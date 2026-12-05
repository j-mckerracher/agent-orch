//! Coordinator and review capability behavior through the public `Client` and
//! `Server` API. These tests use no platform-specific socket code, so they also
//! compile and run on Windows.

use crate::{
    ApproverSecret, Capability, Client, IpcError, IpcEvent, RpcError, RpcHandler, Server,
    ServerConfig,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Recorder {
    capabilities: Vec<Capability>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl Recorder {
    fn new(capabilities: Vec<Capability>) -> Arc<Self> {
        Arc::new(Self {
            capabilities,
            calls: Mutex::new(Vec::new()),
        })
    }
}

impl RpcHandler for Recorder {
    fn capabilities(&self) -> Vec<Capability> {
        self.capabilities.clone()
    }

    fn dispatch(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), params.clone()));
        if method == "review.request_changes" {
            return Err(RpcError::Conflict);
        }
        Ok(json!({"method": method, "params": params}))
    }

    fn events_after(&self, _: i64, _: usize) -> Result<Vec<IpcEvent>, RpcError> {
        Ok(Vec::new())
    }

    fn keep_alive(&self) -> bool {
        true
    }
}

/// The server closes an unsubscribed connection that sends nothing for this
/// long. Tests keep several clients open while connecting others, so it must
/// far exceed the pipe-setup and scheduling gaps of a loaded Windows host.
/// Tests that open more than one client drop them before shutdown, so the
/// server never waits for this timeout to reap a worker.
const STREAM_TIMEOUT: Duration = Duration::from_secs(5);

/// The approver secret every server here is given and every client here presents. The review
/// methods that change a decision are user-only (DPES-1105), so a client without it is refused.
const TEST_APPROVER: &str = "1111111111111111111111111111111111111111111111111111111111111111";

fn serve(dir: &Path, handler: &Arc<Recorder>) -> JoinHandle<()> {
    let dir = dir.to_path_buf();
    let handler = handler.clone();
    thread::spawn(move || {
        Server::serve_with_handler(
            ServerConfig::new(dir, "coordinator-review-test")
                .with_idle_timeout(Duration::from_secs(30))
                .with_stream_timeout(STREAM_TIMEOUT)
                .with_approver(ApproverSecret::from_wire(TEST_APPROVER).unwrap()),
            handler,
        )
        .unwrap();
    })
}

fn connect(dir: &Path, capabilities: &[Capability]) -> Client {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let approver = Arc::new(ApproverSecret::from_wire(TEST_APPROVER).unwrap());
        match Client::connect_with_approver(
            dir,
            capabilities,
            crate::DEFAULT_IO_TIMEOUT,
            Some(approver),
        ) {
            Ok(client) => return client,
            Err(error) => {
                assert!(Instant::now() < deadline, "daemon not ready: {error}");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[test]
fn capability_set_names_are_unique_and_round_trip() {
    let names: BTreeSet<_> = Capability::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(names.len(), Capability::ALL.len());
    assert!(Capability::ALL.contains(&Capability::Coordinator));
    assert!(Capability::ALL.contains(&Capability::Review));
    assert!(names.contains("coordinator") && names.contains("review"));
    for capability in Capability::ALL {
        let encoded = serde_json::to_value(capability).unwrap();
        assert_eq!(encoded, json!(capability.as_str()));
        assert_eq!(
            serde_json::from_value::<Capability>(encoded).unwrap(),
            capability
        );
    }
}

#[test]
fn client_wrappers_send_the_documented_methods_and_parameters() {
    let dir = TempDir::new().unwrap();
    let handler = Recorder::new(vec![Capability::Coordinator, Capability::Review]);
    let daemon = serve(dir.path(), &handler);
    let mut client = connect(dir.path(), &[Capability::Coordinator, Capability::Review]);

    client
        .review_request_approval(json!({"task_id": "t1"}))
        .unwrap();
    client
        .review_evidence("t1", Some("a1"), Some("src/lib.rs"))
        .unwrap();
    assert!(matches!(
        client.review_request_changes("a1", &"a".repeat(40), "fix", "k3"),
        Err(IpcError::Conflict)
    ));

    let calls = handler.calls.lock().unwrap().clone();
    let methods: Vec<_> = calls.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(
        methods,
        [
            "review.request_approval",
            "review.evidence",
            "review.request_changes"
        ]
    );
    assert_eq!(
        calls[1].1,
        json!({"task_id": "t1", "approval_id": "a1", "path": "src/lib.rs"})
    );
    assert_eq!(calls[2].1["candidate_commit"], "a".repeat(40));

    client.shutdown().unwrap();
    daemon.join().unwrap();
}

#[test]
fn methods_are_unavailable_without_the_negotiated_capability() {
    let dir = TempDir::new().unwrap();
    let handler = Recorder::new(vec![
        Capability::Health,
        Capability::Coordinator,
        Capability::Review,
    ]);
    let daemon = serve(dir.path(), &handler);
    let mut client = connect(dir.path(), &[Capability::Health, Capability::Coordinator]);

    assert!(client.reports_list(json!({})).is_ok());
    assert!(matches!(
        client.review_evidence("t1", None, None),
        Err(IpcError::UnsupportedCapability)
    ));
    assert!(matches!(
        client.review_request_approval(json!({"task_id": "t1"})),
        Err(IpcError::UnsupportedCapability)
    ));
    let calls = handler.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "review calls never reached the handler");
    assert_eq!(calls[0].0, "reports.list");

    client.shutdown().unwrap();
    daemon.join().unwrap();
}

#[test]
fn a_handler_without_review_never_exposes_review_methods() {
    let dir = TempDir::new().unwrap();
    let handler = Recorder::new(vec![Capability::Health, Capability::Coordinator]);
    let daemon = serve(dir.path(), &handler);
    let mut client = connect(dir.path(), &[Capability::Health, Capability::Coordinator]);
    assert_eq!(
        client.capabilities().unwrap(),
        [Capability::Health, Capability::Coordinator]
    );
    let mut other = Client::connect_with_capabilities(dir.path(), &[Capability::Review]).unwrap();
    assert!(matches!(
        other.review_evidence("t1", None, None),
        Err(IpcError::UnsupportedCapability)
    ));
    assert!(handler.calls.lock().unwrap().is_empty());
    drop(other);
    client.shutdown().unwrap();
    daemon.join().unwrap();
}

fn dispatched(handler: &Recorder) -> Vec<String> {
    handler
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(method, _)| method.clone())
        .collect()
}

/// Asserts the server rejected `method` for lack of the capability, and not
/// for any other reason such as a dropped connection.
fn assert_unsupported(client: &mut Client, method: &str, needs: &str) {
    let result = client.call(method, json!({}));
    assert!(
        matches!(result, Err(IpcError::UnsupportedCapability)),
        "{method} must need the {needs} capability, got {result:?}"
    );
}

/// Calls `method` with its capability and asserts that the handler ran exactly
/// once more, with the handler's own result reaching the client.
fn assert_dispatched(client: &mut Client, handler: &Recorder, method: &str) {
    let mut expected = dispatched(handler);
    let result = client.call(method, json!({}));
    expected.push(method.to_owned());
    assert_eq!(
        dispatched(handler),
        expected,
        "{method} did not reach the handler; client saw {result:?}"
    );
    if method == "review.request_changes" {
        assert!(
            matches!(result, Err(IpcError::Conflict)),
            "{method} must surface the handler's conflict, got {result:?}"
        );
    } else {
        let value = result.unwrap_or_else(|error| panic!("{method} failed: {error:?}"));
        assert_eq!(value["method"], method);
    }
}

#[test]
fn server_gates_each_method_on_its_own_capability() {
    let coordinator_methods = ["reports.list", "conversations.get"];
    let review_methods = [
        "review.request_approval",
        "review.evidence",
        "review.request_changes",
    ];
    let dir = TempDir::new().unwrap();
    let handler = Recorder::new(vec![
        Capability::Health,
        Capability::Coordinator,
        Capability::Review,
    ]);
    let daemon = serve(dir.path(), &handler);

    // `Client::call` skips the client-side gate, so these reach the server.
    let mut review_only = connect(dir.path(), &[Capability::Health, Capability::Review]);
    for method in coordinator_methods {
        assert_unsupported(&mut review_only, method, "coordinator");
    }
    // Idle `review_only` past the stale 50 ms limit that once dropped it on
    // Windows, so Unix runs also exercise a connection that sits unused.
    thread::sleep(Duration::from_millis(200));
    let mut coordinator_only = connect(dir.path(), &[Capability::Health, Capability::Coordinator]);
    for method in review_methods {
        assert_unsupported(&mut coordinator_only, method, "review");
    }
    assert_eq!(dispatched(&handler), Vec::<String>::new());

    for method in coordinator_methods {
        assert_dispatched(&mut coordinator_only, &handler, method);
    }
    // `review_only` has been idle through all of the above; it must still be
    // connected and dispatch each review method to the handler.
    for method in review_methods {
        assert_dispatched(&mut review_only, &handler, method);
    }
    assert_eq!(
        dispatched(&handler),
        coordinator_methods
            .iter()
            .chain(&review_methods)
            .map(|method| (*method).to_owned())
            .collect::<Vec<_>>()
    );

    drop(review_only);
    coordinator_only.shutdown().unwrap();
    daemon.join().unwrap();
}

#[test]
fn removed_coordinator_methods_are_unknown_methods() {
    use crate::client::read_token;
    use crate::protocol::{self, RpcId, RpcRequest, RpcResponse};
    use crate::transport::connect as connect_local;

    let dir = TempDir::new().unwrap();
    let handler = Recorder::new(vec![
        Capability::Health,
        Capability::Coordinator,
        Capability::ConversationHistory,
        Capability::Review,
    ]);
    let daemon = serve(dir.path(), &handler);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match connect_local(dir.path()) {
            Ok(stream) => break stream,
            Err(_) => {
                assert!(Instant::now() < deadline, "daemon not ready");
                thread::sleep(Duration::from_millis(20));
            }
        }
    };
    stream.set_timeouts(STREAM_TIMEOUT).unwrap();
    let handshake = RpcRequest {
        jsonrpc: "2.0".into(),
        id: RpcId::Number(1.into()),
        method: "handshake".into(),
        params: json!({
            "token": read_token(dir.path()).unwrap(),
            "versions": [1],
            "capabilities": [
                Capability::Health.as_str(),
                Capability::Coordinator.as_str(),
                Capability::ConversationHistory.as_str(),
            ],
        }),
    };
    protocol::write(&mut stream, &handshake).unwrap();
    let welcome = protocol::read::<RpcResponse>(&mut stream).unwrap();
    assert!(welcome.error.is_none(), "handshake refused");

    // Each removed name is an unknown method, as `no.such.method` is: the server answers -32601
    // before any capability gate, so the handler never sees the call.
    for (index, method) in [
        "coordinator.send_message",
        "coordinator.propose",
        "coordinator.get",
        "coordinator.clear",
        "coordinator.remove",
        "coordinator.restore",
        "coordinator.set_scope",
        "no.such.method",
    ]
    .into_iter()
    .enumerate()
    {
        let request = RpcRequest {
            jsonrpc: "2.0".into(),
            id: RpcId::Number(((index + 2) as u64).into()),
            method: method.into(),
            params: json!({}),
        };
        protocol::write(&mut stream, &request).unwrap();
        let response = protocol::read::<RpcResponse>(&mut stream).unwrap();
        let error = response.error.expect("expected JSON-RPC error response");
        assert_eq!(error.code, -32601, "{method} must return -32601");
    }
    assert!(handler.calls.lock().unwrap().is_empty());

    drop(stream);
    connect(dir.path(), &[Capability::Health]).shutdown().unwrap();
    daemon.join().unwrap();
}
