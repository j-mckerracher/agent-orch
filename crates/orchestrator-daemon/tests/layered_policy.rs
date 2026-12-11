//! Process-level proof of layered task policy (DPES-692) against the real
//! `orchestrator-daemon` binary and a fake codex CLI (a shell script, so Unix only).
//! The machine layer is saved the only way it can be: the user-only `settings.set`.

#![cfg(unix)]

#[macro_use]
mod support;

use orchestrator_ipc::{Capability, Relay, RelayEvent};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;
use support::process::{connect, Daemon, Layout};
use support::seed;

const WAIT: Duration = Duration::from_secs(30);
const INVALID_PARAMS: i64 = -32602;

struct Rpc {
    relay: Relay,
    frames: Receiver<RelayEvent>,
    next: u64,
}

impl Rpc {
    /// A session that presents the layout's approver secret, as the desktop does.
    fn open(layout: &Layout) -> Self {
        let (events, frames) = mpsc::channel();
        let (relay, welcome) = Relay::open_with_approver(
            &layout.data,
            &Capability::ALL,
            Some(&*layout.approver()),
            move |event| {
                let _ = events.send(event);
            },
        )
        .unwrap();
        assert_eq!(welcome["approver"], true, "approver refused: {welcome}");
        Self {
            relay,
            frames,
            next: 0,
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.relay
            .send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .unwrap();
        loop {
            match self.frames.recv_timeout(WAIT).expect("response in 30 s") {
                RelayEvent::Message(message) if message["id"] == id => return message,
                RelayEvent::Message(_) => {}
                RelayEvent::Closed(reason) => panic!("relay closed: {reason:?}"),
            }
        }
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let response = self.call(method, params);
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }

    fn effective(&mut self, project: &str, task: Value) -> Value {
        let mut params = json!({"project_id": project});
        for (field, value) in task.as_object().unwrap() {
            params[field] = value.clone();
        }
        self.result("projects.effective_policy", params)
    }

    fn machine(&mut self, mode: &str, checks: Value) -> Value {
        self.call(
            "settings.set",
            json!({
                "idempotency_key": format!("machine-{mode}-{}", self.next),
                "policy_defaults": {"mode": mode, "checks": checks},
            }),
        )
    }

    fn project_defaults(&mut self, project: &str, mode: &str, checks: Value) -> Value {
        self.call(
            "projects.set_defaults",
            json!({
                "project_id": project,
                "mode": mode,
                "base_branch": null,
                "branch_prefix": null,
                "checks": checks,
                "merge_method": "squash",
                "idempotency_key": format!("project-{mode}-{}", self.next),
            }),
        )
    }

    /// `tasks.submit` of a task that names no delivery or verification unless `extra` does.
    fn submit(&mut self, project: &str, key: &str, extra: Value) -> Value {
        let mut contract = json!({
            "execution_target": "local",
            "project_id": project,
            "parent_id": null,
            "objective": format!("objective of {key}"),
            "kind": "Implement",
            "agent": "codex",
            "dependencies": [],
            "autonomy": "WorkspaceWrites",
            "max_retries": 0,
            "max_repairs": 0,
            "profile": "standard"
        });
        for (field, value) in extra.as_object().unwrap() {
            contract[field] = value.clone();
        }
        self.call(
            "tasks.submit",
            json!({"idempotency_key": key, "contract": contract}),
        )
    }
}

struct Fixture {
    layout: Layout,
    program: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let layout = Layout::new();
        seed::init_repo(&layout.repo);
        let root = layout.data.parent().unwrap().to_owned();
        let program = root.join("fake-codex");
        fs::write(
            &program,
            "#!/bin/sh\n\
             if [ \"$1\" = exec ] && [ \"$2\" = --help ]; then\n\
               printf '%s\\n' --json --sandbox --ignore-user-config --approve-for-me -m -c\n\
               exit 0\n\
             fi\n\
             case \"$1\" in\n\
             login) echo 'Logged in using ChatGPT'; exit 0;;\n\
             esac\n\
             printf '{\"type\":\"thread.started\",\"thread_id\":\"01a1b721-1f91-7393-ae1d-6aace8e4646a\"}\\n'\n\
             printf '{\"type\":\"turn.started\"}\\n'\n\
             printf '{\"type\":\"turn.completed\"}\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        Self { layout, program }
    }

    fn start(&self) -> Daemon {
        Daemon::start_with_env(
            &self.layout,
            &[("AGENT_ORCH_CODEX_PROGRAM", self.program.as_os_str())],
        )
    }

    fn stop(&self, rpc: Rpc, mut daemon: Daemon) {
        rpc.relay.close();
        connect(&self.layout.data).shutdown().unwrap();
        daemon.wait_for_exit();
    }

    fn project(&self, rpc: &mut Rpc) -> String {
        rpc.result(
            "projects.register",
            json!({"path": self.layout.repo.display().to_string()}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

fn accepted(response: Value) -> Value {
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

fn refused(response: &Value) {
    assert_eq!(response["error"]["code"], INVALID_PARAMS, "{response}");
}

#[test]
fn task_wins_over_project_wins_over_machine_through_the_real_daemon() {
    let fixture = Fixture::new();
    let daemon = fixture.start();
    let mut rpc = Rpc::open(&fixture.layout);
    let project = fixture.project(&mut rpc);

    // With nothing saved, the machine default is direct PR delivery.
    let bare = rpc.effective(&project, json!({}));
    assert_eq!(
        bare["delivery"],
        json!({"value": "PullRequest", "layer": "machine"})
    );
    assert_eq!(
        bare["verification"],
        json!({"value": "None", "layer": "machine"})
    );

    // Machine layer (user-only settings.set) reaches a project with no row.
    accepted(rpc.machine("no-mistakes", json!([["cargo", "test"]])));
    let machine = rpc.effective(&project, json!({}));
    assert_eq!(
        machine["delivery"],
        json!({"value": "PullRequest", "layer": "machine"})
    );
    assert_eq!(machine["verification"]["layer"], "machine");
    assert_ne!(machine["verification"]["value"], json!("None"));

    // A submit with no delivery/verification inherits the machine layer into the stored contract.
    let inherited = accepted(rpc.submit(&project, "inherit-machine", json!({})));
    assert_eq!(
        inherited["contract"]["delivery"], "PullRequest",
        "{inherited}"
    );
    assert_eq!(
        inherited["contract"]["verification"], machine["verification"]["value"],
        "{inherited}"
    );

    // The project row replaces the machine default in full.
    accepted(rpc.project_defaults(&project, "local-only", json!([])));
    let row = rpc.effective(&project, json!({}));
    assert_eq!(
        row["delivery"],
        json!({"value": "LocalReview", "layer": "project"})
    );
    assert_eq!(
        row["verification"],
        json!({"value": "None", "layer": "project"})
    );
    let inherited = accepted(rpc.submit(&project, "inherit-project", json!({})));
    assert_eq!(
        inherited["contract"]["delivery"], "LocalReview",
        "{inherited}"
    );
    assert_eq!(inherited["contract"]["verification"], "None", "{inherited}");

    // The task's own choice wins, field by field.
    let task = rpc.effective(&project, json!({"delivery": "PullRequest"}));
    assert_eq!(
        task["delivery"],
        json!({"value": "PullRequest", "layer": "task"})
    );
    assert_eq!(
        task["verification"],
        json!({"value": "None", "layer": "project"})
    );
    let explicit = accepted(rpc.submit(&project, "explicit", json!({"delivery": "PullRequest"})));
    assert_eq!(
        explicit["contract"]["delivery"], "PullRequest",
        "{explicit}"
    );
    assert_eq!(explicit["contract"]["verification"], "None", "{explicit}");

    fixture.stop(rpc, daemon);
}

#[test]
fn machine_layer_survives_a_restart_and_is_read_back_by_settings_get() {
    let fixture = Fixture::new();
    let daemon = fixture.start();
    let mut rpc = Rpc::open(&fixture.layout);
    let project = fixture.project(&mut rpc);
    accepted(rpc.machine("direct-pr", json!([])));
    fixture.stop(rpc, daemon);

    let daemon = fixture.start();
    let mut rpc = Rpc::open(&fixture.layout);
    let settings = rpc.result("settings.get", Value::Null);
    assert_eq!(
        settings["policy_defaults"],
        json!({"mode": "direct-pr", "checks": []})
    );
    let effective = rpc.effective(&project, json!({}));
    assert_eq!(
        effective["delivery"],
        json!({"value": "PullRequest", "layer": "machine"})
    );
    fixture.stop(rpc, daemon);
}

#[test]
fn invalid_policy_config_is_rejected_and_nothing_is_stored() {
    let fixture = Fixture::new();
    let daemon = fixture.start();
    let mut rpc = Rpc::open(&fixture.layout);
    let project = fixture.project(&mut rpc);

    // no-mistakes needs checks, at the project layer...
    refused(&rpc.project_defaults(&project, "no-mistakes", json!([])));
    assert_eq!(
        rpc.result("projects.get_defaults", json!({"project_id": project}))["defaults"]["mode"],
        "direct-pr",
        "no row was stored"
    );
    // ...and at the machine layer.
    refused(&rpc.machine("no-mistakes", json!([])));
    assert_eq!(
        rpc.result("settings.get", Value::Null)["policy_defaults"],
        json!({"mode": "direct-pr", "checks": []})
    );
    // An unknown mode and a stray field are refused.
    refused(&rpc.machine("yolo", json!([])));
    refused(&rpc.call(
        "settings.set",
        json!({"idempotency_key": "stray", "policy_defaults": {"mode": "direct-pr", "checks": [], "extra": 1}}),
    ));
    // Too many checks.
    let nine: Vec<Value> = (0..9).map(|n| json!(["cargo", format!("t{n}")])).collect();
    refused(&rpc.machine("direct-pr", Value::Array(nine)));
    // An agent that cannot run tasks is refused with the runnable set named.
    let pi = rpc.call(
        "projects.set_defaults",
        json!({
            "project_id": project,
            "mode": "local-only",
            "base_branch": null,
            "branch_prefix": null,
            "checks": [],
            "merge_method": "squash",
            "agent": "pi",
            "idempotency_key": "agent-pi",
        }),
    );
    refused(&pi);
    let detail = pi["error"]["data"].to_string() + &pi["error"]["message"].to_string();
    assert!(
        detail.contains("pi") && detail.contains("codex, claude-code, github-copilot"),
        "{pi}"
    );
    // A bad branch prefix is refused without echoing it back.
    let long_prefix = format!("bad prefix {}", "x".repeat(300));
    let prefix = rpc.call(
        "projects.set_defaults",
        json!({
            "project_id": project,
            "mode": "local-only",
            "base_branch": null,
            "branch_prefix": long_prefix,
            "checks": [],
            "merge_method": "squash",
            "idempotency_key": "prefix-bad",
        }),
    );
    refused(&prefix);
    assert!(!prefix.to_string().contains("xxxxxxxx"), "{prefix}");
    // Nothing was stored by any refusal: effective policy is still the empty default.
    let effective = rpc.effective(&project, json!({}));
    assert_eq!(
        effective["delivery"],
        json!({"value": "PullRequest", "layer": "machine"})
    );

    fixture.stop(rpc, daemon);
}

#[test]
fn the_machine_layer_is_not_settable_without_the_approver() {
    let fixture = Fixture::new();
    let daemon = fixture.start();
    let mut agent = connect(&fixture.layout.data);
    let denied = agent.settings_set(json!({}), "no-approver");
    // An agent session never sets machine policy; settings.set is user-only.
    assert!(denied.is_err(), "{denied:?}");
    let mut rpc = Rpc::open(&fixture.layout);
    let project = fixture.project(&mut rpc);
    assert_eq!(
        rpc.effective(&project, json!({}))["delivery"]["layer"],
        "machine"
    );
    fixture.stop(rpc, daemon);
}

#[test]
fn in_place_project_clamps_inherited_policy_but_refuses_an_explicit_pull_request() {
    let fixture = Fixture::new();
    let daemon = fixture.start();
    let mut rpc = Rpc::open(&fixture.layout);
    let home = fixture.layout.data.parent().unwrap().join("home-dir");
    fs::create_dir(&home).unwrap();
    let home = fs::canonicalize(&home).unwrap();
    accepted(rpc.call(
        "settings.set",
        json!({"idempotency_key": "home", "home_directory": home.display().to_string()}),
    ));
    accepted(rpc.machine("no-mistakes", json!([["cargo", "test"]])));
    let path = home.display().to_string();

    let inherited = rpc.effective(&path, json!({}));
    assert_eq!(
        inherited["delivery"],
        json!({"value": "ReportOnly", "layer": "project"})
    );
    assert_eq!(
        inherited["verification"],
        json!({"value": "None", "layer": "project"})
    );

    let task = accepted(rpc.submit(&path, "home-inherit", json!({})));
    assert_eq!(task["contract"]["delivery"], "ReportOnly", "{task}");
    assert_eq!(task["contract"]["verification"], "None", "{task}");

    refused(&rpc.submit(&path, "home-explicit", json!({"delivery": "PullRequest"})));
    refused(&rpc.submit(
        &path,
        "home-verify",
        json!({"verification": {"Commands": {"commands": [["true"]]}}}),
    ));

    fixture.stop(rpc, daemon);
}
