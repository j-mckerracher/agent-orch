//! Executor behavior against real git repositories and real child processes.
//! The fake agents are shell scripts, so these tests run on Unix only and are
//! not Windows evidence.

use super::*;
use crate::api::admission::AdmissionConfig;
use crate::api::DaemonApi;
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ModelSelection, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::landing::{CheckState, PrState};
use orchestrator_core::pr_feedback::{Comment, Feedback};
use orchestrator_core::records::Project;
use orchestrator_core::task::{AuditEvent, TaskState};
use orchestrator_core::task::{Session, SessionState};
use orchestrator_git::github::{CheckDetail, GitHub, PullRequestView, RepoRef};
use orchestrator_git::github_fake::{FakeGitHub, Method};
use orchestrator_host_metrics::{
    Meter, MeterId, MeterKind, MeterState, Snapshot, Thresholds, Unit,
};
use orchestrator_ipc::{RpcError, RpcHandler};
use orchestrator_store::{AgentChoice, DispatchDefaults, SettingsPatch};
use orchestrator_store::{PullRequestSeen, ReplyKind, WatchState};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;
use std::sync::atomic::AtomicU32;
use std::time::Instant;
use tempfile::TempDir;

pub(crate) const THREAD_STARTED: &str = r#"printf '{"type":"thread.started","thread_id":"01a1b721-1f91-7393-ae1d-6aace8e4646a"}\n'
printf '{"type":"turn.started"}\n'
"#;
pub(crate) const TURN_COMPLETED: &str = "printf '{\"type\":\"turn.completed\"}\\n'\n";

pub(crate) struct Fixture {
    root: TempDir,
    pub(crate) repo: PathBuf,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let root = TempDir::new().unwrap();
        let repo = fs::canonicalize(root.path()).unwrap().join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "--initial-branch=main"]);
        run_git(&repo, &["config", "user.name", "executor test"]);
        run_git(&repo, &["config", "user.email", "executor@example.invalid"]);
        fs::write(repo.join("sample.txt"), "base\n").unwrap();
        run_git(&repo, &["add", "sample.txt"]);
        run_git(&repo, &["commit", "-m", "initial"]);
        Self { root, repo }
    }

    fn data(&self) -> PathBuf {
        let data = self.root.path().join("data");
        fs::create_dir_all(&data).unwrap();
        data
    }

    fn project_id(&self) -> String {
        self.repo.display().to_string()
    }

    fn register(&self, store: &SqliteStore) {
        // Registering twice (a second daemon over the same data) is harmless.
        let _ = store.register_project(&Project {
            id: self.project_id(),
            root_path: self.project_id(),
            settings: json!({}),
        });
    }

    pub(crate) fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.root.path().join(name);
        let help = if body.contains("--help") {
            ""
        } else {
            "if [ \"$1\" = '--help' ] || { [ \"$1\" = 'exec' ] && [ \"$2\" = '--help' ]; }; then\n\
              printf '%s\\n' --json --sandbox --ignore-user-config --skip-git-repo-check --approve-for-me --ephemeral -m -c \
              -p --verbose --output-format --include-partial-messages --permission-mode --permission-prompts --restricted \
              --strict-mcp-config --tools --allowedTools --disallowedTools --allow-dangerously-skip-permissions --model --effort \
              --plugin-dir --agent \
              --prompt --log-level --no-auto-update --no-ask-user --no-custom-instructions --disable-builtin-mcps --disallow-temp-dir \
              --usage-output-file -C --allow-tool --deny-tool --allow-all --assisted-approval --max-ai-credits \
              --add-dir --session-id --resume\n\
              exit 0\nfi\n"
        };
        fs::write(&path, format!("#!/bin/sh\n{help}{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    pub(crate) fn marker(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Provisional Standard assignment of `contract` on this repo's real HEAD, the commit
    /// every launch of the task branches from.
    fn assignment(&self, contract: &TaskContract) -> TaskAssignment {
        let head = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(head.status.success(), "git rev-parse HEAD failed");
        let base = String::from_utf8(head.stdout).unwrap();
        TaskAssignment::provisional(AssignmentProfile::Standard, contract, base.trim())
            .expect("provisional standard assignment")
    }

    fn config(&self, data: &Path, program: &Path) -> ExecutorConfig {
        ExecutorConfig {
            worktrees_root: data.join("worktrees"),
            clock: PassClock::system(),
            export_user_id: None,
            cloud_caps: CloudCaps::default(),
            cloud_uploads: Arc::default(),
            cloud_dispatch_hold: Arc::default(),
            provider_limits: Arc::default(),
            cloud_reference_dependencies: false,
            cloud_run: Err(crate::executor::CloudRunSettingsError::Missing(
                "AGENT_ORCH_CLOUD_TARGET",
            )),
            data_dir: data.to_owned(),
            codex_program: Some(program.to_owned()),
            claude_program: None,
            pi_program: None,
            copilot_credit_cap: false,
            // Never probe a real copilot from a test: a missing path is a fact.
            copilot_program: Some(self.root.path().join("no-such-copilot")),
            // Never probe a real omp from a test: a missing path is a fact.
            omp_program: Some(self.root.path().join("no-such-omp")),
            treehouse_program: test_treehouse_program(),
            copilot_sign_in: Default::default(),
            omp_signed_in: Default::default(),
            compatibility: Default::default(),
            limits: WorkerLimits::default(),
            work_pause_gate: Arc::default(),
            treehouse_pools: Vec::new(),
            admission: Default::default(),
            poll: Duration::from_millis(25),
            battery_source: Some(Arc::new(|| BatteryReading::Unavailable)),
            battery_sample_ttl: crate::battery::SAMPLE_TTL,
            wait_for_exit_before_identity: false,
            probe_timeout: Duration::from_secs(5),
            harness_check_timeout: super::HARNESS_CHECK_TIMEOUT,
            harness_check_scratch_root: std::env::temp_dir(),
            diagnostics: orchestrator_diagnostics::Diagnostics::memory(),
            catalog_timeout: Duration::from_secs(5),
            catalog_wait: Duration::from_secs(5),
            catalog_ttl: Duration::from_secs(5 * 60),
            load: Default::default(),
            load_feed: false,
            locate_workflow_agent: fixture_workflow_agent,
            fetch_pull_request_branch: fixture_fetch_branch,
            steer: Arc::default(),
            cloud: Default::default(),
        }
    }

    pub(crate) fn api(&self, program: &Path) -> DaemonApi {
        self.api_with(program, |_| {})
    }

    pub(crate) fn api_with(
        &self,
        program: &Path,
        adjust: impl FnOnce(&mut ExecutorConfig),
    ) -> DaemonApi {
        let data = self.data();
        self.register(&SqliteStore::new(&data.join("store.sqlite")).unwrap());
        let mut config = self.config(&data, program);
        adjust(&mut config);
        DaemonApi::with_executor(&data, config).unwrap()
    }

    /// [`Self::api_with`] with a GitHub double, so the watch reads the pull requests a test scripts.
    pub(crate) fn api_with_github(
        &self,
        program: &Path,
        github: Arc<FakeGitHub>,
        adjust: impl FnOnce(&mut ExecutorConfig),
    ) -> DaemonApi {
        let data = self.data();
        self.register(&SqliteStore::new(&data.join("store.sqlite")).unwrap());
        let mut config = self.config(&data, program);
        adjust(&mut config);
        DaemonApi::with_executor_using(&data, config, github as Arc<dyn GitHub>).unwrap()
    }

    fn submit(&self, api: &DaemonApi, key: &str, max_retries: u32) -> String {
        self.submit_full(api, key, "codex", max_retries, &[])
    }

    /// A Codex task at Restricted, the only level at which Codex can wait and be resumed.
    fn submit_restricted(&self, api: &DaemonApi, key: &str, max_retries: u32) -> String {
        self.submit_at(api, key, "codex", max_retries, &[], Some("restricted"))
    }

    fn submit_full(
        &self,
        api: &DaemonApi,
        key: &str,
        agent: &str,
        max_retries: u32,
        dependencies: &[&str],
    ) -> String {
        self.submit_at(api, key, agent, max_retries, dependencies, None)
    }

    fn submit_copilot_with_model(&self, api: &DaemonApi, key: &str, model: &str) -> String {
        let task = api
            .dispatch(
                "tasks.submit",
                json!({
                    "idempotency_key": key,
                    "contract": {
                        "execution_target": "local",
                        "project_id": self.project_id(),
                        "parent_id": null,
                        "objective": format!("objective of {key}"),
                        "kind": "Implement",
                        "agent": "github-copilot",
                        "dependencies": [],
                        "verification": "None",
                        "delivery": "ReportOnly",
                        "autonomy": "WorkspaceWrites",
                        "max_retries": 0,
                        "max_repairs": 0,
                        "profile": "standard",
                        "model_selection": {"model": model}
                    }
                }),
            )
            .unwrap();
        task["contract"]["id"].as_str().unwrap().to_owned()
    }

    /// `permission` of `None` leaves the task default (Auto).
    fn submit_at(
        &self,
        api: &DaemonApi,
        key: &str,
        agent: &str,
        max_retries: u32,
        dependencies: &[&str],
        permission: Option<&str>,
    ) -> String {
        let task = api
            .dispatch(
                "tasks.submit",
                json!({
                    "idempotency_key": key,
                    "contract": {
                        "project_id": self.project_id(),
                        "parent_id": null,
                        "objective": format!("objective of {key}"),
                        "kind": "Implement",
                        "agent": agent,
                        "execution_target": "local",
                        "dependencies": dependencies,
                        "verification": "None",
                        "delivery": "ReportOnly",
                        "autonomy": "WorkspaceWrites",
                        "max_retries": max_retries,
                        "max_repairs": 0,
                        "profile": "standard",
                        "permission": permission
                    }
                }),
            )
            .unwrap();
        task["contract"]["id"].as_str().unwrap().to_owned()
    }
}

/// The workflow agent every launch gets unless a test overrides the seam.
/// A real plugin root, so a launch can stage it. Its files are the minimum the workflow agent needs.
fn fixture_workflow_agent() -> Option<WorkflowAgent> {
    let plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pstack");
    workflow_agent::plugin_at(&plugin)
}

fn no_workflow_agent() -> Option<WorkflowAgent> {
    None
}

/// What the fixture workflow agent adds to the Claude task argv, after the level's own flags.
const FIXTURE_AGENT_FLAGS: [&str; 4] = [
    "--plugin-dir",
    "<status>/plugin",
    "--agent",
    "pstack:workflow-agent",
];

/// What the fixture workflow agent adds to the Copilot task argv, after the level's own flags.
const FIXTURE_COPILOT_AGENT_FLAGS: [&str; 4] = [
    "--add-dir",
    "<status>/plugin",
    "--agent",
    "pstack-workflow-agent",
];

/// The Codex developer instructions the fixture workflow agent sends: its body, then the staged
/// skill path under the status directory (`<status>` after normalization).
const FIXTURE_CODEX_INSTRUCTIONS: &str = "developer_instructions=\"Read the workflow-router skill first.\\n\\nThe workflow-router skill is at <status>/plugin/workflow-router/SKILL.md; read it in full first.\"";

/// The constants above describe the real fixture plugin: its body and the skill path the
/// workflow agent points at. A change to the fixture fails here, not in every argv test.
#[test]
fn fixture_workflow_agent_matches_the_argv_constants() {
    let agent = fixture_workflow_agent().expect("the fixture plugin loads");
    let argv = CodexAdapter::args_for_task(
        PermissionLevel::Restricted,
        "x",
        None,
        None,
        Some(&agent),
        &[],
    )
    .unwrap();
    let instructions = argv
        .iter()
        .find(|arg| arg.starts_with("developer_instructions="))
        .unwrap();
    // The launch passes the staged copy, so the source path stands for `<status>/plugin`.
    let staged = instructions.replace(&agent.plugin_dir.display().to_string(), "<status>/plugin");
    assert_eq!(staged, FIXTURE_CODEX_INSTRUCTIONS);
}

fn with_flags<'a>(mut argv: Vec<&'a str>, flags: &[&'a str]) -> Vec<&'a str> {
    argv.extend_from_slice(flags);
    argv
}

fn run_git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn task(api: &DaemonApi, task_id: &str) -> Value {
    api.dispatch("tasks.get", json!({"task_id": task_id}))
        .unwrap()
}

pub(crate) fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_state(api: &DaemonApi, task_id: &str, state: &str) -> Value {
    wait_until(&format!("task {task_id} to be {state}"), || {
        task(api, task_id)["state"] == state
    });
    task(api, task_id)
}

fn succeeding_agent(fixture: &Fixture) -> PathBuf {
    fixture.script(
        "ok-agent",
        &format!("{THREAD_STARTED}echo produced > agent-output.txt\n{TURN_COMPLETED}"),
    )
}

fn waiting_agent(fixture: &Fixture, release: &Path) -> PathBuf {
    fixture.script(
        "waiting-agent",
        &format!(
            "{THREAD_STARTED}while [ ! -f '{}' ]; do sleep 0.05; done\necho produced > agent-output.txt\n{TURN_COMPLETED}",
            release.display()
        ),
    )
}

#[test]
fn submitted_task_runs_to_succeeded_with_every_transition_journaled() {
    let fixture = Fixture::new();
    let api = fixture.api(&succeeding_agent(&fixture));
    let task_id = fixture.submit(&api, "run-1", 0);

    let done = wait_state(&api, &task_id, "Succeeded");
    assert_eq!(done["attempts"][0]["state"], "Succeeded");
    assert_eq!(done["sessions"][0]["state"], "Exited");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let workspaces: Vec<_> = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .filter(|workspace| workspace.task_id == task_id)
        .collect();
    assert_eq!(workspaces.len(), 1);
    let worktree = PathBuf::from(&workspaces[0].path);
    // The candidate is a commit on the task branch, not an uncommitted file.
    let log = Command::new("git")
        .arg("-C")
        .arg(&worktree)
        .args(["show", "--stat", "--format=%s", "HEAD"])
        .output()
        .unwrap();
    let log = String::from_utf8(log.stdout).unwrap();
    assert!(log.contains("agent-orch candidate"), "{log}");
    assert!(log.contains("agent-output.txt"), "{log}");
    // The primary checkout is untouched.
    assert!(!fixture.repo.join("agent-output.txt").exists());

    // Every state change is already a durable, streamable journal event.
    let kinds: Vec<String> = store
        .stream_events_after(0, 200)
        .unwrap()
        .into_iter()
        .filter(|event| event.task_id == task_id)
        .map(|event| event.kind)
        .collect();
    let transitions = kinds
        .iter()
        .filter(|kind| kind.as_str() == "task.transition")
        .count();
    // Admit, ExecutionStarted, CandidateReady, VerificationNotRun.
    assert_eq!(transitions, 4, "{kinds:?}");
    for expected in ["task.created", "workspace.added"] {
        assert!(
            kinds.iter().any(|kind| kind == expected),
            "{expected}: {kinds:?}"
        );
    }
    assert!(
        kinds
            .iter()
            .filter(|kind| kind.starts_with("attempt."))
            .count()
            >= 3,
        "attempt created, running and candidate-ready: {kinds:?}"
    );
    assert!(
        kinds
            .iter()
            .filter(|kind| kind.starts_with("session."))
            .count()
            >= 3,
        "session created, running and exited: {kinds:?}"
    );
    api.shutdown();
}

#[test]
fn a_missing_workflow_agent_refuses_the_launch_with_a_cannot_start_reason() {
    let fixture = Fixture::new();
    let record = fixture.marker("argv");
    let api = fixture.api_with(&recording_agent(&fixture, &record), |config| {
        config.locate_workflow_agent = no_workflow_agent;
    });
    let task_id = fixture.submit(&api, "no-workflow-agent", 0);

    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(failed["attempts"][0]["state"], "Failed");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some(worker_environment::PLUGIN_MISSING)
    );
    assert!(
        !record.exists(),
        "the agent must not start without its plugin"
    );
    api.shutdown();
}

#[test]
fn a_claude_cli_without_the_agent_flags_launches_plain_and_warns_naming_the_flag() {
    let fixture = Fixture::new();
    let record = fixture.marker("argv");
    // An older Claude CLI: its help offers none of the agent's flags.
    let program = fixture.script(
        "old-claude",
        &format!(
            "if [ \"$1\" = \"--help\" ]; then\n\
             printf '%s\\n' -p --verbose --output-format --include-partial-messages --permission-mode \\\n\
             --permission-prompts --restricted --strict-mcp-config --tools --allowedTools \\\n\
             --disallowedTools --model --effort --add-dir --session-id --resume\n\
             exit 0\nfi\n\
             printf '%s\\n' \"$@\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\n\
             {THREAD_STARTED}{TURN_COMPLETED}",
            record.display()
        ),
    );
    let mut diagnostics = None;
    let api = fixture.api_with(&program, |config| {
        config.claude_program = Some(program.clone());
        diagnostics = Some(config.diagnostics.clone());
    });
    // The submit-time check measures the plain argv, so the submission is accepted.
    let task_id = fixture.submit_full(&api, "old-claude", "claude-code", 0, &[]);

    wait_until("the agent to record its argv", || record.exists());
    let argv = fs::read_to_string(&record).unwrap();
    assert!(
        !argv.contains("--plugin-dir") && !argv.contains("--agent"),
        "{argv}"
    );
    let lines = diagnostics.unwrap().lines().join("\n");
    assert!(
        lines.contains("\"event\":\"workflow_agent_unsupported\"")
            && lines.contains("--plugin-dir")
            && lines.contains(&format!("\"task_id\":\"{task_id}\"")),
        "{lines}"
    );
}

/// A scripted agent that prints one final message before it finishes, in the event shape the
/// codex adapter reads its `last_message` from.
fn messaging_agent(fixture: &Fixture, message: &str) -> PathBuf {
    let event = format!(
        r#"{{"type":"item.completed","item":{{"id":"item_0","type":"agent_message","text":"{message}"}}}}"#
    );
    fixture.script(
        "messaging-agent",
        &format!("{THREAD_STARTED}printf '%s\\n' '{event}'\n{TURN_COMPLETED}"),
    )
}

/// `kind` of the contract `Fixture::submit_full` builds is fixed to `Implement`; a scout needs
/// the other kind, so this submits the same contract with `Investigate`.
fn submit_kind(fixture: &Fixture, api: &DaemonApi, key: &str, kind: &str) -> String {
    let task = api
        .dispatch(
            "tasks.submit",
            json!({
                "idempotency_key": key,
                "contract": {
                    "execution_target": "local",
                    "project_id": fixture.project_id(),
                    "parent_id": null,
                    "objective": format!("objective of {key}"),
                    "kind": kind,
                    "agent": "codex",
                    "dependencies": [],
                    "verification": "None",
                    "delivery": "ReportOnly",
                    "autonomy": "WorkspaceWrites",
                    "max_retries": 0,
                    "max_repairs": 0,
                    "profile": "standard"
                }
            }),
        )
        .unwrap();
    task["contract"]["id"].as_str().unwrap().to_owned()
}

/// A Codex Implement task that delivers by its own pull request, at Restricted so the fixture's
/// Codex run can wait and resume.
fn submit_pull_request(fixture: &Fixture, api: &DaemonApi, key: &str) -> String {
    let task = api
        .dispatch(
            "tasks.submit",
            json!({
                "idempotency_key": key,
                "contract": {
                    "execution_target": "local",
                    "project_id": fixture.project_id(),
                    "parent_id": null,
                    "objective": format!("objective of {key}"),
                    "kind": "Implement",
                    "agent": "codex",
                    "dependencies": [],
                    "verification": "None",
                    "delivery": "PullRequest",
                    "autonomy": "WorkspaceWrites",
                    "max_retries": 0,
                    "max_repairs": 0,
                    "profile": "standard",
                    "permission": "restricted"
                }
            }),
        )
        .unwrap();
    task["contract"]["id"].as_str().unwrap().to_owned()
}

#[test]
fn a_worker_that_opened_its_pull_request_waits_for_it_and_a_resumed_run_that_ends_waits_again() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["pr-opened https://github.com/acme/widgets/pull/7 feat/DPES-1108_pr-wait"],
    );
    let api = fixture.api(&program);
    let task_id = submit_pull_request(&fixture, &api, "pr-opened-1");
    wait_state(&api, &task_id, "Waiting");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt_id = format!("{task_id}-attempt-1");
    let parked = store.get(&task_id).unwrap();
    assert_eq!(
        parked.events.last(),
        Some(&AuditEvent::WorkerAwaitingPullRequest)
    );
    assert!(store.open_questions().unwrap().is_empty());
    assert!(store.attempt_reported_pull_request(&attempt_id).unwrap());

    api.dispatch(
        "tasks.message",
        json!({
            "task_id": task_id,
            "text": "The pull request is open; keep watching it.",
            "idempotency_key": "pr-message-1"
        }),
    )
    .unwrap();
    wait_until("the resumed run to end", || {
        store
            .get(&task_id)
            .is_ok_and(|task| task.sessions.len() == 2 && task.state == TaskState::Waiting)
    });
    let task = store.get(&task_id).unwrap();
    assert_eq!(task.attempts[0].state, AttemptState::Waiting);
    assert!(
        !task.events.contains(&AuditEvent::CandidateRecorded),
        "a worker that reported its pull request never reaches verification"
    );
    assert_eq!(
        task.events.last(),
        Some(&AuditEvent::WorkerAwaitingPullRequest)
    );
    let workstream = api
        .dispatch(
            "workstreams.create",
            json!({
                "title": "PR completion boundary",
                "summary": "",
                "idempotency_key": "pr-completion-workstream"
            }),
        )
        .unwrap();
    let workstream_id = workstream["id"].as_str().unwrap();
    let objective = api
        .dispatch(
            "workstreams.add_objective",
            json!({
                "workstream_id": workstream_id,
                "title": "Deliver verified change",
                "gates": [
                    {"description": "Code changes independently verified"},
                    {"description": "Pull request merged"}
                ],
                "idempotency_key": "pr-completion-objective"
            }),
        )
        .unwrap();
    api.dispatch(
        "workstreams.link_task",
        json!({
            "workstream_id": workstream_id,
            "task_id": task_id,
            "objective_id": objective["id"],
            "idempotency_key": "pr-completion-link"
        }),
    )
    .unwrap();
    let snapshot = api
        .dispatch("workstreams.get", json!({"workstream_id": workstream_id}))
        .unwrap();
    assert_eq!(
        snapshot["objectives"][0]["gates"],
        json!([
            {
                "id": "gate-1",
                "description": "Code changes independently verified",
                "state": "pending",
                "evidence_task_id": null
            },
            {
                "id": "gate-2",
                "description": "Pull request merged",
                "state": "pending",
                "evidence_task_id": null
            }
        ]),
        "a worker's PR claim and waiting task do not satisfy either delivery gate"
    );
    api.shutdown();
}

#[test]
fn a_pull_request_wait_survives_a_restart_with_its_claim_still_to_check() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["pr-opened https://github.com/acme/widgets/pull/7 feat/DPES-1108_pr-wait"],
    );
    let api = fixture.api(&program);
    let task_id = submit_pull_request(&fixture, &api, "pr-restart-1");
    wait_state(&api, &task_id, "Waiting");
    api.shutdown();

    let api = fixture.api(&program);
    let other = fixture.submit(&api, "plain", 0);
    wait_state(&api, &other, "Succeeded");
    assert_eq!(task(&api, &task_id)["state"], "Waiting");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    assert!(store.open_questions().unwrap().is_empty());
    assert_eq!(store.claims_to_check(10).unwrap().len(), 1);
    api.shutdown();
}

#[test]
fn a_finished_scout_leaves_its_last_message_as_a_redacted_report_and_a_ship_leaves_none() {
    let fixture = Fixture::new();
    // A credential shape the diagnostics redactor masks; a bare long word is masked only in the
    // copy a relay hands a model (`report::relay_block`), not in the stored report.
    let secret = "SECRETVALUE1234";
    let api = fixture.api(&messaging_agent(
        &fixture,
        &format!("The slow query is in the loader, password={secret}"),
    ));
    let scout = submit_kind(&fixture, &api, "scout-1", "Investigate");
    wait_state(&api, &scout, "Succeeded");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let report = store
        .task_report(&scout)
        .unwrap()
        .expect("a scout leaves a report");
    assert!(
        report.body.contains("The slow query is in the loader"),
        "{}",
        report.body
    );
    assert!(!report.body.contains(secret), "{}", report.body);
    assert!(!report.truncated && report.relayed_at.is_none());

    // This agent changes nothing, so an implement task ends Failed; it still leaves no report.
    let ship = submit_kind(&fixture, &api, "ship-1", "Implement");
    wait_state(&api, &ship, "Failed");
    assert_eq!(store.task_report(&ship).unwrap(), None);
    api.shutdown();
}

#[test]
fn an_implement_agent_that_changes_nothing_fails_with_the_empty_change_set_reason() {
    let fixture = Fixture::new();
    let api = fixture.api(&messaging_agent(
        &fixture,
        "I read the loader and found nothing to change.",
    ));
    let task_id = fixture.submit(&api, "no-op-1", 0);

    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(failed["attempts"][0]["state"], "Failed");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some("The agent exited without changing any files. Last message: I read the loader and found nothing to change.")
    );
    assert_eq!(
        attempt.summary.as_deref(),
        Some("I read the loader and found nothing to change.")
    );
    assert_eq!(attempt.changed_files, Some(0));
    api.shutdown();
}

#[test]
fn an_investigate_agent_that_changes_nothing_still_produces_a_candidate() {
    let fixture = Fixture::new();
    let api = fixture.api(&messaging_agent(&fixture, "The loader is the slow part."));
    let scout = submit_kind(&fixture, &api, "scout-no-change", "Investigate");

    let done = wait_state(&api, &scout, "Succeeded");
    assert_eq!(done["attempts"][0]["state"], "Succeeded");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&scout).unwrap()[0];
    assert_eq!(attempt.failure_reason, None);
    assert_eq!(attempt.changed_files, Some(0));
    assert_eq!(
        attempt.summary.as_deref(),
        Some("The loader is the slow part.")
    );
    api.shutdown();
}

#[test]
fn every_agent_exit_failure_stores_a_reason() {
    // The agent exits without ever completing a turn.
    let fixture = Fixture::new();
    let agent = fixture.script("silent-agent", &format!("{THREAD_STARTED}exit 3\n"));
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "silent-1", 0);
    wait_state(&api, &task_id, "Failed");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some("The agent failed: agent exited with code 3.")
    );
    assert_eq!(attempt.summary, None);
    api.shutdown();

    // The agent completes a turn with a message, then exits non-zero: the message is kept.
    let fixture = Fixture::new();
    let event = r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"Stopped halfway."}}"#;
    let agent = fixture.script(
        "stops-after-turn",
        &format!("{THREAD_STARTED}printf '%s\\n' '{event}'\n{TURN_COMPLETED}exit 3\n"),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "stopped-1", 0);
    wait_state(&api, &task_id, "Failed");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    // A non-zero exit reaches the store as a protocol failure, which carries the message only
    // inside its reason, so the attempt has no separate summary.
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some("The agent failed: agent exited with code 3; last message: Stopped halfway.")
    );
    assert_eq!(attempt.summary, None);
    assert_eq!(attempt.changed_files, None);
    api.shutdown();
}

#[test]
fn a_candidate_records_its_changed_file_count_and_last_message() {
    let fixture = Fixture::new();
    let event = r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"Added both files."}}"#;
    let agent = fixture.script(
        "two-file-agent",
        &format!(
            "{THREAD_STARTED}echo one > one.txt\necho two > two.txt\nprintf '%s\\n' '{event}'\n{TURN_COMPLETED}"
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "two-files-1", 0);

    wait_state(&api, &task_id, "Succeeded");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(attempt.changed_files, Some(2));
    assert_eq!(attempt.summary.as_deref(), Some("Added both files."));
    api.shutdown();
}

#[test]
fn a_commit_the_agent_made_is_the_candidate_when_its_tree_is_clean() {
    let fixture = Fixture::new();
    let agent = fixture.script(
        "self-committing-agent",
        &format!(
            "{THREAD_STARTED}echo one > one.txt\ngit add one.txt\n\
             git -c user.name=Agent -c user.email=agent@example.com commit -q -m agent-work\n\
             {TURN_COMPLETED}"
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "self-commit-1", 0);

    wait_state(&api, &task_id, "Succeeded");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(attempt.changed_files, Some(1));
    api.shutdown();
}

#[test]
fn every_commit_of_a_local_candidate_names_its_task_requester_and_correlation_id() {
    let fixture = Fixture::new();
    let agent = fixture.script(
        "two-commit-agent",
        &format!(
            "{THREAD_STARTED}echo one > one.txt\ngit add one.txt\n\
             git -c user.name=Agent -c user.email=agent@example.com commit -q -m agent-one\n\
             echo two > two.txt\ngit add two.txt\n\
             git -c user.name=Agent -c user.email=agent@example.com commit -q -m agent-two\n\
             {TURN_COMPLETED}"
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "stamped-candidate-1", 0);

    wait_state(&api, &task_id, "Succeeded");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let workspace = store
        .latest_workspace_for_task(&task_id)
        .unwrap()
        .expect("the candidate keeps its workspace");
    let log = Command::new("git")
        .current_dir(&workspace.path)
        .args(["log", "--reverse", "--format=%B%x00"])
        .arg(format!("{}..HEAD", workspace.base_commit))
        .output()
        .unwrap();
    let messages: Vec<String> = String::from_utf8_lossy(&log.stdout)
        .split('\0')
        .map(|message| message.trim().to_owned())
        .filter(|message| !message.is_empty())
        .collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    let correlation = messages[0]
        .lines()
        .find_map(|line| line.strip_prefix("Correlation-Id: "))
        .expect("the candidate's commits carry a correlation id")
        .to_owned();
    for message in &messages {
        assert!(
            message
                .lines()
                .any(|line| line == format!("Task: {task_id}")),
            "{message}"
        );
        assert!(
            message.lines().any(|line| line.starts_with("Requester: ")),
            "{message}"
        );
        assert!(
            message
                .lines()
                .any(|line| line == format!("Correlation-Id: {correlation}")),
            "{message}"
        );
    }
    assert_eq!(
        store.task_for_correlation_id(&correlation).unwrap(),
        Some(task_id.clone())
    );
    assert_eq!(
        task(&api, &task_id)["attempts"][0]["correlation_id"].as_str(),
        Some(correlation.as_str())
    );
    api.shutdown();
}

#[test]
fn the_daemons_git_calls_in_a_slot_run_no_hook_the_agent_wrote() {
    let fixture = Fixture::new();
    let marker = fixture.marker("hook-ran");
    let agent = fixture.script(
        "hooking-agent",
        &format!(
            "{THREAD_STARTED}mkdir hooks\n\
             printf '%s\\n' '#!/bin/sh' \"touch '{0}'\" > hooks/pre-commit\n\
             chmod +x hooks/pre-commit\n\
             git config core.hooksPath \"$PWD/hooks\"\n\
             echo dirty > dirty.txt\n{TURN_COMPLETED}",
            marker.display()
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "hooked-1", 0);

    wait_state(&api, &task_id, "Succeeded");
    assert!(
        !marker.exists(),
        "the agent's pre-commit hook ran under the daemon"
    );
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    // dirty.txt, and the hooks/pre-commit script the agent wrote, are both candidate files.
    assert_eq!(attempt.changed_files, Some(2));
    api.shutdown();
}

#[test]
fn a_restricted_implement_task_is_refused_before_its_agent_starts() {
    let fixture = Fixture::new();
    let record = fixture.marker("argv");
    let program = recording_agent(&fixture, &record);
    let api = fixture.api_with(&program, |config| {
        config.claude_program = Some(program.clone());
    });
    let mut contract = launch_contract(&fixture, "claude-code");
    contract["permission"] = json!("restricted");
    let task = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "restricted-implement", "contract": contract}),
        )
        .unwrap();
    let task_id = task["contract"]["id"].as_str().unwrap().to_owned();

    let failed = wait_state(&api, &task_id, "Failed");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some(worker_environment::RESTRICTED_NO_SHELL)
    );
    assert!(!record.exists(), "the agent must not start without a shell");
    // The desktop reads the level and the notice at the top level of the record.
    assert_eq!(failed["permission_level"], "restricted");
    assert_eq!(failed["tools_notice"]["kind"], "lacked_tools");
    assert_eq!(failed["tools_notice"]["tools"], json!(["shell"]));
    let listed = api.dispatch("tasks.list", Value::Null).unwrap();
    let listed = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["contract"]["id"] == task_id.as_str())
        .unwrap();
    assert_eq!(listed["tools_notice"]["kind"], "lacked_tools");
    api.shutdown();
}

#[test]
fn a_task_view_states_its_level_and_a_read_only_task_has_no_notice() {
    let fixture = Fixture::new();
    let api = fixture.api(&succeeding_agent(&fixture));
    let mut contract = launch_contract(&fixture, "codex");
    contract["kind"] = json!("Investigate");
    contract["permission"] = json!("restricted");
    let task = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "scout-restricted", "contract": contract}),
        )
        .unwrap();
    let task_id = task["contract"]["id"].as_str().unwrap().to_owned();

    let done = wait_state(&api, &task_id, "Succeeded");
    assert_eq!(done["permission_level"], "restricted");
    assert_eq!(done["tools_notice"], Value::Null);
    api.shutdown();
}

/// A contract whose work item names `input`, so the launch must copy it.
fn contract_naming_input(fixture: &Fixture, input: &Path) -> Value {
    let mut contract = launch_contract(fixture, "codex");
    contract["work_item"] = json!({
        "source": {"kind": "text", "reference": null},
        "title": "Spec",
        "ask": format!("Match the spec at {}.", input.display()),
        "acceptance_criteria": [{"text": "Matches the spec.", "drafted": false, "confirmed": true}]
    });
    contract
}

#[test]
fn a_named_input_is_copied_into_the_status_directory_and_the_source_is_untouched() {
    let fixture = Fixture::new();
    let input = fixture.data().join("spec.md");
    fs::write(&input, "the spec\n").unwrap();
    let agent = fixture.script(
        "staging-agent",
        &format!("echo staged > agent-output.txt\n{THREAD_STARTED}{TURN_COMPLETED}"),
    );
    let api = fixture.api(&agent);
    let contract = contract_naming_input(&fixture, &input);
    let task = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "staged-input", "contract": contract}),
        )
        .unwrap();
    let task_id = task["contract"]["id"].as_str().unwrap().to_owned();

    wait_state(&api, &task_id, "Succeeded");
    let status = fixture.data().join("task-status").join(&task_id).join("1");
    assert_eq!(
        fs::read_to_string(status.join("inputs/1-spec.md")).unwrap(),
        "the spec\n"
    );
    assert!(status.join("plugin/workflow-router/SKILL.md").is_file());
    assert_eq!(fs::read_to_string(&input).unwrap(), "the spec\n");
    api.shutdown();
}

#[test]
fn a_named_input_that_is_missing_refuses_the_launch_with_a_cannot_start_reason() {
    let fixture = Fixture::new();
    let record = fixture.marker("argv");
    let api = fixture.api(&recording_agent(&fixture, &record));
    let input = fixture.data().join("missing-spec.md");
    let task = api
        .dispatch(
            "tasks.submit",
            json!({
                "idempotency_key": "missing-input",
                "contract": contract_naming_input(&fixture, &input)
            }),
        )
        .unwrap();
    let task_id = task["contract"]["id"].as_str().unwrap().to_owned();

    wait_state(&api, &task_id, "Failed");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some(worker_environment::INPUT_MISSING)
    );
    assert!(
        !record.exists(),
        "the agent must not start without its input"
    );
    api.shutdown();
}

#[test]
fn usage_reported_by_the_agent_is_recorded_and_silence_stays_unknown() {
    let fixture = Fixture::new();
    let usage_turn = r#"printf '{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":50,"reasoning_output_tokens":20}}\n'
"#;
    let reporting = fixture.script(
        "usage-agent",
        &format!("{THREAD_STARTED}echo produced > agent-output.txt\n{usage_turn}"),
    );
    let api = fixture.api(&reporting);
    let task_id = fixture.submit(&api, "usage-1", 0);
    wait_state(&api, &task_id, "Succeeded");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let params = json!({
        "timezone": "UTC",
        "utc_offset_seconds": 0,
        "window_start_unix_ms": now - 3_600_000,
        "window_end_unix_ms": now + 3_600_000,
    });
    let summary = api.dispatch("usage.summary", params.clone()).unwrap();
    let codex = &summary["providers"][0];
    assert_eq!(codex["provider"], "codex");
    assert_eq!(codex["reported"]["input_tokens"], 600);
    assert_eq!(codex["reported"]["cache_read_tokens"], 400);
    assert_eq!(codex["reported"]["output_tokens"], 50);
    assert_eq!(codex["cost_status"], "unknown");
    api.shutdown();

    let quiet_fixture = Fixture::new();
    let api = quiet_fixture.api(&succeeding_agent(&quiet_fixture));
    let task_id = quiet_fixture.submit(&api, "usage-2", 0);
    wait_state(&api, &task_id, "Succeeded");
    let summary = api.dispatch("usage.summary", params).unwrap();
    let codex = &summary["providers"][0];
    assert_eq!(codex["sessions"], 1);
    assert_eq!(codex["token_status"], "unknown");
    assert!(codex["reported"]["input_tokens"].is_null());
    api.shutdown();
}

#[test]
fn failed_agent_fails_the_task_and_retry_appends_a_second_attempt() {
    let fixture = Fixture::new();
    let first_ran = fixture.marker("first-ran");
    let agent = fixture.script(
        "flaky-agent",
        &format!(
            "{THREAD_STARTED}if [ -f '{0}' ]; then echo produced > agent-output.txt; {TURN_COMPLETED} exit 0; fi\ntouch '{0}'\nexit 3\n",
            first_ran.display()
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "flaky-1", 1);

    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(failed["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(failed["attempts"][0]["state"], "Failed");

    let retry = json!({"task_id": task_id, "idempotency_key": "retry-1"});
    let queued = api.dispatch("tasks.retry", retry.clone()).unwrap();
    assert!(queued["state"] == "Queued" || queued["state"] == "Running");
    let done = wait_state(&api, &task_id, "Succeeded");
    let attempts = done["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "the failed attempt is never erased");
    assert_eq!(attempts[0]["state"], "Failed");
    assert_eq!(attempts[1]["state"], "Succeeded");
    assert_eq!(attempts[1]["attempt_number"], 2);

    // Replaying the same key returns the recorded answer and starts nothing.
    assert_eq!(api.dispatch("tasks.retry", retry).unwrap(), queued);
    assert_eq!(
        task(&api, &task_id)["attempts"].as_array().unwrap().len(),
        2
    );
    api.shutdown();
}

/// A scripted agent that reports a provider limit as its final message, then exits non-zero.
fn usage_limited_agent(fixture: &Fixture, name: &str) -> PathBuf {
    let message = r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"You have reached your usage limit."}}"#;
    fixture.script(
        name,
        &format!("{THREAD_STARTED}printf '%s\\n' '{message}'\n{TURN_COMPLETED}exit 3\n"),
    )
}

fn save_dispatch_defaults(fixture: &Fixture, defaults: DispatchDefaults) {
    SqliteStore::new(&fixture.data().join("store.sqlite"))
        .unwrap()
        .update_orchestrator_settings(&SettingsPatch {
            dispatch_defaults: Some(defaults),
            ..SettingsPatch::default()
        })
        .unwrap();
}

fn backup_of(agent: &str) -> AgentChoice {
    AgentChoice {
        agent: agent.to_owned(),
        selection: ModelSelection::default(),
    }
}

#[test]
fn a_provider_limit_requeues_the_task_once_on_its_role_backup_and_says_so() {
    let fixture = Fixture::new();
    let limited = usage_limited_agent(&fixture, "limited-codex");
    let ran = fixture.marker("backup-ran");
    let backup = fixture.script(
        "backup-claude",
        &format!(
            "touch '{}'\n{THREAD_STARTED}{TURN_COMPLETED}",
            ran.display()
        ),
    );
    let mut limits = None;
    let mut diagnostics = None;
    let api = fixture.api_with(&limited, |config| {
        config.claude_program = Some(backup.clone());
        limits = Some(config.provider_limits.clone());
        diagnostics = Some(config.diagnostics.clone());
    });
    save_dispatch_defaults(
        &fixture,
        DispatchDefaults {
            default_agent: Some("codex".to_owned()),
            implementation_backup: Some(backup_of("claude-code")),
            ..DispatchDefaults::default()
        },
    );
    let task_id = fixture.submit_full(&api, "limit-1", "", 1, &[]);

    wait_until("the backup to run", || ran.exists());
    wait_until("the backup attempt to end", || {
        let record = task(&api, &task_id);
        record["attempts"].as_array().unwrap().len() == 2
            && record["state"] != "Queued"
            && record["state"] != "Running"
    });
    let record = task(&api, &task_id);
    assert_eq!(record["attempts"][0]["state"], "Failed");
    assert!(limits.unwrap().is_limited("codex", Instant::now()));
    let lines = diagnostics.unwrap().lines().join("\n");
    assert!(
        lines.contains("\"event\":\"provider_failover_queued\"")
            && lines.contains("\"from_agent\":\"codex\"")
            && lines.contains("\"to_agent\":\"claude-code\""),
        "{lines}"
    );
    assert!(lines.contains("\"event\":\"provider_failover\""), "{lines}");
    let sessions = api
        .dispatch("sessions.list", json!({"task_id": task_id}))
        .unwrap();
    assert_eq!(sessions[0]["effective_configuration"]["agent"], "codex");
    assert_eq!(
        sessions[1]["effective_configuration"]["agent"],
        "claude-code"
    );
    api.shutdown();
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    assert!(store.open_cancellation_owners().unwrap().is_empty());
}

#[test]
fn an_explicitly_named_primary_agent_is_not_switched_on_a_provider_limit() {
    let fixture = Fixture::new();
    let limited = usage_limited_agent(&fixture, "limited-codex");
    let mut limits = None;
    let mut diagnostics = None;
    let api = fixture.api_with(&limited, |config| {
        limits = Some(config.provider_limits.clone());
        diagnostics = Some(config.diagnostics.clone());
    });
    save_dispatch_defaults(
        &fixture,
        DispatchDefaults {
            default_agent: Some("codex".to_owned()),
            implementation_backup: Some(backup_of("claude-code")),
            ..DispatchDefaults::default()
        },
    );
    // The submission names codex, so codex runs to the end even though a backup is set.
    let task_id = fixture.submit(&api, "named-primary-1", 1);
    wait_state(&api, &task_id, "Failed");
    api.shutdown();

    let record = SqliteStore::new(&fixture.data().join("store.sqlite"))
        .unwrap()
        .get(&task_id)
        .unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert_eq!(record.attempts.len(), 1);
    assert!(limits.unwrap().is_limited("codex", Instant::now()));
    let lines = diagnostics.unwrap().lines().join("\n");
    assert!(!lines.contains("provider_failover"), "{lines}");
}

#[test]
fn a_backup_that_cannot_run_the_admitted_level_is_never_launched() {
    assert!(!launches_at("codex", PermissionLevel::Extended));
    assert!(launches_at("codex", PermissionLevel::Auto));
    assert!(launches_at("claude-code", PermissionLevel::Extended));
}

#[test]
fn pull_request_ownership_follows_the_agent_that_runs() {
    let owns = |agent: &str| {
        worker_environment::owns_pull_request(
            TaskKind::Implement,
            DeliveryPolicy::PullRequest,
            false,
            true,
            true,
            true,
            agent,
            PermissionLevel::Auto,
        )
    };
    assert!(owns("claude-code"));
    assert!(!owns("codex"));
}

#[test]
fn a_provider_limit_on_an_agent_that_is_not_the_role_primary_is_not_requeued() {
    let fixture = Fixture::new();
    let limited = usage_limited_agent(&fixture, "limited-codex");
    let mut limits = None;
    let mut diagnostics = None;
    let api = fixture.api_with(&limited, |config| {
        limits = Some(config.provider_limits.clone());
        diagnostics = Some(config.diagnostics.clone());
    });
    // codex is this role's backup here, so the attempt that hit the limit ran the backup.
    save_dispatch_defaults(
        &fixture,
        DispatchDefaults {
            default_agent: Some("claude-code".to_owned()),
            implementation_backup: Some(backup_of("codex")),
            ..DispatchDefaults::default()
        },
    );
    let task_id = fixture.submit(&api, "explicit-limit-1", 1);
    wait_state(&api, &task_id, "Failed");
    // Shutdown waits for the attempt's supervisor, so a requeue would already be recorded.
    api.shutdown();

    let record = SqliteStore::new(&fixture.data().join("store.sqlite"))
        .unwrap()
        .get(&task_id)
        .unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert_eq!(record.attempts.len(), 1);
    assert!(limits.unwrap().is_limited("codex", Instant::now()));
    let lines = diagnostics.unwrap().lines().join("\n");
    assert!(!lines.contains("provider_failover"), "{lines}");
}

#[test]
fn a_provider_limit_with_no_retries_left_fails_the_task_without_a_requeue() {
    let fixture = Fixture::new();
    let limited = usage_limited_agent(&fixture, "limited-codex");
    let mut limits = None;
    let mut diagnostics = None;
    let api = fixture.api_with(&limited, |config| {
        limits = Some(config.provider_limits.clone());
        diagnostics = Some(config.diagnostics.clone());
    });
    save_dispatch_defaults(
        &fixture,
        DispatchDefaults {
            default_agent: Some("codex".to_owned()),
            implementation_backup: Some(backup_of("claude-code")),
            ..DispatchDefaults::default()
        },
    );
    let task_id = fixture.submit_full(&api, "no-retries-1", "", 0, &[]);
    wait_state(&api, &task_id, "Failed");
    api.shutdown();

    let record = SqliteStore::new(&fixture.data().join("store.sqlite"))
        .unwrap()
        .get(&task_id)
        .unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert_eq!(record.attempts.len(), 1);
    assert!(limits.unwrap().is_limited("codex", Instant::now()));
    let lines = diagnostics.unwrap().lines().join("\n");
    assert!(!lines.contains("provider_failover_queued"), "{lines}");
}

#[test]
fn retry_is_bounded_by_the_contract_and_only_for_failed_tasks() {
    let fixture = Fixture::new();
    let agent = fixture.script("failing-agent", &format!("{THREAD_STARTED}exit 3\n"));
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "bounded-1", 1);
    wait_state(&api, &task_id, "Failed");

    api.dispatch(
        "tasks.retry",
        json!({"task_id": task_id, "idempotency_key": "retry-a"}),
    )
    .unwrap();
    wait_until("second attempt to fail", || {
        let record = task(&api, &task_id);
        record["state"] == "Failed" && record["attempts"].as_array().unwrap().len() == 2
    });
    // max_retries is 1 and two attempts exist: the budget is spent.
    assert_eq!(
        api.dispatch(
            "tasks.retry",
            json!({"task_id": task_id, "idempotency_key": "retry-b"})
        ),
        Err(RpcError::Conflict)
    );
    assert_eq!(
        task(&api, &task_id)["attempts"].as_array().unwrap().len(),
        2
    );

    // A task that has not failed (it waits on the failed one) cannot be retried.
    let second = fixture.submit_full(&api, "not-failed-1", "codex", 5, &[&task_id]);
    assert_eq!(task(&api, &second)["state"], "Queued");
    assert_eq!(
        api.dispatch(
            "tasks.retry",
            json!({"task_id": second, "idempotency_key": "retry-c"})
        ),
        Err(RpcError::Conflict)
    );
    assert_eq!(
        api.dispatch(
            "tasks.retry",
            json!({"task_id": "missing", "idempotency_key": "retry-d"})
        ),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        api.dispatch("tasks.retry", json!({"task_id": second})),
        Err(RpcError::InvalidParams)
    );
    api.shutdown();
}

#[test]
fn an_abandoned_prelaunch_attempt_does_not_spend_a_retry() {
    let fixture = Fixture::new();
    let program = fixture.script("failing-agent", &format!("{THREAD_STARTED}exit 3\n"));
    let task_id = "abandoned-launch";
    let mut contract = queued_contract(&fixture, task_id);
    contract.max_retries = 1;
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    fixture.register(&store);
    admit(&store, &fixture, &contract);
    let attempt_id = format!("{task_id}-attempt-1");
    store
        .add_attempt(
            task_id,
            &Attempt {
                id: attempt_id.clone(),
                task_id: task_id.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    store
        .update_attempt_state(task_id, &attempt_id, AttemptState::Cancelled)
        .unwrap();

    let api = fixture.api(&program);
    wait_state(&api, task_id, "Failed");
    api.dispatch(
        "tasks.retry",
        json!({"task_id": task_id, "idempotency_key": "retry-real-failure"}),
    )
    .unwrap();
    wait_state(&api, task_id, "Failed");
    let history: Vec<_> = store
        .get(task_id)
        .unwrap()
        .attempts
        .iter()
        .map(|attempt| (attempt.attempt_number, attempt.state))
        .collect();
    assert_eq!(
        history,
        [
            (1, AttemptState::Cancelled),
            (2, AttemptState::Failed),
            (3, AttemptState::Failed),
        ]
    );
    assert_eq!(
        api.dispatch(
            "tasks.retry",
            json!({"task_id": task_id, "idempotency_key": "retry-exhausted"}),
        ),
        Err(RpcError::Conflict)
    );
    api.shutdown();
}

#[test]
fn scheduler_limits_hold_and_a_finished_task_releases_its_slot() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let api = fixture.api_with(&waiting_agent(&fixture, &release), |config| {
        config
            .limits
            .set(SchedulerLimits::new(Some(1), Some(1)).unwrap());
    });
    let first = fixture.submit(&api, "limit-1", 0);
    let second = fixture.submit(&api, "limit-2", 0);

    wait_state(&api, &first, "Running");
    // The second task would fit in the queue but never exceeds the limit.
    thread::sleep(Duration::from_millis(400));
    assert_eq!(task(&api, &second)["state"], "Queued");
    let running = [&first, &second]
        .into_iter()
        .filter(|id| task(&api, id)["state"] == "Running")
        .count();
    assert_eq!(running, 1);

    fs::write(&release, "go").unwrap();
    wait_state(&api, &first, "Succeeded");
    wait_state(&api, &second, "Succeeded");
    api.shutdown();
}

#[test]
fn a_forced_task_starts_past_a_full_worker_pool_and_only_a_queued_task_can_be_forced() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let api = fixture.api_with(&waiting_agent(&fixture, &release), |config| {
        config
            .limits
            .set(SchedulerLimits::new(Some(1), Some(1)).unwrap());
    });
    let first = fixture.submit(&api, "force-1", 0);
    let second = fixture.submit(&api, "force-2", 0);
    wait_state(&api, &first, "Running");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &second)["state"], "Queued");

    assert_eq!(
        api.dispatch(
            "tasks.force_start",
            json!({"task_id": first, "idempotency_key": "force-running"})
        ),
        Err(RpcError::Conflict)
    );
    assert_eq!(
        api.dispatch(
            "tasks.force_start",
            json!({"task_id": "missing", "idempotency_key": "force-missing"})
        ),
        Err(RpcError::NotFound)
    );
    api.dispatch(
        "tasks.force_start",
        json!({"task_id": second, "idempotency_key": "force-queued"}),
    )
    .unwrap();

    wait_state(&api, &second, "Running");
    assert_eq!(task(&api, &first)["state"], "Running");
    fs::write(&release, "go").unwrap();
    wait_state(&api, &first, "Succeeded");
    wait_state(&api, &second, "Succeeded");
    api.shutdown();
}

#[test]
fn a_closed_load_gate_keeps_a_queued_task_queued_and_leaves_a_running_task_alone() {
    use crate::api::load::tests::close_gate;
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let load = Arc::new(crate::api::load::LoadHandle::default());
    let shared = load.clone();
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.load = shared;
    });
    let running = fixture.submit(&api, "load-running", 0);
    wait_state(&api, &running, "Running");

    close_gate(&load);
    let queued = fixture.submit(&api, "load-queued", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &queued)["state"], "Queued");
    assert_eq!(task(&api, &running)["state"], "Running");

    // The running task finishes as usual; the closed gate still holds the queued one.
    fs::write(&release, "go").unwrap();
    wait_state(&api, &running, "Succeeded");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &queued)["state"], "Queued");
    api.shutdown();
}

#[test]
fn opening_the_load_gate_starts_a_queued_task_without_waiting_for_the_poll() {
    use crate::api::load::tests::{at, close_gate, cpu};
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let load = Arc::new(crate::api::load::LoadHandle::default());
    let shared = load.clone();
    // The poll is far longer than the wait below, so only the wake can start the task.
    let last = close_gate(&load);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.load = shared;
        config.poll = Duration::from_secs(60);
    });
    let queued = fixture.submit(&api, "load-wake", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &queued)["state"], "Queued");

    for n in 1..=8 {
        load.record(cpu(0.0), at(last, n));
    }

    wait_state(&api, &queued, "Running");
    fs::write(&release, "go").unwrap();
    wait_state(&api, &queued, "Succeeded");
    api.shutdown();
}

#[test]
fn work_paused_holds_queued_tasks_refuses_force_start_and_resumes_promptly_on_unpause() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    // Long poll interval proves resuming via settings.set wakes the executor immediately.
    let api = fixture.api_with(&waiting_agent(&fixture, &release), |config| {
        config.poll = Duration::from_secs(60);
    });
    let running = fixture.submit(&api, "pause-running", 0);
    wait_state(&api, &running, "Running");

    // Pause work via settings.set.
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "pause-1", "work_paused": true}),
    )
    .unwrap();

    let queued = fixture.submit(&api, "pause-queued", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &queued)["state"], "Queued");
    assert_eq!(task(&api, &running)["state"], "Running");

    // queue.snapshot reports work_paused detail and tasks.force_start is refused while paused.
    let snap = api.dispatch("queue.snapshot", Value::Null).unwrap();
    let entry = snap["queued"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["task_id"] == queued)
        .unwrap();
    assert_eq!(entry["waiting_detail"], "work_paused");
    assert_eq!(
        api.dispatch(
            "tasks.force_start",
            json!({"task_id": queued, "idempotency_key": "force-while-paused"}),
        ),
        Err(RpcError::Conflict)
    );

    // The already-running task finishes while work stays paused; the queued task still waits.
    fs::write(&release, "go").unwrap();
    wait_state(&api, &running, "Succeeded");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &queued)["state"], "Queued");

    // Resume work via settings.set: executor wakes promptly without waiting for the 60s poll.
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "resume-1", "work_paused": false}),
    )
    .unwrap();
    wait_state(&api, &queued, "Succeeded");
    api.shutdown();
}

#[test]
fn cancelling_a_running_task_stops_the_agent_through_its_owner() {
    let fixture = Fixture::new();
    let pid_file = fixture.marker("agent.pid");
    let agent = fixture.script(
        "sleeping-agent",
        &format!(
            "{THREAD_STARTED}echo $$ > '{}'\nexec sleep 60\n",
            pid_file.display()
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "cancel-1", 0);
    wait_state(&api, &task_id, "Running");
    wait_until("agent to record its pid", || pid_file.exists());
    let pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    wait_until("cancellation owner to register", || {
        api.dispatch(
            "tasks.cancel",
            json!({"task_id": task_id, "idempotency_key": "cancel-key"}),
        )
        .is_ok()
    });
    wait_state(&api, &task_id, "Cancelled");
    wait_until("agent process to exit", || {
        !orchestrator_runtime::is_process_running(pid)
    });
    api.shutdown();
}

/// A task whose candidate must pass `commands` before it succeeds.
fn checked_contract(fixture: &Fixture, id: &str, commands: Vec<Vec<String>>) -> TaskContract {
    TaskContract {
        verification: VerificationPolicy::Commands { commands },
        ..queued_contract(fixture, id)
    }
}

/// The argument vector of a check that runs `script` with `sh -c`.
fn sh_check(script: &str) -> Vec<String> {
    vec!["/bin/sh".into(), "-c".into(), script.into()]
}

/// Creates `contract` with the standard assignment its fixture repository's HEAD gives it.
fn create_task(store: &SqliteStore, fixture: &Fixture, contract: &TaskContract) {
    store
        .create(contract, &fixture.assignment(contract))
        .unwrap();
}

/// Stores `contract` and admits it, as the API does, so the executor picks it up.
fn admit(store: &SqliteStore, fixture: &Fixture, contract: &TaskContract) {
    create_task(store, fixture, contract);
    store.transition(&contract.id, TaskEvent::Admit).unwrap();
}

#[test]
fn candidate_that_passes_its_checks_succeeds_with_a_passed_run() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let contract = checked_contract(
        &fixture,
        "checked-pass",
        vec![sh_check("test -f agent-output.txt")],
    );
    admit(&store, &fixture, &contract);
    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &succeeding_agent(&fixture)),
    )
    .unwrap();

    wait_until("checked task to succeed", || {
        store.get("checked-pass").unwrap().state == TaskState::Succeeded
    });
    let task = store.get("checked-pass").unwrap();
    assert_eq!(task.attempts[0].state, AttemptState::Succeeded);
    let runs = store.verification_runs_for_task("checked-pass").unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].status, "passed");
    executor.shutdown();
}

#[test]
fn candidate_that_fails_its_checks_is_verification_failed_with_the_reason() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let contract = checked_contract(&fixture, "checked-fail", vec![sh_check("exit 3")]);
    admit(&store, &fixture, &contract);
    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &succeeding_agent(&fixture)),
    )
    .unwrap();

    wait_until("checked task to fail verification", || {
        store.get("checked-fail").unwrap().state == TaskState::VerificationFailed
    });
    let task = store.get("checked-fail").unwrap();
    assert_eq!(task.attempts[0].state, AttemptState::Failed);
    let reason = task.attempts[0].failure_reason.as_deref().unwrap();
    assert!(!reason.is_empty());
    let runs = store.verification_runs_for_task("checked-fail").unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].status, "failed");
    executor.shutdown();
}

#[test]
fn cancelling_a_slow_verification_kills_its_check_and_cancels_the_task() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let pid_file = fixture.marker("check.pid");
    let slow = sh_check(&format!(
        "echo $$ > '{}'; exec sleep 60",
        pid_file.display()
    ));
    admit(
        &store,
        &fixture,
        &checked_contract(&fixture, "checked-cancel", vec![slow]),
    );
    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &succeeding_agent(&fixture)),
    )
    .unwrap();

    wait_until("check to record its pid", || {
        fs::read_to_string(&pid_file).is_ok_and(|text| text.trim().parse::<u32>().is_ok())
    });
    let pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    store.cancel_verifying_task("checked-cancel").unwrap();
    executor.cancel_verification("checked-cancel");

    wait_until("check process to exit", || {
        !orchestrator_runtime::is_process_running(pid)
    });
    assert_eq!(
        store.get("checked-cancel").unwrap().state,
        TaskState::Cancelled
    );
    executor.shutdown();
}

#[test]
fn restart_resumes_a_candidate_left_verifying_and_settles_it() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    // A stopped daemon finished the agent: the session exited and the candidate
    // was recorded, but verification never ran.
    seed_interrupted_run(&store, &fixture, "resumed", None);
    store
        .update_session_state("resumed", "resumed-session-1", SessionState::Exited)
        .unwrap();
    store
        .update_attempt_state("resumed", "resumed-attempt-1", AttemptState::CandidateReady)
        .unwrap();
    store
        .transition("resumed", TaskEvent::CandidateReady)
        .unwrap();
    assert_eq!(store.get("resumed").unwrap().state, TaskState::Verifying);

    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &succeeding_agent(&fixture)),
    )
    .unwrap();

    wait_until("resumed candidate to succeed", || {
        store.get("resumed").unwrap().state == TaskState::Succeeded
    });
    assert_eq!(
        store.get("resumed").unwrap().attempts[0].state,
        AttemptState::Succeeded
    );
    executor.shutdown();
}

fn message_line(text: &str) -> String {
    format!(
        "printf '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"i\",\"type\":\"agent_message\",\"text\":\"{text}\\\\n\"}}}}\\n'\n"
    )
}

fn output_tail(api: &DaemonApi, task_id: &str, extra: Value) -> Result<Value, RpcError> {
    let mut params = json!({"task_id": task_id, "session_id": format!("{task_id}-session-1")});
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    api.dispatch("sessions.output_tail", params)
}

fn tail_texts(tail: &Value) -> Vec<String> {
    tail["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["text"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn output_tail_is_read_only_and_leaves_a_running_agent_and_its_exit_untouched() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let agent = fixture.script(
        "chatty-agent",
        &format!(
            "{THREAD_STARTED}{}while [ ! -f '{}' ]; do sleep 0.05; done\n{}echo produced > agent-output.txt\n{TURN_COMPLETED}",
            message_line("before"),
            release.display(),
            message_line("after"),
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "tail-1", 0);
    wait_state(&api, &task_id, "Running");
    wait_until("the first output line", || {
        output_tail(&api, &task_id, json!({})).is_ok_and(|tail| tail_texts(&tail) == ["before"])
    });

    for _ in 0..50 {
        let tail = output_tail(&api, &task_id, json!({})).unwrap();
        assert_eq!(tail["available"], true);
        assert_eq!(tail["ended"], false);
        assert_eq!(tail["lines"][0]["stream"], "stdout");
        assert_eq!(tail["lines"][0]["sequence"], 1);
        assert_eq!(tail["lines"][0]["line_truncated"], false);
        assert_eq!(tail["truncated_lines"], false);
    }
    assert_eq!(task(&api, &task_id)["sessions"][0]["state"], "Running");

    fs::write(&release, "").unwrap();
    let done = wait_state(&api, &task_id, "Succeeded");
    assert_eq!(done["attempts"][0]["state"], "Succeeded");
    assert_eq!(done["sessions"][0]["state"], "Exited");

    let tail = output_tail(&api, &task_id, json!({})).unwrap();
    assert_eq!(tail_texts(&tail), ["before", "after"]);
    assert_eq!(tail["ended"], true);
    assert_eq!(tail["last_sequence"], 2);
    let newer = output_tail(&api, &task_id, json!({"after_sequence": 1})).unwrap();
    assert_eq!(tail_texts(&newer), ["after"]);
    assert_eq!(newer["truncated_lines"], false);
    api.shutdown();
}

#[test]
fn output_tail_flood_stays_within_the_ring_and_line_caps_and_the_run_still_succeeds() {
    use crate::executor::output_ring::{MAX_LINE_BYTES, MAX_TAIL_LINES, RING_LINES};
    let fixture = Fixture::new();
    let agent = fixture.script(
        "flood-agent",
        &format!(
            "{THREAD_STARTED}pad=$(head -c {} /dev/zero | tr '\\0' x)\ni=0\nwhile [ $i -lt {} ]; do\nprintf '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"i\",\"type\":\"agent_message\",\"text\":\"%s %s\\\\n\"}}}}\\n' $i \"$pad\"\ni=$((i+1))\ndone\necho produced > agent-output.txt\n{TURN_COMPLETED}",
            MAX_LINE_BYTES * 2,
            RING_LINES * 3,
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "flood-1", 0);
    let done = wait_state(&api, &task_id, "Succeeded");
    assert_eq!(done["attempts"][0]["state"], "Succeeded");

    let tail = output_tail(&api, &task_id, json!({"limit": 100_000})).unwrap();
    assert_eq!(tail["limit"], MAX_TAIL_LINES);
    let lines = tail["lines"].as_array().unwrap();
    assert_eq!(lines.len(), MAX_TAIL_LINES);
    assert_eq!(tail["truncated_lines"], true);
    assert_eq!(tail["last_sequence"], RING_LINES * 3);
    for line in lines {
        assert!(line["text"].as_str().unwrap().len() <= MAX_LINE_BYTES);
        assert_eq!(line["line_truncated"], true);
    }
    // Everything older than the ring is gone; the ring holds RING_LINES.
    let oldest = output_tail(&api, &task_id, json!({"after_sequence": 0, "limit": 100})).unwrap();
    assert!(oldest["lines"][0]["sequence"].as_u64().unwrap() > (RING_LINES * 2) as u64);
    api.shutdown();
}

#[test]
fn output_tail_defaults_clamps_and_rejects_bad_input_and_unknown_sessions() {
    use crate::executor::output_ring::{DEFAULT_TAIL_LINES, MAX_TAIL_LINES};
    let fixture = Fixture::new();
    let body: String = (0..150)
        .map(|number| message_line(&format!("row {number}")))
        .collect();
    let agent = fixture.script(
        "rows-agent",
        &format!("{THREAD_STARTED}{body}echo produced > agent-output.txt\n{TURN_COMPLETED}"),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "rows-1", 0);
    wait_state(&api, &task_id, "Succeeded");

    let default = output_tail(&api, &task_id, json!({})).unwrap();
    assert_eq!(default["limit"], DEFAULT_TAIL_LINES);
    let rows = tail_texts(&default);
    assert_eq!(rows.len(), DEFAULT_TAIL_LINES);
    assert_eq!(rows.last().unwrap(), "row 149");
    assert_eq!(default["truncated_lines"], true);

    let clamped = output_tail(&api, &task_id, json!({"limit": 101})).unwrap();
    assert_eq!(clamped["limit"], MAX_TAIL_LINES);
    assert_eq!(tail_texts(&clamped).len(), MAX_TAIL_LINES);
    let exact = output_tail(&api, &task_id, json!({"limit": 100})).unwrap();
    assert_eq!(tail_texts(&exact).len(), 100);
    let three = output_tail(&api, &task_id, json!({"limit": 3})).unwrap();
    assert_eq!(tail_texts(&three), ["row 147", "row 148", "row 149"]);

    for bad in [
        json!({"limit": 0}),
        json!({"limit": -5}),
        json!({"limit": "ten"}),
        json!({"after_sequence": -1}),
        json!({"extra": true}),
    ] {
        assert_eq!(
            output_tail(&api, &task_id, bad.clone()),
            Err(RpcError::InvalidParams),
            "{bad}"
        );
    }
    assert_eq!(
        api.dispatch(
            "sessions.output_tail",
            json!({"task_id": task_id, "session_id": "no-such-session"})
        ),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        api.dispatch(
            "sessions.output_tail",
            json!({"task_id": "no-such-task", "session_id": "s"})
        ),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        api.dispatch("sessions.output_tail", Value::Null),
        Err(RpcError::InvalidParams)
    );
    api.shutdown();
}

#[test]
fn output_tail_of_a_session_the_daemon_has_no_output_for_is_empty_and_flagged() {
    let fixture = Fixture::new();
    let agent = succeeding_agent(&fixture);
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "restart-1", 0);
    wait_state(&api, &task_id, "Succeeded");
    api.shutdown();

    // A new daemon over the same data has the session on record but no ring.
    let restarted = fixture.api(&fixture.script("idle-agent", "exit 0\n"));
    let tail = output_tail(&restarted, &task_id, json!({})).unwrap();
    assert_eq!(tail["available"], false);
    assert_eq!(tail["ended"], true);
    assert_eq!(tail["lines"], json!([]));
    assert_eq!(tail["last_sequence"], 0);
    restarted.shutdown();
}

/// Pi has no task mapping at any level, so a task without a level (Auto) is refused at submit.
/// These tests check the launch of a Pi task, so they name Restricted, which skips the mapping.
fn submit_pi_restricted(fixture: &Fixture, api: &DaemonApi, key: &str) -> String {
    let mut contract = launch_contract(fixture, "pi");
    contract["permission"] = json!("restricted");
    let task = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": key, "contract": contract}),
        )
        .unwrap();
    task["contract"]["id"].as_str().unwrap().to_owned()
}

#[test]
fn output_tail_returns_redacted_lines_for_both_streams() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    // Built at runtime so no token-shaped literal sits in the source.
    let token = format!("ghp_{}", "a".repeat(36));
    let agent = fixture.script(
        "leaky-agent",
        &format!(
            "{THREAD_STARTED}{}printf 'GITHUB_TOKEN={token}\\n' >&2\nwhile [ ! -f '{}' ]; do sleep 0.05; done\necho produced > agent-output.txt\n{TURN_COMPLETED}",
            message_line(&format!("Authorization: Bearer {}", "b".repeat(24))),
            release.display(),
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "redacted-1", 0);
    wait_state(&api, &task_id, "Running");
    let text_on = |tail: &Value, stream: &str| {
        tail["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|line| line["stream"] == stream)
            .map(|line| line["text"].as_str().unwrap().to_owned())
    };
    wait_until("a line on each stream", || {
        output_tail(&api, &task_id, json!({})).is_ok_and(|tail| {
            text_on(&tail, "stdout").is_some() && text_on(&tail, "stderr").is_some()
        })
    });

    let tail = output_tail(&api, &task_id, json!({})).unwrap();
    assert_eq!(
        text_on(&tail, "stdout").as_deref(),
        Some("Authorization: Bearer [REDACTED]")
    );
    assert_eq!(
        text_on(&tail, "stderr").as_deref(),
        Some("GITHUB_TOKEN=[REDACTED]")
    );
    assert!(!tail.to_string().contains(&token));
    fs::write(&release, "").unwrap();
    wait_state(&api, &task_id, "Succeeded");
    api.shutdown();
}

#[test]
fn unlaunchable_task_fails_with_a_recorded_attempt_instead_of_hanging() {
    let fixture = Fixture::new();
    let api = fixture.api(&succeeding_agent(&fixture));
    let unlaunchable = submit_pi_restricted(&fixture, &api, "pi-1");
    let failed = wait_state(&api, &unlaunchable, "Failed");
    assert_eq!(failed["attempts"][0]["state"], "Failed");
    api.shutdown();
}

#[test]
fn an_agent_without_a_launcher_is_accepted_at_submit_when_its_cli_is_absent() {
    let fixture = Fixture::new();
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        config.pi_program = Some(fixture.root.path().join("no-such-pi"));
    });
    // Pi has no daemon launcher, so the submit-time check has no CLI to read or probe.
    // The dispatch unwraps, so a returned id is the acceptance.
    submit_pi_restricted(&fixture, &api, "no-launcher");
    api.shutdown();
}

#[test]
fn extended_codex_is_invalid_params_even_when_its_cli_cannot_be_probed() {
    let fixture = Fixture::new();
    // A Codex CLI whose help cannot be read, so a probe of it is unconfirmed.
    let silent = fixture.script(
        "silent-codex",
        "if [ \"$1\" = '--help' ]; then exit 1; fi\nexit 1\n",
    );
    let api = fixture.api(&silent);
    let mut contract = launch_contract(&fixture, "codex");
    contract["permission"] = json!("extended");
    // Codex builds no argv for Extended, so the submit-time CLI check is skipped and the level
    // is refused as invalid, not as a CLI conflict.
    let refused = api.dispatch(
        "tasks.submit",
        json!({"idempotency_key": "extended-silent", "contract": contract}),
    );
    assert!(matches!(refused, Err(RpcError::InvalidParamsDetail(_))));
    api.shutdown();
}

#[test]
fn agents_capabilities_reports_installed_state_without_paths() {
    let fixture = Fixture::new();
    let api = fixture.api(&succeeding_agent(&fixture));
    let report = api.dispatch("agents.capabilities", Value::Null).unwrap();
    let report = report.as_array().unwrap();
    let find = |name: &str| report.iter().find(|entry| entry["agent"] == name).unwrap();
    let codex = find("codex");
    assert_eq!(codex["installed"], true);
    assert_eq!(codex["launchable"], true);
    assert_eq!(codex["capabilities"]["streaming"], true);
    assert_eq!(codex["capabilities"]["cancellation"], true);
    assert_eq!(codex["capabilities"]["interactive_input"], false);
    assert!(report.iter().all(|entry| entry["agent"] != "pi"));
    let text = serde_json::to_string(report).unwrap();
    assert!(
        !text.contains(&fixture.root.path().display().to_string()),
        "capabilities must not expose local paths: {text}"
    );
    assert_eq!(
        api.dispatch("agents.capabilities", json!({"x": 1})),
        Err(RpcError::InvalidParams)
    );
    api.shutdown();

    let absent = fixture.api_with(&fixture.marker("no-such-codex"), |_| {});
    let report = absent.dispatch("agents.capabilities", Value::Null).unwrap();
    let codex = report
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == "codex")
        .unwrap();
    assert_eq!(codex["installed"], false);
    assert_eq!(codex["capabilities"], Value::Null);
    absent.shutdown();
}

fn queued_contract(fixture: &Fixture, id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: fixture.project_id(),
        parent_id: None,
        objective: format!("objective of {id}"),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    }
}

/// A fake CLI that records its argv, one argument per line, to `record`, then
/// finishes as a successful run would. It answers `--version` as Copilot does.
/// The record is written under a temporary name and renamed, so a reader that
/// sees the file sees all of it.
fn recording_agent(fixture: &Fixture, record: &Path) -> PathBuf {
    fixture.script(
        "recording-agent",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo 'GitHub Copilot CLI 1.0.109'; exit 0; fi\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\" | sed -n 1p; done > '{0}.tmp' && mv '{0}.tmp' '{0}'\n\
             {THREAD_STARTED}{TURN_COMPLETED}",
            record.display()
        ),
    )
}

/// A launched agent gets the brief, and the recorder keeps the first line of each argument.
const BRIEF_FIRST_LINE: &str = "# MCAO worker brief";

fn strs(argv: &[String]) -> Vec<&str> {
    argv.iter().map(String::as_str).collect()
}

/// The argv a task run at `permission` launched with, without the slot's git grants: each
/// level's expected flags are pinned without them, and `task_launches_grant_the_slot_git_dirs`
/// checks the grants on their own.
fn launched_argv(
    agent: &str,
    permission: Option<&str>,
    adjust: impl FnOnce(&mut ExecutorConfig),
) -> Vec<String> {
    without_git_grants(launched_argv_with_grants(agent, permission, adjust))
}

/// Whether a path is inside a repository's Git directory. The test repository is a normal
/// repository, so its slot grants all sit under `.git/`.
fn is_git_dir(path: &str) -> bool {
    path.contains("/.git/")
}

/// The slot's git directories a launch grants: the `--add-dir` values inside `.git/`.
fn slot_git_grants(argv: &[String]) -> Vec<&str> {
    argv.windows(2)
        .filter(|pair| pair[0] == "--add-dir" && is_git_dir(&pair[1]))
        .map(|pair| pair[1].as_str())
        .collect()
}

/// `argv` with each git grant removed: its `--add-dir` pair, and Copilot's write rule for it.
fn without_git_grants(argv: Vec<String>) -> Vec<String> {
    let mut kept = Vec::with_capacity(argv.len());
    let mut rest = argv.into_iter().peekable();
    while let Some(arg) = rest.next() {
        let grant = rest.peek().is_some_and(|value| {
            is_git_dir(value)
                && (arg == "--add-dir" || (arg == "--allow-tool" && value.starts_with("write(")))
        });
        if grant {
            rest.next();
        } else {
            kept.push(arg);
        }
    }
    kept
}

/// Submits one task for `agent` at `permission` (`None` leaves the field out)
/// and returns the argv the run launched with, its git grants included. The Copilot usage file
/// and worktree differ per run, so they are replaced by fixed names here.
fn launched_argv_with_grants(
    agent: &str,
    permission: Option<&str>,
    adjust: impl FnOnce(&mut ExecutorConfig),
) -> Vec<String> {
    let fixture = Fixture::new();
    let record = fixture.marker("argv");
    let program = recording_agent(&fixture, &record);
    let api = fixture.api_with(&program, |config| {
        config.claude_program = Some(program.clone());
        config.copilot_program = Some(program.clone());
        adjust(config);
    });
    let mut contract = launch_contract(&fixture, agent);
    if let Some(level) = permission {
        contract["permission"] = json!(level);
        // Preflight refuses an Implement task that has no shell at its level (Restricted, and
        // Extended for Claude and Copilot), so those launches are an Investigate task.
        if matches!(level, "restricted" | "extended") {
            contract["kind"] = json!("Investigate");
        }
    }
    api.dispatch(
        "tasks.submit",
        json!({"idempotency_key": "launch", "contract": contract}),
    )
    .unwrap();
    wait_until("the agent to record its argv", || record.exists());
    let mut argv: Vec<String> = fs::read_to_string(&record)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    api.shutdown();
    if let Some(i) = argv.iter().position(|arg| arg == "--usage-output-file") {
        argv[i + 1] = "<usage>".to_owned();
    }
    if let Some(i) = argv.iter().position(|arg| arg == "-C") {
        let worktree = argv[i + 1].clone();
        argv = argv
            .into_iter()
            .map(|arg| arg.replace(&worktree, "<worktree>"))
            .collect();
    }
    // The status directory and the new session id differ per run. Copilot passes `--add-dir
    // <status>/plugin` before `--add-dir <status>`, so strip a trailing `plugin` component.
    if let Some(i) = argv.iter().position(|arg| arg == "--add-dir") {
        let raw = Path::new(&argv[i + 1]);
        let status = if raw.file_name().is_some_and(|name| name == "plugin") {
            raw.parent().unwrap_or(raw).to_string_lossy().into_owned()
        } else {
            argv[i + 1].clone()
        };
        assert!(status.contains("task-status"), "{status}");
        argv = argv
            .into_iter()
            .map(|arg| arg.replace(&status, "<status>"))
            .collect();
    }
    if let Some(i) = argv.iter().position(|arg| arg == "--session-id") {
        argv[i + 1] = "<session>".to_owned();
    }
    for arg in &mut argv {
        if arg.starts_with("--session-id=") {
            *arg = "--session-id=<session>".to_owned();
        }
    }
    argv
}

/// What a Claude task run adds after its level's flags: the status directory and the session it
/// starts (DPES-1108 phase 4).
const CLAUDE_CHANNEL: [&str; 4] = ["--add-dir", "<status>", "--session-id", "<session>"];
/// The same for Copilot below Full, where a write rule must cover the status directory.
const COPILOT_CHANNEL: [&str; 5] = [
    "--add-dir",
    "<status>",
    "--allow-tool",
    "write(<status>/**)",
    "--session-id=<session>",
];
/// At Full, `--allow-all` already covers the status directory.
const COPILOT_FULL_CHANNEL: [&str; 3] = ["--add-dir", "<status>", "--session-id=<session>"];

/// Values after each `--add-dir`, in order.
fn add_dirs(args: &[String]) -> Vec<String> {
    args.windows(2)
        .filter(|pair| pair[0] == "--add-dir")
        .map(|pair| pair[1].clone())
        .collect()
}

/// The write rules Copilot receives for the status and git directories, in order. The worktree's
/// own rule is left out: every Auto and Restricted vector carries it.
fn copilot_write_rules(args: &[String]) -> Vec<String> {
    args.windows(2)
        .filter(|pair| {
            pair[0] == "--allow-tool"
                && pair[1].starts_with("write(")
                && !pair[1].contains("<task-worktree>")
        })
        .map(|pair| pair[1].clone())
        .collect()
}

/// The directories a task channel grants on launch and resume: the status directory, then a
/// slot's gitdir, `objects` and branch refs. The common `config`, `hooks` and `info` are never
/// among them.
#[test]
fn task_channel_grants_the_status_and_git_dirs_on_launch_and_resume() {
    let fixture = Fixture::new();
    let config = fixture.config(&fixture.data(), Path::new("/unused/agent"));
    let status = PathBuf::from("/data/task-status/task-1/1");
    let git = [
        "/repo/.git/worktrees/slot-1",
        "/repo/.git/objects",
        "/repo/.git/refs/heads",
        "/repo/.git/logs/refs/heads",
    ]
    .map(PathBuf::from);
    let granted: Vec<String> = std::iter::once(&status)
        .chain(git.iter())
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect();
    let argv = |agent: &str, permission, session| {
        let channel = RunChannel {
            status_dir: Some(status.as_path()),
            session: Some(session),
            in_place: false,
            git_dirs: &git,
        };
        agent_command(
            &config,
            agent,
            "do it",
            None,
            permission,
            None,
            channel,
            &CliGuardProjection::default(),
            task_session::TaskFlags::default(),
            &[],
        )
        .map(|(_, args)| args)
    };
    let new = TaskSession::New("u-1");
    let resume = TaskSession::Resume("u-1");

    // Launch: every agent grants exactly the status directory and the git directories.
    for agent in ["codex", "claude-code", COPILOT_AGENT] {
        let args = argv(agent, PermissionLevel::Auto, new).unwrap();
        assert_eq!(add_dirs(&args), granted, "{agent}");
    }
    let copilot = argv(COPILOT_AGENT, PermissionLevel::Auto, new).unwrap();
    let rules: Vec<String> = granted
        .iter()
        .map(|dir| format!("write({dir}/**)"))
        .collect();
    assert_eq!(copilot_write_rules(&copilot), rules);
    let full = argv(COPILOT_AGENT, PermissionLevel::Full, new).unwrap();
    assert!(
        copilot_write_rules(&full).is_empty(),
        "Full has no write rules"
    );
    assert_eq!(add_dirs(&full), granted);

    // Resume: Codex repeats the grants as writable roots at every supported level.
    let roots = format!(
        "sandbox_workspace_write.writable_roots=[{}]",
        granted
            .iter()
            .map(|dir| format!("\"{dir}\""))
            .collect::<Vec<_>>()
            .join(",")
    );
    for level in [
        PermissionLevel::Restricted,
        PermissionLevel::Auto,
        PermissionLevel::Full,
    ] {
        let args = argv("codex", level, resume).unwrap();
        assert!(args.contains(&roots), "{level:?}");
    }
    assert!(argv("codex", PermissionLevel::Extended, resume).is_none());

    // Resume for Claude and Copilot repeats the same grants with the session flag, and keeps
    // the level's tools.
    let claude = argv("claude-code", PermissionLevel::Auto, resume).unwrap();
    assert_eq!(add_dirs(&claude), granted);
    assert!(claude.windows(2).any(|pair| pair == ["--resume", "u-1"]));
    assert!(claude.contains(&"--disallowedTools".to_owned()));
    let copilot = argv(COPILOT_AGENT, PermissionLevel::Auto, resume).unwrap();
    assert_eq!(copilot_write_rules(&copilot), rules);
    assert!(copilot.contains(&"--resume=u-1".to_owned()));
}

/// The git guard reaches a task below Full only. Full is unrestricted, and chat's launch sets
/// `git_guard: orchestrator_runtime::GitGuard::None` where it builds its request.
#[test]
fn the_git_guard_is_for_tasks_below_full_only() {
    let job = |permission| Job {
        images: Arc::from(Vec::new()),
        task_id: "t".into(),
        project_id: "p".into(),
        attempt_id: "a".into(),
        session_id: "s".into(),
        agent: "claude-code".into(),
        objective: "o".into(),
        model_selection: None,
        permission,
        worktree: PathBuf::from("."),
        in_place: false,
        owns_pull_request: false,
        base_commit: String::new(),
        slot: None,
        status_dir: PathBuf::new(),
        session: JobSession::New(String::new()),
        babysit: None,
        continued: Continued::default(),
        diag: orchestrator_diagnostics::Diagnostics::memory(),
        output: Default::default(),
    };
    for permission in [
        PermissionLevel::Restricted,
        PermissionLevel::Extended,
        PermissionLevel::Auto,
    ] {
        assert_eq!(
            job(permission).git_guard(),
            orchestrator_git::GitGuard::Local,
            "{permission:?}"
        );
    }
    assert_eq!(
        job(PermissionLevel::Full).git_guard(),
        orchestrator_git::GitGuard::None
    );
}

/// An owner lifts the `gh` denial without adding a blanket `gh` allow grant, while keeping every
/// other guarded CLI denied.
#[test]
fn an_owner_is_allowed_gh_and_keeps_the_other_guarded_clis_denied() {
    let guard = CliGuardProjection {
        denied_clis: vec!["gh".to_owned(), "kubectl".to_owned()],
        allowed_clis: Vec::new(),
    };
    let owned = allow_gh_to_owner(guard);
    assert_eq!(owned.denied_clis, ["kubectl"]);
    assert!(owned.allowed_clis.is_empty());
}

/// An explicit user grant that already allows `gh` is preserved for an owner.
#[test]
fn an_owner_granted_gh_lists_it_once() {
    let guard = CliGuardProjection {
        denied_clis: Vec::new(),
        allowed_clis: vec!["gh".to_owned()],
    };
    assert_eq!(allow_gh_to_owner(guard).allowed_clis, ["gh"]);
}

/// An owner of its pull request pushes through `gh`, at Auto and at Full alike.
#[test]
fn an_owner_of_its_pull_request_gets_the_push_guard_at_every_level_it_runs() {
    let owner = |permission| Job {
        images: Arc::from(Vec::new()),
        task_id: "t".into(),
        project_id: "p".into(),
        attempt_id: "a".into(),
        session_id: "s".into(),
        agent: "claude-code".into(),
        objective: "o".into(),
        model_selection: None,
        permission,
        worktree: PathBuf::from("."),
        in_place: false,
        owns_pull_request: true,
        base_commit: String::new(),
        slot: None,
        status_dir: PathBuf::new(),
        session: JobSession::New(String::new()),
        babysit: None,
        continued: Continued::default(),
        diag: orchestrator_diagnostics::Diagnostics::memory(),
        output: Default::default(),
    };
    for permission in [PermissionLevel::Auto, PermissionLevel::Full] {
        assert_eq!(
            owner(permission).git_guard(),
            orchestrator_git::GitGuard::Push,
            "{permission:?}"
        );
        assert!(owner(permission).task_flags().owns_pull_request);
    }
}

/// A launched task grants its slot's four git directories at every level, and never the shared
/// config, hooks or info. The per-level tests pin everything else without them.
#[test]
fn task_launches_grant_the_slot_git_dirs_and_nothing_more() {
    for agent in ["codex", "claude-code", COPILOT_AGENT] {
        for permission in ["restricted", "auto", "full"] {
            let argv = launched_argv_with_grants(agent, Some(permission), |_| {});
            let grants = slot_git_grants(&argv);
            let label = format!("{agent} at {permission}: {argv:?}");
            assert_eq!(grants.len(), 4, "{label}");
            assert!(grants[0].contains("/.git/worktrees/"), "{label}");
            assert!(grants[1].ends_with("/.git/objects"), "{label}");
            assert!(grants[2].contains("/.git/refs/heads"), "{label}");
            assert!(grants[3].contains("/.git/logs/refs/heads"), "{label}");
        }
    }
}

fn launch_contract(fixture: &Fixture, agent: &str) -> Value {
    json!({
        "execution_target": "local",
        "project_id": fixture.project_id(),
        "parent_id": null,
        "objective": "objective of launch",
        "kind": "Implement",
        "agent": agent,
        "dependencies": [],
        "verification": "None",
        "delivery": "ReportOnly",
        "autonomy": "WorkspaceWrites",
        "max_retries": 0,
        "max_repairs": 0,
        "profile": "standard"
    })
}

/// A recorder that keeps each argument whole. `recording_agent` keeps only each argument's first
/// line, which would drop the brief's sections.
fn recording_brief_agent(fixture: &Fixture, record: &Path) -> PathBuf {
    fixture.script(
        "recording-brief-agent",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo 'GitHub Copilot CLI 1.0.109'; exit 0; fi\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{0}.tmp' && mv '{0}.tmp' '{0}'\n\
             {THREAD_STARTED}{TURN_COMPLETED}",
            record.display()
        ),
    )
}

/// Submits one Implement task at `profile`, waits for its agent to launch, and returns the
/// fixture its store lives in, the task id, and the full argv the agent launched with.
fn launch_at_profile(profile: &str) -> (Fixture, String, String) {
    let fixture = Fixture::new();
    let record = fixture.marker("argv");
    let api = fixture.api_with(&recording_brief_agent(&fixture, &record), |_| {});
    let mut contract = launch_contract(&fixture, "codex");
    contract["profile"] = json!(profile);
    let task = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "launch", "contract": contract}),
        )
        .unwrap();
    wait_until("the agent to record its argv", || record.exists());
    api.shutdown();
    let task_id = task["contract"]["id"].as_str().unwrap().to_owned();
    (fixture, task_id, fs::read_to_string(&record).unwrap())
}

#[test]
fn profile_brief_docs_only_is_lightweight_and_recorded() {
    let (fixture, task_id, argv) = launch_at_profile("docs-only");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        store
            .attempt_worker_template(&task_id, &attempt.id)
            .unwrap()
            .as_deref(),
        Some("lightweight")
    );
    assert!(argv.contains(BRIEF_FIRST_LINE), "{argv}");
    assert!(argv.contains("## Approach"), "{argv}");
}

#[test]
fn profile_brief_standard_is_full_and_recorded() {
    let (fixture, task_id, argv) = launch_at_profile("standard");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        store
            .attempt_worker_template(&task_id, &attempt.id)
            .unwrap()
            .as_deref(),
        Some("full")
    );
    assert!(argv.contains(BRIEF_FIRST_LINE), "{argv}");
    assert!(!argv.contains("## Approach"), "{argv}");
}

#[test]
fn a_copilot_launch_checks_its_selection_against_a_fresh_sign_in_before_the_cli_starts() {
    let fixture = Fixture::new();
    let launched = fixture.marker("launched");
    let copilot = fixture.script(
        "fake-copilot",
        &format!(
            r#"if [ "$1" = "--version" ]; then printf '%s\n' 'GitHub Copilot CLI 1.0.114.'; exit 0; fi
if [ "$1" != "--acp" ]; then printf launched > '{launched}'; exit 0; fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    *'"session/new"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"s1","models":{{"availableModels":[{{"modelId":"gpt-a","name":"GPT A"}}]}}}}}}\n' "$id" ;;
    *'"session/set_config_option"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"configOptions":[]}}}}\n' "$id" ;;
    *'"session/close"'*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"; exit 0 ;;
  esac
done"#,
            launched = launched.display(),
        ),
    );
    let codex = fixture.script("fake-codex", "exit 1");
    let sign_in =
        std::sync::Arc::new(orchestrator_agents::copilot_sign_in::CopilotSignIn::default());
    let mut diagnostics = None;
    let api = fixture.api_with(&codex, |config| {
        config.copilot_program = Some(copilot.clone());
        config.copilot_sign_in = sign_in.clone();
        diagnostics = Some(config.diagnostics.clone());
    });
    let mut warmed = Value::Null;
    wait_until("the copilot catalog to be read", || {
        warmed = api.dispatch("agents.catalog", json!({})).unwrap();
        copilot_models_state(&warmed) == "available"
    });

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    sign_in.start(true, move || {
        orchestrator_agents::copilot_sign_in::classify_failure("Please run copilot login", now_ms)
    });
    wait_until("the copilot sign-in check to settle", || {
        sign_in.snapshot().state == orchestrator_agents::SignInState::NotSignedIn
    });

    let task_id = fixture.submit_copilot_with_model(&api, "copilot-signed-out", "gpt-a");
    wait_state(&api, &task_id, "Failed");
    let diag = diagnostics.unwrap();
    wait_until("the launch failure to be logged", || {
        diag.lines()
            .iter()
            .any(|line| line.contains("\"event\":\"agent_launch_failed\""))
    });
    api.shutdown();
    assert!(
        !launched.exists(),
        "the CLI must not start for a refused selection"
    );
    let lines = diag.lines().join("\n");
    assert!(lines.contains("model selection refused"), "{lines}");
}

fn copilot_models_state(catalogs: &Value) -> &str {
    catalogs
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == "github-copilot")
        .unwrap()["models"]["state"]
        .as_str()
        .unwrap()
}

/// The head every Claude task vector shares, up to its tool flags.
const CLAUDE_TASK_HEAD: [&str; 13] = [
    "-p",
    BRIEF_FIRST_LINE,
    "--verbose",
    "--output-format",
    "stream-json",
    "--include-partial-messages",
    "--permission-mode",
    "dontAsk",
    "--permission-prompts",
    "none",
    "--restricted",
    "--strict-mcp-config",
    "--tools",
];

#[test]
fn codex_task_argv_per_level_is_exact() {
    let objective = BRIEF_FIRST_LINE;
    let argv = |permission| launched_argv("codex", permission, |_| {});
    // The fixture workflow agent is sent as developer instructions before the objective.
    // The status directory goes after the level's flags (DPES-1108 phase 4).
    let restricted = vec![
        "exec",
        "--json",
        "--sandbox",
        "workspace-write",
        "--ignore-user-config",
        "-c",
        FIXTURE_CODEX_INSTRUCTIONS,
        "-c",
        "show_raw_agent_reasoning=true",
        "-c",
        "model_reasoning_summary=\"detailed\"",
        "--add-dir",
        "<status>",
        "--",
        objective,
    ];
    // A task with no level runs at Auto, so it launches the Auto vector below.
    assert_eq!(strs(&argv(None)), strs(&argv(Some("auto"))));
    assert_eq!(strs(&argv(Some("restricted"))), restricted);
    assert_eq!(
        strs(&argv(Some("auto"))),
        [
            "exec",
            "--json",
            "--approve-for-me",
            "--ignore-user-config",
            "-c",
            "sandbox_workspace_write.network_access=true",
            "-c",
            FIXTURE_CODEX_INSTRUCTIONS,
            "-c",
            "show_raw_agent_reasoning=true",
            "-c",
            "model_reasoning_summary=\"detailed\"",
            "--add-dir",
            "<status>",
            "--",
            objective,
        ]
    );
    assert_eq!(
        strs(&argv(Some("full"))),
        [
            "exec",
            "--json",
            "-c",
            FIXTURE_CODEX_INSTRUCTIONS,
            "-c",
            "show_raw_agent_reasoning=true",
            "-c",
            "model_reasoning_summary=\"detailed\"",
            "--add-dir",
            "<status>",
            "--",
            objective,
        ]
    );
}

#[test]
fn extended_and_unknown_levels_are_refused_at_submit_and_create_nothing() {
    let fixture = Fixture::new();
    let mut diagnostics = None;
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        diagnostics = Some(config.diagnostics.clone());
    });
    for level in ["extended", "sandboxed"] {
        let mut contract = launch_contract(&fixture, "codex");
        contract["permission"] = json!(level);
        let refused = api.dispatch(
            "tasks.submit",
            json!({"idempotency_key": level, "contract": contract}),
        );
        assert!(
            matches!(
                refused,
                Err(RpcError::InvalidParams | RpcError::InvalidParamsDetail(_))
            ),
            "{level}: {refused:?}"
        );
    }
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    assert!(store.list().unwrap().is_empty());
    let lines = diagnostics.unwrap().lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("permission_level_unsupported")),
        "{lines:?}"
    );
    api.shutdown();
}

#[test]
fn claude_task_argv_per_level_is_exact() {
    let claude = |permission, adjust: fn(&mut ExecutorConfig)| {
        launched_argv("claude-code", permission, adjust)
    };
    let mut restricted = CLAUDE_TASK_HEAD.to_vec();
    restricted.extend(["Read,Edit,Write", "--allowedTools", "Read,Edit,Write"]);
    // Every level ends with the fixture workflow agent's flags. Without the plugin the agent never
    // starts: `a_missing_workflow_agent_refuses_the_launch_with_a_cannot_start_reason` pins that.
    let restricted_agent = with_flags(
        with_flags(restricted.clone(), &FIXTURE_AGENT_FLAGS),
        &CLAUDE_CHANNEL,
    );
    assert_eq!(
        strs(&claude(None, |_| {})),
        strs(&claude(Some("auto"), |_| {}))
    );
    assert_eq!(strs(&claude(Some("restricted"), |_| {})), restricted_agent);

    let mut extended = CLAUDE_TASK_HEAD.to_vec();
    extended.extend([
        "Read,Edit,Write,Bash",
        "--allowedTools",
        "Read,Edit,Write",
        "Bash(git status *)",
        "Bash(git diff *)",
        "Bash(git log *)",
        "Bash(git show *)",
    ]);
    assert_eq!(
        strs(&claude(Some("extended"), |_| {})),
        with_flags(with_flags(extended, &FIXTURE_AGENT_FLAGS), &CLAUDE_CHANNEL)
    );

    let auto = [
        "-p",
        BRIEF_FIRST_LINE,
        "--verbose",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--permission-mode",
        "auto",
        "--permission-prompts",
        "none",
        "--restricted",
        "--strict-mcp-config",
        "--tools",
        "Read,Edit,Write,Bash",
        "--allowedTools",
        "Read,Edit,Write",
        "--disallowedTools",
        "Bash(git push *)",
        "Bash(git * push *)",
        "Bash(git remote *)",
        "Bash(git credential *)",
        "Bash(git config *)",
        "Bash(gh *)",
        "Bash(az *)",
        "Bash(gcloud *)",
        "Bash(aws *)",
        "Bash(kubectl *)",
        "Bash(terraform *)",
    ];
    assert_eq!(
        strs(&claude(Some("auto"), |_| {})),
        with_flags(
            with_flags(auto.to_vec(), &FIXTURE_AGENT_FLAGS),
            &CLAUDE_CHANNEL
        )
    );

    let full = [
        "-p",
        BRIEF_FIRST_LINE,
        "--verbose",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--permission-mode",
        "bypassPermissions",
        "--permission-prompts",
        "none",
        "--allow-dangerously-skip-permissions",
    ];
    assert_eq!(
        strs(&claude(Some("full"), |_| {})),
        with_flags(
            with_flags(full.to_vec(), &FIXTURE_AGENT_FLAGS),
            &CLAUDE_CHANNEL
        )
    );
}

#[test]
fn copilot_task_argv_per_level_is_exact() {
    let prompt = concat!("--prompt=", "# MCAO worker brief");
    let mut restricted = vec![
        prompt,
        "--output-format",
        "json",
        "--log-level",
        "none",
        "--no-auto-update",
        "--no-ask-user",
        "--no-custom-instructions",
        "--disable-builtin-mcps",
        "--disallow-temp-dir",
        "--usage-output-file",
        "<usage>",
        "-C",
        "<worktree>",
    ];
    restricted.extend([
        "--allow-tool",
        "read",
        "--allow-tool",
        "write(<worktree>/**)",
        "--deny-tool",
        "shell",
        "--deny-tool",
        "url",
        "--deny-tool",
        "memory",
    ]);
    let head = restricted[..restricted.len() - 10].to_vec();
    let restricted_agent = with_flags(
        with_flags(restricted.clone(), &FIXTURE_COPILOT_AGENT_FLAGS),
        &COPILOT_CHANNEL,
    );
    assert_eq!(
        strs(&launched_argv(COPILOT_AGENT, None, |_| {})),
        strs(&launched_argv(COPILOT_AGENT, Some("auto"), |_| {}))
    );
    assert_eq!(
        strs(&launched_argv(COPILOT_AGENT, Some("restricted"), |_| {})),
        restricted_agent
    );
    let mut extended = head.clone();
    extended.extend([
        "--allow-tool",
        "read",
        "--allow-tool",
        "write(<worktree>/**)",
        "--allow-tool",
        "shell(git status)",
        "--allow-tool",
        "shell(git diff)",
        "--allow-tool",
        "shell(git log)",
        "--allow-tool",
        "shell(git show)",
        "--deny-tool",
        "url",
        "--deny-tool",
        "memory",
    ]);
    assert_eq!(
        strs(&launched_argv(COPILOT_AGENT, Some("extended"), |_| {})),
        with_flags(
            with_flags(extended, &FIXTURE_COPILOT_AGENT_FLAGS),
            &COPILOT_CHANNEL
        )
    );

    let mut auto = head.clone();
    auto.push("--assisted-approval");
    auto.extend([
        "--allow-tool",
        "read",
        "--allow-tool",
        "write(<worktree>/**)",
        "--deny-tool",
        "url",
        "--deny-tool",
        "memory",
        "--deny-tool",
        "shell(git push)",
        "--deny-tool",
        "shell(gh:*)",
        "--deny-tool",
        "shell(az:*)",
        "--deny-tool",
        "shell(gcloud:*)",
        "--deny-tool",
        "shell(aws:*)",
        "--deny-tool",
        "shell(kubectl:*)",
        "--deny-tool",
        "shell(terraform:*)",
        "--deny-tool",
        "shell(git remote)",
        "--deny-tool",
        "shell(git credential)",
        "--deny-tool",
        "shell(git config)",
    ]);
    assert_eq!(
        strs(&launched_argv(COPILOT_AGENT, Some("auto"), |_| {})),
        with_flags(
            with_flags(auto, &FIXTURE_COPILOT_AGENT_FLAGS),
            &COPILOT_CHANNEL
        )
    );

    let full = [
        prompt,
        "--output-format",
        "json",
        "--log-level",
        "none",
        "--no-auto-update",
        "--no-ask-user",
        "--disable-builtin-mcps",
        "--usage-output-file",
        "<usage>",
        "-C",
        "<worktree>",
        "--allow-all",
    ];
    assert_eq!(
        strs(&launched_argv(COPILOT_AGENT, Some("full"), |_| {})),
        with_flags(
            with_flags(full.to_vec(), &FIXTURE_COPILOT_AGENT_FLAGS),
            &COPILOT_FULL_CHANNEL
        )
    );
}

/// The credit cap reaches a Copilot task launch only when the daemon turns it on.
#[test]
fn copilot_task_passes_the_credit_cap_only_when_it_is_on() {
    let off = launched_argv(COPILOT_AGENT, Some("auto"), |_| {});
    assert!(!off.iter().any(|arg| arg == "--max-ai-credits"), "{off:?}");
    let on = launched_argv(COPILOT_AGENT, Some("auto"), |config| {
        config.copilot_credit_cap = true;
    });
    let at = on
        .iter()
        .position(|arg| *arg == "--max-ai-credits")
        .unwrap();
    assert_eq!(on[at + 1], "30");
    assert_eq!(
        on.iter().filter(|arg| **arg == "--max-ai-credits").count(),
        1
    );
}

#[test]
fn launch_event_and_task_record_report_the_level() {
    let fixture = Fixture::new();
    let record = fixture.marker("argv");
    let program = recording_agent(&fixture, &record);
    let mut diagnostics = None;
    let api = fixture.api_with(&program, |config| {
        config.claude_program = Some(program.clone());
        diagnostics = Some(config.diagnostics.clone());
    });
    let diagnostics = diagnostics.unwrap();
    let mut contract = launch_contract(&fixture, "claude-code");
    contract["permission"] = json!("auto");
    let submitted = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "level-report", "contract": contract}),
        )
        .unwrap();
    assert_eq!(submitted["contract"]["permission"], "auto");
    wait_until("the launch event", || {
        diagnostics
            .lines()
            .iter()
            .any(|line| line.contains("agent_launched"))
    });
    let lines = diagnostics.lines();
    assert!(
        lines.iter().any(|line| line.contains("agent_launched")
            && line.contains("claude-code:auto:task:v1")
            && line.contains("auto")),
        "{lines:?}"
    );
    api.shutdown();
}

/// Leaves `task_id` Running with a Running session, as a daemon that died
/// mid-run would. `identity` is the recorded agent process, if any.
fn seed_interrupted_run(store: &SqliteStore, fixture: &Fixture, task_id: &str, pid: Option<u32>) {
    seed_run_with_marker(store, fixture, task_id, pid.map(|pid| (pid, None)));
}

/// Seeds a task with one Running session. `process` is the session's PID and the run marker it
/// carries, when it has a process at all.
fn seed_run_with_marker(
    store: &SqliteStore,
    fixture: &Fixture,
    task_id: &str,
    process: Option<(u32, Option<&RunMarker>)>,
) {
    create_task(store, fixture, &queued_contract(fixture, task_id));
    store.transition(task_id, TaskEvent::Admit).unwrap();
    let worktrees = fixture.data().join("worktrees");
    fs::create_dir_all(&worktrees).unwrap();
    let treehouse = Treehouse::new(test_treehouse_program(), &fixture.data()).unwrap();
    let workspace_id = format!("{task_id}-workspace-1");
    let worktree = create_task_worktree(
        &Repository::new(&fixture.repo).unwrap(),
        task_id,
        "HEAD",
        &fs::canonicalize(worktrees).unwrap(),
        &BranchPrefix::default(),
        &treehouse,
        &workspace_id,
    )
    .unwrap();
    store
        .add_workspace(&Workspace {
            id: workspace_id,
            task_id: task_id.into(),
            path: worktree.path().display().to_string(),
            branch: worktree.branch().to_string(),
            base_commit: worktree.base_sha().to_string(),
        })
        .unwrap();
    let attempt = format!("{task_id}-attempt-1");
    let session = format!("{task_id}-session-1");
    store
        .add_attempt(
            task_id,
            &Attempt {
                id: attempt.clone(),
                task_id: task_id.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    store
        .transition(task_id, TaskEvent::ExecutionStarted)
        .unwrap();
    store
        .update_attempt_state(task_id, &attempt, AttemptState::Running)
        .unwrap();
    store
        .add_session(
            task_id,
            &Session {
                id: session.clone(),
                attempt_id: attempt,
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    if let Some((pid, marker)) = process {
        let identity = capture_process_identity(pid).unwrap();
        store
            .record_session_identity_with_marker(
                task_id,
                &session,
                &identity,
                marker.map(RunMarker::as_str),
            )
            .unwrap();
    }
    store
        .update_session_state(task_id, &session, SessionState::Running)
        .unwrap();
}

#[test]
fn restart_terminates_an_orphaned_agent_then_fails_its_task_and_resumes_scheduling() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);

    let mut orphan = Command::new("/bin/sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    let orphan_pid = orphan.id();
    let (exited_tx, exited_rx) = std::sync::mpsc::channel();
    let reaper = thread::spawn(move || exited_tx.send(orphan.wait().unwrap()).unwrap());
    seed_interrupted_run(&store, &fixture, "orphaned", Some(orphan_pid));
    create_task(&store, &fixture, &queued_contract(&fixture, "waiting"));
    store.transition("waiting", TaskEvent::Admit).unwrap();

    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &succeeding_agent(&fixture)),
    )
    .unwrap();

    let status = exited_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("orphaned agent was not terminated");
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    reaper.join().unwrap();
    wait_until("interrupted task to be failed", || {
        store.get("orphaned").unwrap().state == TaskState::Failed
    });
    let orphaned = store.get("orphaned").unwrap();
    assert_eq!(orphaned.attempts[0].state, AttemptState::Failed);
    assert_eq!(orphaned.sessions[0].state, SessionState::Exited);
    // Scheduling resumed only after the gate passed.
    wait_until("queued task to run", || {
        store.get("waiting").unwrap().state == TaskState::Succeeded
    });
    assert_eq!(executor.blocked_reason(), None);
    executor.shutdown();
}

#[test]
fn restart_fails_a_run_whose_agent_already_exited() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let mut gone = Command::new("/bin/sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    let identity = capture_process_identity(gone.id()).unwrap();
    gone.kill().unwrap();
    gone.wait().unwrap();
    seed_interrupted_run(&store, &fixture, "dead-agent", None);
    store
        .record_session_identity("dead-agent", "dead-agent-session-1", &identity)
        .unwrap();

    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &succeeding_agent(&fixture)),
    )
    .unwrap();
    wait_until("dead agent's task to fail", || {
        store.get("dead-agent").unwrap().state == TaskState::Failed
    });
    assert_eq!(
        store.get("dead-agent").unwrap().attempts[0].state,
        AttemptState::Failed
    );
    executor.shutdown();
}

#[test]
fn restart_gate_blocks_launches_while_a_run_cannot_be_proven_dead() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    // Running with no recorded process identity: nothing can prove it exited.
    seed_interrupted_run(&store, &fixture, "unknown", None);
    create_task(&store, &fixture, &queued_contract(&fixture, "held-back"));
    store.transition("held-back", TaskEvent::Admit).unwrap();

    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &succeeding_agent(&fixture)),
    )
    .unwrap();
    wait_until("gate to report a blocker", || {
        executor.blocked_reason().is_some()
    });
    thread::sleep(Duration::from_millis(300));
    assert_eq!(store.get("held-back").unwrap().state, TaskState::Queued);
    assert_eq!(store.get("unknown").unwrap().state, TaskState::Running);
    executor.shutdown();
}

fn events(diag: &orchestrator_diagnostics::Diagnostics, name: &str) -> Vec<Value> {
    diag.lines()
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["event"] == name)
        .collect()
}

#[test]
fn fast_exit_before_identity_preserves_failure_status() {
    let fixture = Fixture::new();
    let agent = fixture.script("fast-agent", &format!("{THREAD_STARTED}exit 3\n"));
    let diag = Diagnostics::memory();
    let api = fixture.api_with(&agent, |config| {
        config.diagnostics = diag.clone();
        config.wait_for_exit_before_identity = true;
    });
    let task_id = fixture.submit(&api, "fast-exit", 0);
    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(failed["attempts"][0]["state"], "Failed");
    wait_until("exit diagnostic", || {
        !events(&diag, "agent_exited").is_empty()
    });
    assert_eq!(events(&diag, "agent_exited")[0]["exit_code"], "3");
    assert_eq!(events(&diag, "identity_skipped_agent_exited").len(), 1);
    let session = failed["sessions"][0]["id"].as_str().unwrap();
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    assert!(store.session_identity(&task_id, session).unwrap().is_none());
    api.shutdown();
}

#[test]
fn failed_agent_is_reported_with_its_exit_and_the_preserved_worktree() {
    let fixture = Fixture::new();
    let agent = fixture.script(
        "partial-agent",
        &format!("{THREAD_STARTED}echo half > partial.txt\nexit 3\n"),
    );
    let diag = Diagnostics::memory();
    let api = fixture.api_with(&agent, |config| config.diagnostics = diag.clone());
    let task_id = fixture.submit(&api, "partial-1", 0);
    wait_state(&api, &task_id, "Failed");
    wait_until("failure event", || {
        !events(&diag, "task_attempt_failed").is_empty()
    });

    let exited = &events(&diag, "agent_exited")[0];
    assert_eq!(exited["task_id"], task_id.as_str());
    assert_eq!(exited["outcome"], "failed");
    assert_eq!(exited["exit_code"], "3");
    let failed = &events(&diag, "task_attempt_failed")[0];
    assert_eq!(failed["records_complete"], "true");
    assert_eq!(failed["uncommitted_paths"], "1");
    let worktree = PathBuf::from(failed["worktree"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(worktree.join("partial.txt")).unwrap(),
        "half\n",
        "a failed run must keep what the agent wrote"
    );
    api.shutdown();
}

#[test]
fn task_launch_refuses_a_replaced_cli_without_required_permission_options() {
    use crate::api::load::tests::{at, close_gate, cpu};

    let fixture = Fixture::new();
    let launched = fixture.marker("inference-started");
    let program = fixture.script("fake-codex", &format!("touch '{}'\n", launched.display()));
    let load = Arc::new(crate::api::load::LoadHandle::default());
    let last = close_gate(&load);
    let api = fixture.api_with(&program, |config| config.load = load.clone());
    // Prime the help cache via discovery so a stale cache would permit this task.
    api.dispatch("agents.capabilities", Value::Null).unwrap();
    let task_id = fixture.submit(&api, "changed-cli", 0);
    assert_eq!(task(&api, &task_id)["state"], "Queued");
    let replacement = fixture.script(
        "new-codex",
        &format!(
            "if [ \"$1\" = exec ] && [ \"$2\" = --help ]; then\n\
             printf '%s\\n' --json --ignore-user-config\nexit 0\nfi\n\
             touch '{}'\n",
            launched.display(),
        ),
    );
    fs::rename(replacement, &program).unwrap();
    assert_eq!(
        api.dispatch(
            "tasks.submit",
            json!({
                "idempotency_key": "refuse-replacement",
                "contract": {
                    "execution_target": "local",
                    "project_id": fixture.project_id(),
                    "parent_id": null,
                    "objective": "never launch this task",
                    "agent": "codex",
                    "kind": "Implement",
                    "dependencies": [],
                    "verification": "None",
                    "delivery": "ReportOnly",
                    "autonomy": "WorkspaceWrites",
                    "max_retries": 0,
                    "max_repairs": 0,
                    "profile": "standard"
                }
            }),
        ),
        Err(RpcError::Conflict)
    );
    for n in 1..=8 {
        load.record(cpu(0.0), at(last, n));
    }
    wait_state(&api, &task_id, "Failed");
    assert!(task(&api, &task_id)["attempts"][0]["failure_reason"]
        .as_str()
        .unwrap()
        .contains("--approve-for-me"));
    assert!(!launched.exists());
}

#[test]
fn launch_failure_is_reported_without_leaking_the_credential_in_the_program_path() {
    let fixture = Fixture::new();
    let diag = Diagnostics::memory();
    let missing = fixture
        .root
        .path()
        .join("token=SECRETVALUE0123456789")
        .join("codex");
    let api = fixture.api_with(&missing, |config| config.diagnostics = diag.clone());
    let task_id = fixture.submit(&api, "missing-1", 0);
    wait_state(&api, &task_id, "Failed");
    wait_until("launch failure event", || {
        !events(&diag, "agent_launch_failed").is_empty()
    });

    let launch = &events(&diag, "agent_launch_failed")[0];
    assert_eq!(launch["task_id"], task_id.as_str());
    assert_eq!(launch["agent"], "codex");
    assert_eq!(launch["error"], "the agent executable was not found");
    for line in diag.lines() {
        assert!(!line.contains("SECRETVALUE"), "credential leaked: {line}");
    }
    api.shutdown();
}

#[test]
fn a_remote_less_local_review_candidate_can_be_rejected_without_delivery() {
    let fixture = Fixture::new();
    let program = fixture.script(
        "review-codex",
        &format!("{THREAD_STARTED}printf 'Manual test line.\\n' >> sample.txt\n{TURN_COMPLETED}"),
    );
    let api = fixture.api(&program);
    let mut contract = launch_contract(&fixture, "codex");
    contract["delivery"] = json!("LocalReview");
    let submitted = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "local-review", "contract": contract}),
        )
        .unwrap();
    let id = submitted["contract"]["id"].as_str().unwrap();
    wait_state(&api, id, "Succeeded");
    let evidence = api
        .dispatch("review.evidence", json!({"task_id": id}))
        .unwrap();
    assert_eq!(evidence["snapshot"]["files"], json!(["sample.txt"]));
    assert!(evidence["snapshot"]["diff"]
        .as_str()
        .unwrap()
        .contains("+Manual test line."));
    assert_eq!(evidence["review_state"], "awaiting_decision");
    assert_eq!(evidence["decision_ready"], false);
    let approval_id = evidence["approval"]["id"].as_str().unwrap();
    assert!(matches!(
        api.dispatch(
            "approvals.resolve",
            json!({"approval_id": approval_id, "decision": "approve", "idempotency_key": "approve"}),
        ),
        Err(RpcError::ConflictDetail(_))
    ));
    let rejection = api
        .dispatch(
            "approvals.resolve",
            json!({"approval_id": approval_id, "decision": "reject", "idempotency_key": "reject"}),
        )
        .unwrap();
    assert_eq!(rejection["state"]["state"], "rejected");
    assert_eq!(
        fs::read_to_string(fixture.repo.join("sample.txt")).unwrap(),
        "base\n"
    );
    let status = Command::new("git")
        .current_dir(&fixture.repo)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(status.status.success());
    assert_eq!(status.stdout, b"");
}

#[test]
fn an_empty_repository_is_refused_at_admission_until_it_has_a_commit() {
    let fixture = Fixture::new();
    let empty_repo = fixture.root.path().join("empty-repo");
    fs::create_dir_all(&empty_repo).unwrap();
    run_git(&empty_repo, &["init", "--initial-branch=main"]);
    let project_id = fs::canonicalize(&empty_repo).unwrap().display().to_string();
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: project_id.clone(),
            root_path: project_id.clone(),
            settings: json!({}),
        })
        .unwrap();
    drop(store);
    let api = fixture.api(&fixture.root.path().join("missing-codex"));
    let mut contract = launch_contract(&fixture, "codex");
    contract["project_id"] = json!(project_id);
    let submit = |key: &str| {
        api.dispatch(
            "tasks.submit",
            json!({"idempotency_key": key, "contract": contract.clone()}),
        )
    };
    assert_eq!(
        submit("empty-head-1"),
        Err(RpcError::InvalidParamsDetail(
            crate::base_resolver::BASE_UNSELECTABLE.to_owned()
        ))
    );
    assert_eq!(api.dispatch("tasks.list", Value::Null).unwrap(), json!([]));

    run_git(&empty_repo, &["config", "user.name", "executor test"]);
    run_git(
        &empty_repo,
        &["config", "user.email", "executor@example.invalid"],
    );
    fs::write(empty_repo.join("initial.txt"), "initial\n").unwrap();
    run_git(&empty_repo, &["add", "initial.txt"]);
    run_git(&empty_repo, &["commit", "-m", "initial"]);

    submit("empty-head-2").unwrap();
    assert_eq!(
        api.dispatch("tasks.list", Value::Null)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    api.shutdown();
}

#[test]
fn launch_failures_are_stored_on_their_attempt_and_survive_retry() {
    let fixture = Fixture::new();
    let api = fixture.api(&fixture.root.path().join("missing-codex"));
    let task_id = fixture.submit(&api, "launch-failure-1", 1);
    let first = wait_state(&api, &task_id, "Failed");
    let first_sessions = first["sessions"].as_array().unwrap();
    assert_eq!(first_sessions.len(), 1);
    assert_eq!(first_sessions[0]["state"], "Aborted");
    assert_eq!(first_sessions[0]["attempt_id"], first["attempts"][0]["id"]);

    api.dispatch(
        "tasks.retry",
        json!({"task_id": task_id, "idempotency_key": "launch-failure-retry-1"}),
    )
    .unwrap();
    wait_until("second launch failure", || {
        let record = task(&api, &task_id);
        record["state"] == "Failed" && record["attempts"].as_array().unwrap().len() == 2
    });
    let retried = task(&api, &task_id);
    let attempts = retried["attempts"].as_array().unwrap();
    assert_eq!(attempts[0]["state"], "Failed");
    assert_eq!(attempts[1]["state"], "Failed");
    for attempt in attempts {
        assert_eq!(
            attempt["failure_reason"],
            "The daemon could not start the selected agent. Check that its CLI is installed and signed in, then retry; see the daemon log for details."
        );
    }
    let sessions = retried["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert!(sessions
        .iter()
        .any(|session| session["attempt_id"] == attempts[1]["id"]));
    api.shutdown();
}

/// The defaults row a project with a base branch `base_branch` and the prefix `team/` has.
fn project_defaults_row(
    fixture: &Fixture,
    base_branch: &str,
) -> orchestrator_store::ProjectDefaultsRow {
    orchestrator_store::ProjectDefaultsRow {
        cloud_execution: false,
        project_id: fixture.project_id(),
        mode: "local-only".to_owned(),
        base_branch: Some(base_branch.to_owned()),
        branch_prefix: Some("team/".to_owned()),
        checks: Vec::new(),
        focused_checks: Vec::new(),
        merge_method: "squash".to_owned(),
        agent: None,
        rules: None,
        updated_at: String::new(),
    }
}

#[test]
fn a_task_is_created_from_the_projects_base_branch_and_prefix() {
    let fixture = Fixture::new();
    // `release-1` is one commit ahead of `main`, and `main` stays checked out.
    run_git(&fixture.repo, &["checkout", "-q", "-b", "release-1"]);
    fs::write(fixture.repo.join("release.txt"), "release\n").unwrap();
    run_git(&fixture.repo, &["add", "release.txt"]);
    run_git(&fixture.repo, &["commit", "-q", "-m", "release"]);
    run_git(&fixture.repo, &["checkout", "-q", "main"]);
    let api = fixture.api(&succeeding_agent(&fixture));
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    store
        .set_project_defaults(&project_defaults_row(&fixture, "release-1"))
        .unwrap();
    let task_id = fixture.submit(&api, "base-1", 0);

    wait_state(&api, &task_id, "Succeeded");
    let workspace = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .find(|workspace| workspace.task_id == task_id)
        .unwrap();
    assert!(
        workspace.branch.starts_with("team/"),
        "{}",
        workspace.branch
    );
    let tip = Command::new("git")
        .arg("-C")
        .arg(&fixture.repo)
        .args(["rev-parse", "release-1"])
        .output()
        .unwrap();
    assert_eq!(
        workspace.base_commit,
        String::from_utf8(tip.stdout).unwrap().trim()
    );
    api.shutdown();
}

/// The worktree path a task's first workspace records.
fn workspace_path(fixture: &Fixture, task_id: &str) -> String {
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .find(|workspace| workspace.task_id == task_id)
        .unwrap()
        .path
}

/// Leases one more worktree from the same pool and returns its path. A slot that was
/// returned is handed out again, so the path matches it; a slot still leased is not.
fn lease_one_more(fixture: &Fixture) -> String {
    let treehouse = Treehouse::new(test_treehouse_program(), &fixture.data()).unwrap();
    let worktrees = fs::canonicalize(fixture.data().join("worktrees")).unwrap();
    let worktree = create_task_worktree(
        &Repository::new(&fixture.repo).unwrap(),
        "lease-probe",
        "HEAD",
        &worktrees,
        &BranchPrefix::default(),
        &treehouse,
        "lease-probe-workspace-1",
    )
    .unwrap();
    worktree.path().display().to_string()
}

#[test]
fn archiving_a_finished_task_returns_its_worktree_slot_to_the_pool() {
    let fixture = Fixture::new();
    let api = fixture.api(&succeeding_agent(&fixture));
    let task_id = fixture.submit(&api, "archive-release", 0);
    wait_state(&api, &task_id, "Succeeded");
    let leased = workspace_path(&fixture, &task_id);

    // The run committed work that was never delivered: the archive is refused until the user
    // discards it (DPES-1108 phase 5).
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    assert!(store.has_unlanded_candidate(&task_id).unwrap());
    assert_eq!(
        api.dispatch(
            "tasks.archive",
            json!({"task_ids": [task_id], "idempotency_key": "archive-refused-call"}),
        ),
        Err(RpcError::Conflict)
    );
    api.dispatch(
        "tasks.discard",
        json!({"task_id": task_id, "idempotency_key": "archive-release-discard"}),
    )
    .unwrap();
    api.dispatch(
        "tasks.archive",
        json!({"task_ids": [task_id], "idempotency_key": "archive-release-call"}),
    )
    .unwrap();

    assert_eq!(lease_one_more(&fixture), leased);
    // The path may now belong to another task, so it is no longer shown as this task's diff.
    assert_eq!(
        api.dispatch("workspaces.diff", json!({"task_id": task_id})),
        Err(RpcError::NotFound)
    );
    api.shutdown();
}

#[test]
fn archiving_keeps_the_slot_of_a_task_whose_worktree_is_dirty() {
    let fixture = Fixture::new();
    let api = fixture.api(&succeeding_agent(&fixture));
    let task_id = fixture.submit(&api, "archive-dirty", 0);
    wait_state(&api, &task_id, "Succeeded");
    let leased = workspace_path(&fixture, &task_id);
    fs::write(Path::new(&leased).join("scratch.txt"), "uncommitted\n").unwrap();
    api.dispatch(
        "tasks.discard",
        json!({"task_id": task_id, "idempotency_key": "archive-dirty-discard"}),
    )
    .unwrap();

    let archived = api
        .dispatch(
            "tasks.archive",
            json!({"task_ids": [task_id], "idempotency_key": "archive-dirty-call"}),
        )
        .unwrap();

    assert_eq!(archived, json!({"archived": [task_id]}));
    assert_eq!(
        fs::read_to_string(Path::new(&leased).join("scratch.txt")).unwrap(),
        "uncommitted\n"
    );
    assert_ne!(lease_one_more(&fixture), leased);
    api.shutdown();
}

#[test]
fn a_missing_treehouse_fails_the_attempt_with_a_stable_reason() {
    let fixture = Fixture::new();
    let api = fixture.api_with(&fixture.root.path().join("missing-codex"), |config| {
        config.treehouse_program = fixture.root.path().join("no-such-treehouse");
    });
    let task_id = fixture.submit(&api, "no-treehouse", 0);

    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(
        failed["attempts"][0]["failure_reason"],
        WORKTREE_MANAGER_MISSING
    );
    assert_eq!(failed["sessions"], json!([]));
    api.shutdown();
}

#[test]
fn a_missing_base_branch_fails_the_attempt_with_a_stable_reason() {
    let reason = failure_reason_with_stored_base("deleted-branch", "base-2");
    assert_eq!(reason, BASE_BRANCH_MISSING);
    assert!(!reason.contains("deleted-branch"));
}

#[test]
fn an_unsafe_stored_base_branch_fails_the_attempt_with_a_stable_reason() {
    assert_eq!(
        failure_reason_with_stored_base("main~1", "base-4"),
        BASE_BRANCH_MISSING
    );
}

/// The task is admitted in place, as a home that has since become a repository, so the
/// launch re-checks the stored base branch.
fn failure_reason_with_stored_base(base_branch: &str, task_id: &str) -> String {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    store
        .set_project_defaults(&project_defaults_row(&fixture, base_branch))
        .unwrap();
    let contract = queued_contract(&fixture, task_id);
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &contract).unwrap();
    store.create(&contract, &assignment).unwrap();
    store.transition(task_id, TaskEvent::Admit).unwrap();
    let executor = Executor::start(
        store.clone(),
        fixture.config(&data, &fixture.root.path().join("missing-codex")),
    )
    .unwrap();

    wait_until("stored-base task to fail", || {
        store.get(task_id).unwrap().state == TaskState::Failed
    });
    let task = store.get(task_id).unwrap();
    let reason = task.attempts[0].failure_reason.clone().unwrap();
    executor.shutdown();
    reason
}

#[test]
fn a_tag_with_the_base_branchs_name_never_decides_the_base() {
    let fixture = Fixture::new();
    run_git(&fixture.repo, &["checkout", "-q", "-b", "release-1"]);
    fs::write(fixture.repo.join("release.txt"), "release\n").unwrap();
    run_git(&fixture.repo, &["add", "release.txt"]);
    run_git(&fixture.repo, &["commit", "-q", "-m", "release"]);
    run_git(&fixture.repo, &["checkout", "-q", "main"]);
    // The tag has the branch's name but points at the older commit on `main`.
    run_git(&fixture.repo, &["tag", "release-1", "main"]);
    let api = fixture.api(&succeeding_agent(&fixture));
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    store
        .set_project_defaults(&project_defaults_row(&fixture, "release-1"))
        .unwrap();
    let task_id = fixture.submit(&api, "base-3", 0);

    wait_state(&api, &task_id, "Succeeded");
    let workspace = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .find(|workspace| workspace.task_id == task_id)
        .unwrap();
    let tip = Command::new("git")
        .arg("-C")
        .arg(&fixture.repo)
        .args(["rev-parse", "refs/heads/release-1"])
        .output()
        .unwrap();
    assert_eq!(
        workspace.base_commit,
        String::from_utf8(tip.stdout).unwrap().trim()
    );
    api.shutdown();
}

#[test]
fn an_unsafe_base_branch_is_refused_at_admission() {
    let fixture = Fixture::new();
    let api = fixture.api(&fixture.root.path().join("missing-codex"));
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    store
        .set_project_defaults(&project_defaults_row(&fixture, "main~1"))
        .unwrap();
    let refused = api.dispatch(
        "tasks.submit",
        json!({
            "idempotency_key": "unsafe-base-1",
            "contract": launch_contract(&fixture, "codex"),
        }),
    );
    assert!(matches!(refused, Err(RpcError::InvalidParamsDetail(_))));
    assert_eq!(api.dispatch("tasks.list", Value::Null).unwrap(), json!([]));
    api.shutdown();
}

#[test]
fn an_unresolvable_base_ref_reports_the_base_branch_missing_reason() {
    let error = GitError::InvalidBaseRef {
        refspec: "refs/heads/feat/gone".to_owned(),
        detail: "not a valid object name".to_owned(),
    };
    assert_eq!(worktree_failure_reason(&error), BASE_BRANCH_MISSING);
}

#[test]
fn a_repository_without_a_head_commit_reports_the_no_commit_reason() {
    let error = GitError::InvalidBaseRef {
        refspec: "HEAD".to_owned(),
        detail: "ref did not resolve to a commit".to_owned(),
    };
    let no_commit = "The repository has no commit at HEAD. Create an initial commit in the registered repository, then retry.";
    assert_eq!(worktree_failure_reason(&error), no_commit);
    let wrapped = GitError::CreationFailed {
        path: PathBuf::from("/tmp/worktrees/task-one"),
        branch: "team/task-one".to_owned(),
        source: Box::new(error),
    };
    assert_eq!(worktree_failure_reason(&wrapped), no_commit);
}

#[test]
fn rpc_failures_are_reported_by_method_and_class_but_never_with_parameters() {
    let fixture = Fixture::new();
    let diag = Diagnostics::memory();
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        config.diagnostics = diag.clone()
    });
    let waiting = fixture.submit_at(&api, "dep-parent", "pi", 0, &[], Some("restricted"));
    let second = fixture.submit_full(&api, "dep-child", "codex", 5, &[&waiting]);
    assert_eq!(
        api.dispatch(
            "tasks.retry",
            json!({"task_id": second, "idempotency_key": "retry-hunter2hunter2"})
        ),
        Err(RpcError::Conflict)
    );
    assert_eq!(
        api.dispatch(
            "tasks.retry",
            json!({"task_id": "missing", "idempotency_key": "k"})
        ),
        Err(RpcError::NotFound)
    );

    let failed = events(&diag, "rpc_failed");
    assert_eq!(
        failed.len(),
        1,
        "caller mistakes such as NotFound stay quiet"
    );
    assert_eq!(failed[0]["method"], "tasks.retry");
    assert_eq!(failed[0]["level"], "warn");
    assert_eq!(failed[0]["error"], "Conflict");
    assert!(!diag.lines().join("\n").contains("hunter2"));
    api.shutdown();
}

#[test]
fn update_idle_waits_for_a_running_agent_and_its_supervisor_then_accepts() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let api = fixture.api(&waiting_agent(&fixture, &release));
    let task_id = fixture.submit(&api, "update-idle-1", 0);
    wait_state(&api, &task_id, "Running");

    assert!(!api.try_begin_idle_shutdown());

    fs::write(&release, "go").unwrap();
    wait_state(&api, &task_id, "Succeeded");
    wait_until("the supervisor thread to end", || {
        api.try_begin_idle_shutdown()
    });
    let rejected = api.dispatch(
        "tasks.submit",
        json!({
            "idempotency_key": "update-idle-2",
            "contract": {
                "execution_target": "local",
                "project_id": fixture.project_id(),
                "parent_id": null,
                "objective": "after the gate closed",
                "kind": "Implement",
                "agent": "codex",
                "dependencies": [],
                "verification": "None",
                "delivery": "ReportOnly",
                "autonomy": "WorkspaceWrites",
                "max_retries": 0,
                "max_repairs": 0,
                "profile": "standard"
            }
        }),
    );
    assert_eq!(rejected, Err(RpcError::Conflict));
    api.shutdown();
}

#[test]
fn update_idle_a_closed_gate_holds_back_the_scheduler_until_it_reopens() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let contract = TaskContract {
        cloud_overflow: None,
        id: "queued-task".into(),
        project_id: fixture.project_id(),
        parent_id: None,
        objective: "wait for the gate".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    };
    create_task(&store, &fixture, &contract);
    store
        .transition("queued-task", orchestrator_core::task::TaskEvent::Admit)
        .unwrap();
    let gate = StopGate::default();
    *gate.write().unwrap() = true;
    let config = fixture.config(&data, &succeeding_agent(&fixture));
    let executor = Executor::start_gated(
        store.clone(),
        config,
        gate.clone(),
        Arc::default(),
        SlotGate::default(),
    )
    .unwrap();

    executor.wake();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(store.get("queued-task").unwrap().state, TaskState::Queued);
    assert!(!executor.has_live_workers());

    *gate.write().unwrap() = false;
    executor.wake();
    wait_until("the reopened scheduler to run the task", || {
        store.get("queued-task").unwrap().state == TaskState::Succeeded
    });
    executor.shutdown();
}

#[test]
fn restart_reports_the_orphan_it_stopped_and_the_runs_it_interrupted() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let mut orphan = Command::new("/bin/sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    let orphan_pid = orphan.id();
    let reaper = thread::spawn(move || orphan.wait().unwrap());
    seed_interrupted_run(&store, &fixture, "orphaned", Some(orphan_pid));

    let config = fixture.config(&data, &succeeding_agent(&fixture));
    let diag = config.diagnostics.clone();
    let executor = Executor::start(store.clone(), config).unwrap();
    wait_until("gate to open", || {
        !events(&diag, "recovery_gate_open").is_empty()
    });
    reaper.join().unwrap();

    let stopped = &events(&diag, "orphan_terminated")[0];
    assert_eq!(stopped["task_id"], "orphaned");
    assert_eq!(stopped["pid"], orphan_pid.to_string().as_str());
    let opened = &events(&diag, "recovery_gate_open")[0];
    assert_eq!(opened["interrupted_task_ids"], "orphaned");
    executor.shutdown();
}

/// The scheduler thread holds its own reference to the executor's state, so a dropped executor that did not tell it to
/// stop kept running passes forever (DPES-1370). Here nothing else holds the state, so the count reaching one means
/// the thread ended.
#[test]
fn dropping_an_executor_without_shutdown_ends_its_scheduler_thread() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    let executor =
        Executor::start(store, fixture.config(&data, &succeeding_agent(&fixture))).unwrap();
    let inner = Arc::clone(executor.inner());

    drop(executor);

    assert!(
        inner.stop.load(Ordering::SeqCst),
        "a dropped executor must stop its scheduler"
    );
    wait_until("the scheduler thread to end", || {
        Arc::strong_count(&inner) == 1
    });
}

#[cfg(unix)]
#[test]
fn shutdown_ends_the_marked_processes_of_a_running_session() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let marker = RunMarker::new_unique();
    let mut leader = Command::new("/bin/sh")
        .args(["-c", "sleep 300 & wait"])
        .env(RUN_MARKER_ENV, marker.as_str())
        .process_group(0)
        .spawn()
        .unwrap();
    let leader_pid = leader.id();
    seed_run_with_marker(
        &store,
        &fixture,
        "running",
        Some((leader_pid, Some(&marker))),
    );
    let config = fixture.config(&data, &succeeding_agent(&fixture));
    // The gate stays closed, so recovery cannot stop the run before shutdown does.
    let stop_gate = StopGate::default();
    *stop_gate.write().unwrap() = true;
    let executor = Executor::start_gated(
        store.clone(),
        config,
        stop_gate,
        Arc::default(),
        SlotGate::default(),
    )
    .unwrap();

    executor.shutdown();

    wait_until("the leader to exit", || {
        leader.try_wait().unwrap().is_some()
    });
    wait_until("the marked child to leave the leader's group", || {
        !orchestrator_runtime::supervisor::process_group_alive(leader_pid)
    });
}

#[test]
fn restart_gate_refusal_is_reported_once_with_its_blocker() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    seed_interrupted_run(&store, &fixture, "unknown", None);

    let config = fixture.config(&data, &succeeding_agent(&fixture));
    let diag = config.diagnostics.clone();
    let executor = Executor::start(store.clone(), config).unwrap();
    wait_until("gate refusal event", || {
        !events(&diag, "recovery_gate_blocked").is_empty()
    });
    thread::sleep(Duration::from_millis(300));
    executor.shutdown();

    let blocked = events(&diag, "recovery_gate_blocked");
    assert_eq!(blocked.len(), 1, "an unchanged refusal is not repeated");
    assert!(blocked[0]["reason"].as_str().unwrap().contains("unknown"));
    assert_eq!(
        events(&diag, "shutdown_with_running_agents")[0]["task_ids"],
        "unknown"
    );
}

fn spawn_group_leader() -> std::process::Child {
    Command::new("/bin/sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap()
}

#[test]
fn restart_never_signals_an_agent_whose_owner_daemon_is_still_alive() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
    fixture.register(&store);
    let mut agent = spawn_group_leader();
    seed_interrupted_run(&store, &fixture, "owned", Some(agent.id()));
    // This test process stands in for a live owning daemon.
    let owner = CancellationOwner::new(
        "owned".into(),
        "owned-attempt-1".into(),
        "owned-session-1".into(),
        uuid::Uuid::new_v4().simple().to_string(),
    )
    .unwrap()
    .with_exact_process_identity(capture_exact_process_identity(std::process::id()).unwrap());
    store.register_cancellation_owner(&owner).unwrap();

    terminate_orphaned_agents(&store, &Diagnostics::memory());

    assert!(
        agent.try_wait().unwrap().is_none(),
        "an agent with a live owner must not be signaled"
    );
    agent.kill().unwrap();
    agent.wait().unwrap();
}

#[test]
fn restart_never_signals_a_process_whose_identity_differs_from_the_recorded_one() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
    fixture.register(&store);
    // The live process now at the recorded pid started at a different time,
    // as after PID reuse. It is a group leader, so only the identity check
    // stands between it and SIGTERM.
    let mut reused = spawn_group_leader();
    let mut recorded = capture_process_identity(reused.id()).unwrap();
    recorded.start_time_micros = Some(
        recorded
            .start_time_micros
            .map_or(1, |started| started + 3_600_000_000),
    );
    seed_interrupted_run(&store, &fixture, "reused", None);
    store
        .record_session_identity("reused", "reused-session-1", &recorded)
        .unwrap();

    terminate_orphaned_agents(&store, &Diagnostics::memory());

    assert!(
        reused.try_wait().unwrap().is_none(),
        "a process that does not match the recorded identity must not be signaled"
    );
    reused.kill().unwrap();
    reused.wait().unwrap();
}

#[test]
fn capabilities_probe_is_bounded_and_kills_a_wedged_agent_by_pid() {
    let fixture = Fixture::new();
    let pid_file = fixture.marker("wedged.pids");
    let wedged = fixture.script(
        "wedged-copilot",
        &format!(
            "echo $$ > '{0}'\nsleep 300 &\necho $! >> '{0}'\nwait\n",
            pid_file.display()
        ),
    );
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        config.copilot_program = Some(wedged.clone());
        config.probe_timeout = Duration::from_secs(2);
    });

    // A script written moments ago can fail to exec with ETXTBSY while another
    // test thread forks; such a failed spawn is quick and leaves no pid file,
    // so retry until the wedged script has actually run.
    let mut attempts = 0;
    let (agents, elapsed) = loop {
        let started = Instant::now();
        let agents = api.dispatch("agents.capabilities", json!({})).unwrap();
        let elapsed = started.elapsed();
        attempts += 1;
        if pid_file.exists() || attempts == 20 {
            break (agents, elapsed);
        }
        thread::sleep(Duration::from_millis(50));
    };

    assert!(elapsed < Duration::from_secs(10), "probe took {elapsed:?}");
    let copilot_entry = agents
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == COPILOT_AGENT)
        .unwrap();
    assert_eq!(copilot_entry["launchable"], false);
    assert_eq!(copilot_entry["capabilities"], Value::Null);
    let pids = fs::read_to_string(&pid_file).unwrap();
    for pid in pids.split_whitespace() {
        let pid: i32 = pid.parse().unwrap();
        wait_until("wedged probe process to be killed", || unsafe {
            libc::kill(pid, 0) != 0
        });
    }
}

#[test]
fn copilot_capabilities_reuse_cached_detection_for_unchanged_executable() {
    let fixture = Fixture::new();
    let gate = fixture.marker("copilot.slow");
    let calls = fixture.marker("copilot.calls");
    let copilot = fixture.script(
        "copilot-transient-slow",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then\n  echo call >> '{calls}'\n  if [ -f '{gate}' ]; then sleep 3; fi\n  echo 'GitHub Copilot CLI 1.0.109.'\nfi\n",
            calls = calls.display(),
            gate = gate.display(),
        ),
    );
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        config.copilot_program = Some(copilot.clone());
        config.probe_timeout = Duration::from_secs(2);
    });

    let first = api.dispatch("agents.capabilities", json!({})).unwrap();
    let first_copilot = first
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == COPILOT_AGENT)
        .unwrap();
    assert_eq!(first_copilot["installed"], true);
    assert_eq!(first_copilot["launchable"], true);

    // A subsequent call against the same binary must serve the cached detection
    // instead of re-spawning `copilot --version` under the 1.5 s probe budget.
    fs::write(&gate, "slow").unwrap();
    let second = api.dispatch("agents.capabilities", json!({})).unwrap();
    let second_copilot = second
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == COPILOT_AGENT)
        .unwrap();
    assert_eq!(second_copilot["installed"], true);
    assert_eq!(second_copilot["launchable"], true);
    assert_eq!(
        fs::read_to_string(&calls).unwrap().lines().count(),
        1,
        "an unchanged Copilot executable must not re-run --version on every capabilities poll"
    );

    // Replacing the binary at the same path invalidates the cache and triggers a fresh probe.
    fs::remove_file(&gate).unwrap();
    let replacement = fixture.script(
        "copilot-transient-slow-replaced",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then\n  echo call >> '{calls}'\n  echo 'GitHub Copilot CLI 1.0.110.'\nfi\n",
            calls = calls.display(),
        ),
    );
    fs::rename(&replacement, &copilot).unwrap();
    let third = api.dispatch("agents.capabilities", json!({})).unwrap();
    let third_copilot = third
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == COPILOT_AGENT)
        .unwrap();
    assert_eq!(third_copilot["installed"], true);
    assert_eq!(third_copilot["launchable"], true);
    assert_eq!(
        fs::read_to_string(&calls).unwrap().lines().count(),
        2,
        "replacing the Copilot executable must invalidate the cached detection and re-probe"
    );

    // Removing the binary invalidates the cache and reports unavailable.
    fs::remove_file(&copilot).unwrap();
    let fourth = api.dispatch("agents.capabilities", json!({})).unwrap();
    let fourth_copilot = fourth
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == COPILOT_AGENT)
        .unwrap();
    assert_eq!(fourth_copilot["installed"], false);
    assert_eq!(fourth_copilot["launchable"], false);
    assert_eq!(fourth_copilot["capabilities"], Value::Null);
    api.shutdown();
}

fn queue_snapshot(api: &DaemonApi) -> Value {
    api.dispatch("queue.snapshot", json!({})).unwrap()
}

fn queue_ids(entries: &Value) -> Vec<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["task_id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn queue_snapshot_reports_a_closed_restart_gate_from_the_running_executor() {
    let fixture = Fixture::new();
    let data = fixture.data();
    {
        let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
        fixture.register(&store);
        // Running with no recorded process identity: the gate cannot open.
        seed_interrupted_run(&store, &fixture, "unknown", None);
        create_task(&store, &fixture, &queued_contract(&fixture, "held-back"));
        store.transition("held-back", TaskEvent::Admit).unwrap();
    }
    let api = DaemonApi::with_executor(&data, fixture.config(&data, &succeeding_agent(&fixture)))
        .unwrap();

    wait_until("snapshot to report the closed gate", || {
        queue_snapshot(&api)["dispatch_blocked"] == true
    });

    let result = queue_snapshot(&api);
    assert_eq!(queue_ids(&result["running"]), ["unknown"]);
    let held_back = &result["queued"][0];
    assert_eq!(held_back["task_id"], "held-back");
    assert_eq!(held_back["waiting_reason"], "other");
    assert_eq!(held_back["waiting_detail"], "dispatch_blocked");
    api.shutdown();
}

#[test]
fn queue_snapshot_orders_the_queue_from_the_executors_fairness_cursor() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let release = fixture.marker("release");
    {
        let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
        fixture.register(&store);
        // Sorts after the fixture project, which is a filesystem path.
        store
            .register_project(&Project {
                id: "zz-other".into(),
                root_path: "/zz-other".into(),
                settings: json!({}),
            })
            .unwrap();
        for (id, project) in [("p1", None), ("p2", None), ("q1", Some("zz-other"))] {
            let mut contract = queued_contract(&fixture, id);
            if let Some(project) = project {
                contract.project_id = project.into();
            }
            create_task(&store, &fixture, &contract);
            store.transition(id, TaskEvent::Admit).unwrap();
        }
    }
    let config = fixture.config(&data, &waiting_agent(&fixture, &release));
    config
        .limits
        .set(SchedulerLimits::new(Some(1), Some(1)).unwrap());
    let api = DaemonApi::with_executor(&data, config).unwrap();

    // The first pass starts p1 and records its project as the last started,
    // so the next pass would serve the other project first.
    wait_until("queue to follow the fairness cursor", || {
        let result = queue_snapshot(&api);
        queue_ids(&result["running"]) == ["p1"] && queue_ids(&result["queued"]) == ["q1", "p2"]
    });

    let result = queue_snapshot(&api);
    assert_eq!(result["dispatch_blocked"], false);
    assert_eq!(result["queued"][0]["position"], 1);
    assert_eq!(result["queued"][0]["waiting_reason"], "global_cap");
    api.shutdown();
    // Shutdown stops the running agent, so its run is left Running for the next start's reconcile
    // gate and is not settled as Succeeded.
    let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
    assert_eq!(store.get("p1").unwrap().state, TaskState::Running);
}

mod usage_paths {
    use super::*;
    use orchestrator_agents::{ReportedCost, UsageReport};
    use std::future::{ready, Future};
    use std::pin::Pin;

    type Next = orchestrator_agents::Result<Option<AgentEvent>>;

    /// A handle whose stream is scripted; usage is handed out once.
    struct ScriptedHandle {
        events: Vec<Next>,
        usage: Vec<UsageReport>,
    }

    impl AgentHandle for ScriptedHandle {
        fn pid(&self) -> u32 {
            0
        }
        fn run_marker(&self) -> Option<orchestrator_runtime::process_tree::RunMarker> {
            None
        }
        fn try_exited(&self) -> std::io::Result<bool> {
            Ok(false)
        }
        fn next_event<'a, 'b>(&'a mut self) -> Pin<Box<dyn Future<Output = Next> + Send + 'b>>
        where
            'a: 'b,
            Self: 'b,
        {
            let next = if self.events.is_empty() {
                Ok(None)
            } else {
                self.events.remove(0)
            };
            Box::pin(ready(next))
        }
        fn take_usage(&mut self) -> Vec<UsageReport> {
            std::mem::take(&mut self.usage)
        }
        fn cancel<'a, 'b>(
            &'a mut self,
        ) -> Pin<Box<dyn Future<Output = orchestrator_agents::Result<()>> + Send + 'b>>
        where
            'a: 'b,
            Self: 'b,
        {
            Box::pin(ready(Ok(())))
        }
        fn wait<'a, 'b>(
            &'a mut self,
        ) -> Pin<Box<dyn Future<Output = orchestrator_agents::Result<AgentExit>> + Send + 'b>>
        where
            'a: 'b,
            Self: 'b,
        {
            Box::pin(ready(Ok(AgentExit::Cancelled {
                code: None,
                last_message: None,
            })))
        }
    }

    fn cost_only_report(occurred_at_ms: Option<u64>) -> UsageReport {
        UsageReport {
            receipt_key: "result".into(),
            model: Some("model-a".into()),
            input_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            output_tokens: None,
            reasoning_tokens: None,
            cost: Some(ReportedCost {
                nanos: 8_638_800,
                currency: "USD".into(),
            }),
            occurred_at_ms,
            api_calls: None,
            first_prompt_tokens: None,
            peak_prompt_tokens: None,
        }
    }

    fn now_ms() -> u64 {
        unix_now_ms()
    }

    /// A Running task, its registered owner and the store holding both.
    fn running_owner(fixture: &Fixture, task_id: &str) -> (SqliteStore, CancellationOwner) {
        let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
        fixture.register(&store);
        seed_interrupted_run(&store, fixture, task_id, None);
        let owner = CancellationOwner::new(
            task_id.into(),
            format!("{task_id}-attempt-1"),
            format!("{task_id}-session-1"),
            uuid::Uuid::new_v4().simple().to_string(),
        )
        .unwrap();
        store.register_cancellation_owner(&owner).unwrap();
        (store, owner)
    }

    fn run(
        handle: ScriptedHandle,
        store: &SqliteStore,
        owner: &CancellationOwner,
    ) -> Result<MonitorOutcome, String> {
        let job = Job {
            images: Arc::from(Vec::new()),
            task_id: owner.task_id.clone(),
            project_id: "p".into(),
            attempt_id: owner.attempt_id.clone(),
            session_id: owner.session_id.clone(),
            agent: "codex".into(),
            objective: "objective".into(),
            model_selection: None,
            permission: Default::default(),
            worktree: PathBuf::new(),
            in_place: false,
            owns_pull_request: false,
            base_commit: String::new(),
            slot: None,
            status_dir: PathBuf::new(),
            session: JobSession::New(String::new()),
            babysit: None,
            continued: Continued::default(),
            diag: orchestrator_diagnostics::Diagnostics::memory(),
            output: Default::default(),
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(monitor_agent(Box::new(handle), store, owner, &job))
    }

    fn assert_cost_recorded_and_tokens_unknown(store: &SqliteStore) {
        let now = now_ms();
        let summary = store
            .usage_window_summary(now - 3_600_000, now + 3_600_000)
            .unwrap();
        let reported = &summary.providers[0].bucket.reported;
        assert_eq!(reported.costs.get("USD"), Some(&8_638_800));
        assert_eq!(
            reported.input_tokens, None,
            "unknown is never recorded as 0"
        );
        assert_eq!(reported.output_tokens, None);
    }

    #[test]
    fn thinking_and_tool_rows_are_stored_even_without_an_activity_board() {
        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "no-board");
        let handle = ScriptedHandle {
            events: vec![
                Ok(Some(AgentEvent::ThinkingDelta {
                    text: "weigh".into(),
                })),
                Ok(Some(AgentEvent::ThinkingDelta { text: "ing".into() })),
                Ok(Some(AgentEvent::ToolStarted {
                    tool_id: "c1".into(),
                    name: "shell".into(),
                    summary: "ls".into(),
                })),
                Ok(Some(AgentEvent::ThinkingDelta {
                    text: "after".into(),
                })),
                Ok(Some(AgentEvent::SessionExited { exit_code: Some(0) })),
            ],
            usage: Vec::new(),
        };
        run(handle, &store, &owner).unwrap();
        let page = store.session_activity(&owner.session_id, 0, 100).unwrap();
        let rows: Vec<(&str, &str)> = page
            .entries
            .iter()
            .map(|entry| (entry.kind.as_str(), entry.body.as_str()))
            .collect();
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[0], ("thinking", "weighing"));
        assert_eq!(rows[1].0, "tool_started");
        assert_eq!(rows[2], ("thinking", "after"));
    }

    #[test]
    fn usage_is_recorded_when_the_event_stream_fails() {
        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "stream-error");
        let handle = ScriptedHandle {
            events: vec![Err(orchestrator_agents::AgentError::Protocol(
                "broken stream".into(),
            ))],
            usage: vec![cost_only_report(None)],
        };
        let outcome = run(handle, &store, &owner).unwrap();
        assert!(outcome.supervision_error.is_some());
        assert_cost_recorded_and_tokens_unknown(&store);
    }

    #[test]
    fn usage_is_recorded_when_the_run_is_cancelled_before_any_event() {
        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "early-cancel");
        store.request_cancellation_for_task("early-cancel").unwrap();
        let handle = ScriptedHandle {
            events: Vec::new(),
            usage: vec![cost_only_report(None)],
        };
        let outcome = run(handle, &store, &owner).unwrap();
        assert!(outcome.cancellation_succeeded);
        assert_cost_recorded_and_tokens_unknown(&store);
    }

    #[test]
    fn a_silent_cancelled_run_records_nothing() {
        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "silent-cancel");
        store
            .request_cancellation_for_task("silent-cancel")
            .unwrap();
        let handle = ScriptedHandle {
            events: Vec::new(),
            usage: Vec::new(),
        };
        run(handle, &store, &owner).unwrap();
        let now = now_ms();
        let summary = store
            .usage_window_summary(now - 3_600_000, now + 3_600_000)
            .unwrap();
        assert!(summary.providers[0].bucket.reported.costs.is_empty());
        assert_eq!(summary.providers[0].bucket.sessions_with_cost, 0);
    }

    #[test]
    fn the_provider_timestamp_sets_the_receipt_window_end() {
        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "provider-time");
        let now = now_ms();
        let started = now - 60_000;
        let occurred = now - 30_000;
        let mut handle = ScriptedHandle {
            events: Vec::new(),
            usage: vec![cost_only_report(Some(occurred))],
        };
        record_usage(&mut handle, &store, &owner, started, None);
        let at_provider_time = store
            .usage_window_summary(occurred, occurred + 1_000)
            .unwrap();
        assert_eq!(
            at_provider_time.totals.reported.costs.get("USD"),
            Some(&8_638_800),
            "attributed to the provider's own time, not the time it was observed"
        );
        let at_observation = store
            .usage_window_summary(now - 1_000, now + 3_600_000)
            .unwrap();
        assert!(at_observation.totals.reported.costs.is_empty());
    }

    fn token_report(model: Option<&str>) -> UsageReport {
        UsageReport {
            receipt_key: "turn.completed:1".into(),
            model: model.map(str::to_owned),
            input_tokens: Some(1_000),
            cache_read_tokens: Some(200),
            cache_write_tokens: Some(0),
            output_tokens: Some(100),
            reasoning_tokens: None,
            cost: None,
            occurred_at_ms: None,
            api_calls: None,
            first_prompt_tokens: None,
            peak_prompt_tokens: None,
        }
    }

    fn estimated_usd(store: &SqliteStore) -> Option<u128> {
        let now = now_ms();
        store
            .usage_window_summary(now - 3_600_000, now + 3_600_000)
            .unwrap()
            .totals
            .estimated
            .costs
            .get("USD")
            .copied()
    }

    #[test]
    fn the_requested_model_prices_a_report_that_names_none() {
        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "requested-model");
        let mut handle = ScriptedHandle {
            events: Vec::new(),
            usage: vec![token_report(None)],
        };
        record_usage(
            &mut handle,
            &store,
            &owner,
            now_ms() - 1_000,
            Some("gpt-6-luna"),
        );
        assert_eq!(estimated_usd(&store), Some(152_000));
    }

    #[test]
    fn a_run_without_a_model_stays_unpriced_and_a_reported_model_wins() {
        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "no-model");
        let mut handle = ScriptedHandle {
            events: Vec::new(),
            usage: vec![token_report(None)],
        };
        record_usage(&mut handle, &store, &owner, now_ms() - 1_000, None);
        assert_eq!(estimated_usd(&store), None);

        let fixture = Fixture::new();
        let (store, owner) = running_owner(&fixture, "reported-wins");
        let mut handle = ScriptedHandle {
            events: Vec::new(),
            usage: vec![token_report(Some("gpt-6-sol"))],
        };
        record_usage(
            &mut handle,
            &store,
            &owner,
            now_ms() - 1_000,
            Some("gpt-6-luna"),
        );
        assert_eq!(estimated_usd(&store), Some(3_040_000));
    }

    #[test]
    fn only_codex_falls_back_to_the_requested_model() {
        let job = |agent: &str, model: Option<&str>| Job {
            images: Arc::from(Vec::new()),
            task_id: "t".into(),
            project_id: "p".into(),
            attempt_id: "a".into(),
            session_id: "s".into(),
            agent: agent.into(),
            objective: "o".into(),
            model_selection: Some(ModelSelection {
                model: model.map(str::to_owned),
                effort: None,
            }),
            permission: PermissionLevel::Restricted,
            worktree: PathBuf::from("."),
            in_place: false,
            owns_pull_request: false,
            base_commit: String::new(),
            slot: None,
            status_dir: PathBuf::new(),
            session: JobSession::New(String::new()),
            babysit: None,
            continued: Continued::default(),
            diag: orchestrator_diagnostics::Diagnostics::memory(),
            output: Default::default(),
        };
        assert_eq!(
            requested_codex_model(&job(CODEX_AGENT, Some("gpt-6-luna"))).as_deref(),
            Some("gpt-6-luna")
        );
        assert_eq!(requested_codex_model(&job(CODEX_AGENT, None)), None);
        assert_eq!(
            requested_codex_model(&job(CLAUDE_AGENT, Some("claude-opus-5-5"))),
            None
        );
    }
}

fn metric(meter: MeterId, value: f64, total: Option<f64>) -> Meter {
    let (kind, unit) = match meter {
        MeterId::Cpu | MeterId::Gpu => (MeterKind::Utilization, Unit::Percent),
        MeterId::Memory | MeterId::Disk => (MeterKind::Capacity, Unit::Bytes),
    };
    Meter {
        meter,
        state: MeterState::Ok,
        kind,
        unit,
        scope: Some("test".into()),
        value: Some(value),
        total,
        observed_at: None,
        sample_interval_ms: 0,
        reason: None,
    }
}

fn cpu_snapshot(percent: f64) -> Snapshot {
    Snapshot {
        schema_version: 1,
        sample_interval_ms: 1000,
        meters: vec![metric(MeterId::Cpu, percent, None)],
    }
}

/// A capacity meter reading `used` of `total`.
fn meter_snapshot(meter: MeterId, used: f64, total: f64) -> Snapshot {
    Snapshot {
        schema_version: 1,
        sample_interval_ms: 1000,
        meters: vec![metric(meter, used, Some(total))],
    }
}

fn admission(api: &DaemonApi) -> Value {
    api.dispatch("host.metrics", Value::Null).unwrap()["admission"].clone()
}

#[test]
fn a_start_over_the_cpu_threshold_is_deferred_with_a_reason_then_admitted_when_it_drops() {
    let fixture = Fixture::new();
    let cpu = Arc::new(AtomicU32::new(90));
    let reading = cpu.clone();
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        config.admission = AdmissionConfig {
            thresholds: Thresholds {
                max_cpu_percent: Some(50.0),
                ..Thresholds::default()
            },
            source: Some(Arc::new(move || {
                cpu_snapshot(f64::from(reading.load(Ordering::SeqCst)))
            })),
        };
    });
    let task_id = fixture.submit(&api, "admit-cpu", 0);

    wait_until("the start to be deferred", || {
        admission(&api)["decision"]["reason_code"] == "cpu_over_threshold"
    });
    let state = admission(&api);
    assert_eq!(state["enabled"], true);
    assert_eq!(state["deferred_task_ids"], json!([task_id]));
    assert_eq!(state["decision"]["admitted"], false);
    assert_eq!(state["decision"]["breaches"][0]["threshold"], 50.0);
    assert_eq!(task(&api, &task_id)["state"], "Queued");

    cpu.store(10, Ordering::SeqCst);
    wait_state(&api, &task_id, "Succeeded");
    let state = admission(&api);
    assert_eq!(state["decision"]["reason_code"], "admitted");
    assert_eq!(state["deferred_task_ids"], json!([]));
    assert!(state["deferred_decision"].is_null());
    api.shutdown();
}

/// Starts one task while `meter` reads `high` of `total` over `thresholds`, then drops the reading
/// to `low` and expects the deferred start to be admitted.
fn a_start_over_the_threshold_is_deferred_then_admitted_when_it_drops(
    meter: MeterId,
    total: f64,
    high: u32,
    low: u32,
    thresholds: Thresholds,
    reason_code: &str,
) {
    let fixture = Fixture::new();
    let used = Arc::new(AtomicU32::new(high));
    let reading = used.clone();
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        config.admission = AdmissionConfig {
            thresholds,
            source: Some(Arc::new(move || {
                meter_snapshot(meter, f64::from(reading.load(Ordering::SeqCst)), total)
            })),
        };
    });
    let task_id = fixture.submit(&api, "admit-over-threshold", 0);

    wait_until("the start to be deferred", || {
        admission(&api)["decision"]["reason_code"] == reason_code
    });
    let state = admission(&api);
    assert_eq!(state["deferred_task_ids"], json!([task_id]));
    assert_eq!(state["decision"]["breaches"][0]["threshold"], 50.0);
    assert_eq!(task(&api, &task_id)["state"], "Queued");

    used.store(low, Ordering::SeqCst);
    wait_state(&api, &task_id, "Succeeded");
    let state = admission(&api);
    assert_eq!(state["decision"]["reason_code"], "admitted");
    assert_eq!(state["deferred_task_ids"], json!([]));
    assert!(state["deferred_decision"].is_null());
    api.shutdown();
}

#[test]
fn a_start_over_the_memory_threshold_is_deferred_then_admitted_when_it_drops() {
    a_start_over_the_threshold_is_deferred_then_admitted_when_it_drops(
        MeterId::Memory,
        200.0,
        180,
        100,
        Thresholds {
            max_memory_percent: Some(50.0),
            ..Thresholds::default()
        },
        "memory_over_threshold",
    );
}

#[test]
fn a_start_over_the_disk_threshold_is_deferred_then_admitted_when_it_drops() {
    a_start_over_the_threshold_is_deferred_then_admitted_when_it_drops(
        MeterId::Disk,
        100.0,
        90,
        10,
        Thresholds {
            max_disk_percent: Some(50.0),
            ..Thresholds::default()
        },
        "disk_over_threshold",
    );
}

#[test]
fn a_pass_that_defers_one_start_and_admits_another_keeps_the_deferral_reason() {
    use crate::api::load::tests::{at, close_gate, cpu};
    let fixture = Fixture::new();
    let hold = fixture.marker("hold");
    // Both starts land in one pass: its first check breaches and its second clears. Checks after
    // that wait for `hold`, so the test reads this pass's outcome before the next pass records.
    let checks = Arc::new(AtomicU32::new(0));
    let reading = checks.clone();
    let held = hold.clone();
    let source = move || match reading.fetch_add(1, Ordering::SeqCst) {
        0 => cpu_snapshot(90.0),
        1 => cpu_snapshot(10.0),
        _ => {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !held.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            cpu_snapshot(90.0)
        }
    };
    // A closed load gate keeps both tasks Queued until both are submitted.
    let load = Arc::new(crate::api::load::LoadHandle::default());
    let shared = load.clone();
    let last = close_gate(&load);
    let api = fixture.api_with(&succeeding_agent(&fixture), move |config| {
        config.load = shared;
        config.admission = AdmissionConfig {
            thresholds: Thresholds {
                max_cpu_percent: Some(50.0),
                ..Thresholds::default()
            },
            source: Some(Arc::new(source)),
        };
    });
    let first = fixture.submit(&api, "defer-then-admit-1", 0);
    let second = fixture.submit(&api, "defer-then-admit-2", 0);
    for n in 1..=8 {
        load.record(cpu(0.0), at(last, n));
    }

    wait_until("the pass to record its outcome", || {
        admission(&api)["deferred_task_ids"] != json!([])
    });
    let state = admission(&api);
    let deferred = state["deferred_task_ids"][0].as_str().unwrap().to_owned();
    let admitted = if deferred == first { &second } else { &first };
    assert_eq!(state["deferred_task_ids"], json!([deferred]));
    assert_eq!(state["decision"]["admitted"], true);
    assert_eq!(state["deferred_decision"]["admitted"], false);
    assert_eq!(
        state["deferred_decision"]["reason_code"],
        "cpu_over_threshold"
    );
    assert_eq!(state["deferred_decision"]["breaches"][0]["threshold"], 50.0);
    assert_eq!(task(&api, &deferred)["state"], "Queued");
    wait_until("the admitted start to leave the queue", || {
        task(&api, admitted)["state"] != "Queued"
    });

    fs::write(&hold, "go").unwrap();
    wait_state(&api, admitted, "Succeeded");
    api.shutdown();
}

#[test]
fn an_unreadable_meter_never_blocks_a_start_and_is_reported_unknown() {
    let fixture = Fixture::new();
    let api = fixture.api_with(&succeeding_agent(&fixture), |config| {
        config.admission = AdmissionConfig {
            thresholds: Thresholds {
                max_memory_percent: Some(1.0),
                ..Thresholds::default()
            },
            source: Some(Arc::new(|| cpu_snapshot(99.0))),
        };
    });
    let task_id = fixture.submit(&api, "admit-unknown", 0);
    wait_state(&api, &task_id, "Succeeded");
    let state = admission(&api);
    assert_eq!(state["decision"]["reason_code"], "admitted_metric_unknown");
    assert_eq!(state["decision"]["unknown"], json!(["memory"]));
    api.shutdown();
}

#[test]
fn the_running_agent_threshold_defers_the_next_start_without_touching_running_work() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let api = fixture.api_with(&waiting_agent(&fixture, &release), |config| {
        config.admission.thresholds.max_running_agents = Some(1);
    });
    let first = fixture.submit(&api, "agents-1", 0);
    wait_state(&api, &first, "Running");
    let second = fixture.submit(&api, "agents-2", 0);

    wait_until("the second start to be deferred", || {
        admission(&api)["decision"]["reason_code"] == "running_agents_at_limit"
    });
    assert_eq!(admission(&api)["deferred_task_ids"], json!([second]));
    assert_eq!(task(&api, &first)["state"], "Running");
    assert_eq!(task(&api, &second)["state"], "Queued");

    fs::write(&release, "go").unwrap();
    wait_state(&api, &first, "Succeeded");
    wait_state(&api, &second, "Succeeded");
    api.shutdown();
}

#[test]
fn without_thresholds_admission_is_off_and_starts_are_unchanged() {
    let fixture = Fixture::new();
    let api = fixture.api(&succeeding_agent(&fixture));
    let task_id = fixture.submit(&api, "admit-off", 0);
    wait_state(&api, &task_id, "Succeeded");
    let state = admission(&api);
    assert_eq!(state["enabled"], false);
    assert_eq!(state["deferred_task_ids"], json!([]));
    assert_eq!(state["decision"]["admitted"], true);
    api.shutdown();
}

#[test]
fn a_task_for_an_in_place_project_runs_in_the_directory_without_a_worktree_or_commit() {
    let fixture = Fixture::new();
    let home = fs::canonicalize(fixture.root.path()).unwrap().join("home");
    fs::create_dir_all(&home).unwrap();
    let record = fixture.marker("argv");
    let event = r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"Wrote the notes."}}"#;
    let agent = fixture.script(
        "in-place-agent",
        &format!(
            "printf '%s\\n' \"$@\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\n\
             {THREAD_STARTED}echo produced > agent-output.txt\nprintf '%s\\n' '{event}'\n{TURN_COMPLETED}",
            record.display()
        ),
    );
    let api = fixture.api(&agent);
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: home.display().to_string(),
            root_path: home.display().to_string(),
            settings: json!({"in_place": true}),
        })
        .unwrap();
    let mut contract = launch_contract(&fixture, "codex");
    contract["project_id"] = json!(home.display().to_string());
    let task_id = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "in-place-1", "contract": contract}),
        )
        .unwrap()["contract"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    wait_state(&api, &task_id, "Succeeded");

    // The agent ran in the directory, and nothing turned it into a repository.
    assert_eq!(
        fs::read_to_string(home.join("agent-output.txt")).unwrap(),
        "produced\n"
    );
    assert!(!home.join(".git").exists());
    assert!(!fixture.data().join("worktrees").exists());
    let argv = fs::read_to_string(&record).unwrap();
    assert!(
        argv.lines().any(|arg| arg == "--skip-git-repo-check"),
        "{argv}"
    );
    let workspace = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .find(|workspace| workspace.task_id == task_id)
        .unwrap();
    assert_eq!(workspace.path, home.display().to_string());
    assert!(workspace.is_in_place());
    assert_eq!(
        (workspace.branch.as_str(), workspace.base_commit.as_str()),
        ("", "")
    );
    // Nothing to review: the last message is the record of what the task did.
    let report = store.task_report(&task_id).unwrap().expect("a report");
    assert!(report.body.contains("Wrote the notes."), "{}", report.body);
    api.shutdown();
}

#[test]
fn a_task_for_an_in_place_project_whose_directory_is_gone_fails_with_a_stable_reason() {
    let fixture = Fixture::new();
    let gone = fixture.root.path().join("gone");
    let api = fixture.api(&succeeding_agent(&fixture));
    SqliteStore::new(&fixture.data().join("store.sqlite"))
        .unwrap()
        .register_project(&Project {
            id: gone.display().to_string(),
            root_path: gone.display().to_string(),
            settings: json!({"in_place": true}),
        })
        .unwrap();
    let mut contract = launch_contract(&fixture, "codex");
    contract["project_id"] = json!(gone.display().to_string());
    let task_id = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "in-place-2", "contract": contract}),
        )
        .unwrap()["contract"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(
        failed["attempts"][0]["failure_reason"],
        HOME_DIRECTORY_MISSING
    );
    assert_eq!(failed["sessions"], json!([]));
    assert!(!gone.exists());
    api.shutdown();
}

#[test]
fn an_in_place_home_that_became_a_repository_runs_in_a_worktree() {
    let fixture = Fixture::new();
    let home = fs::canonicalize(fixture.root.path()).unwrap().join("home");
    fs::create_dir_all(&home).unwrap();
    let api = fixture.api(&succeeding_agent(&fixture));
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: home.display().to_string(),
            root_path: home.display().to_string(),
            settings: json!({"in_place": true}),
        })
        .unwrap();
    // `git init` runs after the flag was set.
    run_git(&home, &["init", "--initial-branch=main"]);
    run_git(&home, &["config", "user.name", "executor test"]);
    run_git(&home, &["config", "user.email", "executor@example.invalid"]);
    fs::write(home.join("sample.txt"), "base\n").unwrap();
    run_git(&home, &["add", "sample.txt"]);
    run_git(&home, &["commit", "-m", "initial"]);
    let mut contract = launch_contract(&fixture, "codex");
    contract["project_id"] = json!(home.display().to_string());
    let task_id = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "in-place-3", "contract": contract}),
        )
        .unwrap()["contract"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    wait_state(&api, &task_id, "Succeeded");

    assert!(!store
        .get_project(&home.display().to_string())
        .unwrap()
        .is_in_place());
    let workspace = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .find(|workspace| workspace.task_id == task_id)
        .unwrap();
    assert!(!workspace.is_in_place());
    assert!(!workspace.branch.is_empty());
    api.shutdown();
}

/// A scripted Codex worker for the status channel (DPES-1108 phase 4). A first run records its
/// argv to `first`, appends `lines` to the status file the daemon granted (`--add-dir`) and
/// exits cleanly without changing a file. A resume (`exec resume`) records its argv to
/// `resumed`, changes a file and exits cleanly. A task whose objective names `plain` skips the
/// status file and just changes a file.
fn status_agent(fixture: &Fixture, first: &Path, resumed: &Path, lines: &[&str]) -> PathBuf {
    let lines: String = lines.iter().map(|line| format!(" '{line}'")).collect();
    fixture.script(
        "status-agent",
        &format!(
            "if [ \"$2\" = resume ]; then\n\
             printf '%s\\n' \"$@\" > '{resumed}.tmp' && mv '{resumed}.tmp' '{resumed}'\n\
             echo resumed > agent-output.txt\n\
             {THREAD_STARTED}{TURN_COMPLETED}exit 0\nfi\n\
             case \"$*\" in *'objective of plain'*)\n\
             echo plain > agent-output.txt\n{THREAD_STARTED}{TURN_COMPLETED}exit 0;;\nesac\n\
             printf '%s\\n' \"$@\" > '{first}.tmp' && mv '{first}.tmp' '{first}'\n\
             dir=''\nprev=''\n\
             for arg in \"$@\"; do if [ \"$prev\" = --add-dir ] && [ -z \"$dir\" ]; then dir=\"$arg\"; fi; prev=\"$arg\"; done\n\
             {THREAD_STARTED}printf '%s\\n'{lines} >> \"$dir/status\"\n{TURN_COMPLETED}",
            first = first.display(),
            resumed = resumed.display(),
        ),
    )
}

/// The thread id `THREAD_STARTED` reports, which a Codex resume must continue.
const FIXTURE_THREAD: &str = "01a1b721-1f91-7393-ae1d-6aace8e4646a";

#[test]
fn a_worker_that_needs_a_decision_waits_at_no_cost_and_resumes_its_own_session_with_the_answer() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &[
            "working reading the schema",
            "needs-decision [key=db] SQLite or Postgres? key=abcdefghijklmnopqrstuvwxyz0123456789",
            "done claimed but it waits",
        ],
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "asks-1", 0);

    let waiting = wait_state(&api, &task_id, "Waiting");
    assert_eq!(waiting["attempts"][0]["state"], "Waiting");
    assert_eq!(waiting["sessions"][0]["state"], "Exited");
    let first_argv = fs::read_to_string(&first).unwrap();
    let status_dir = worker_status::status_dir(&fixture.data(), &task_id, 1);
    assert!(
        first_argv.contains(&status_dir.display().to_string()),
        "the brief and --add-dir name the status directory: {first_argv}"
    );
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    // Each accepted line is stored, the token-like word redacted.
    let events = store.status_events(&task_id).unwrap();
    let verbs: Vec<_> = events.iter().map(|event| event.verb.as_str()).collect();
    assert_eq!(verbs, ["working", "needs-decision", "done"]);
    let question = store.open_questions().unwrap().pop().unwrap();
    assert_eq!(question.task_id.as_deref(), Some(task_id.as_str()));
    assert_eq!(
        question.raised_by,
        orchestrator_store::QuestionRaiser::Worker
    );
    assert_eq!(question.key.as_deref(), Some("db"));
    assert!(question.question.starts_with("SQLite or Postgres?"));
    assert!(
        !question.question.contains("abcdefghijklmnop"),
        "{}",
        question.question
    );
    // A wait runs no process and holds no slot while the question is open.
    assert!(store.running_attempts().unwrap().is_empty());
    assert!(!resumed.exists());

    api.dispatch(
        "decisions.answer",
        json!({"question_id": question.id, "answer": "Postgres, please.", "idempotency_key": "a-1"}),
    )
    .unwrap();
    let done = wait_state(&api, &task_id, "Succeeded");
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    let lines: Vec<&str> = resumed_argv.lines().collect();
    assert_eq!(&lines[..3], ["exec", "resume", "--json"], "{resumed_argv}");
    // The same session, at the same level, with the user's words as the prompt.
    assert!(lines.contains(&FIXTURE_THREAD), "{resumed_argv}");
    assert!(
        lines.contains(&"sandbox_mode=\"workspace-write\""),
        "{resumed_argv}"
    );
    assert!(lines.contains(&"--ignore-user-config"), "{resumed_argv}");
    // A resumed turn emits its thinking like the first one (DPES-1106).
    assert!(
        lines.contains(&"show_raw_agent_reasoning=true"),
        "{resumed_argv}"
    );
    assert!(!lines.contains(&"--sandbox") && !lines.contains(&"--add-dir"));
    assert!(
        resumed_argv.contains("Question: SQLite or Postgres?"),
        "{resumed_argv}"
    );
    assert!(
        resumed_argv.contains("Answer: Postgres, please."),
        "{resumed_argv}"
    );
    // One attempt, two sessions, one worktree; the resumed run's change is the candidate.
    assert_eq!(done["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(done["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(done["sessions"][1]["state"], "Exited");
    let workspaces: Vec<_> = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .filter(|workspace| workspace.task_id == task_id)
        .collect();
    assert_eq!(workspaces.len(), 1);
    let output = fs::read_to_string(Path::new(&workspaces[0].path).join("agent-output.txt"));
    assert_eq!(output.unwrap(), "resumed\n");
    api.shutdown();
}

#[test]
fn a_resume_whose_staged_plugin_is_gone_fails_with_a_cannot_start_reason() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["needs-decision [key=db] SQLite or Postgres?"],
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "resume-plugin-1", 0);
    wait_state(&api, &task_id, "Waiting");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let question = store.open_questions().unwrap().pop().unwrap();
    let status_dir = worker_status::status_dir(&fixture.data(), &task_id, 1);
    fs::remove_dir_all(status_dir.join("plugin")).unwrap();

    api.dispatch(
        "decisions.answer",
        json!({"question_id": question.id, "answer": "Postgres.", "idempotency_key": "gone-1"}),
    )
    .unwrap();
    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(failed["attempts"][0]["state"], "Failed");
    let attempt = &store.attempts_for_task(&task_id).unwrap()[0];
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some(worker_environment::STAGED_PLUGIN_MISSING)
    );
    assert!(!resumed.exists(), "the resumed agent must not start");
    api.shutdown();
}

#[test]
fn a_blocked_worker_waits_through_a_restart_and_a_task_message_resumes_it() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["blocked the fixture database is down"],
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "blocked-1", 0);
    wait_state(&api, &task_id, "Waiting");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    assert_eq!(
        audit_kinds(&store, &task_id),
        json!(["TaskAdmitted", "ExecutionStarted", "WorkerBlocked"])
    );
    assert_eq!(
        wake_kinds(&store, &task_id),
        vec![orchestrator_store::WakeKind::WorkerBlocked]
    );
    assert!(store.open_questions().unwrap().is_empty());
    assert_eq!(
        store
            .task_wake_facts(&task_id)
            .unwrap()
            .unwrap()
            .wait_note
            .as_deref(),
        Some("the fixture database is down")
    );
    api.shutdown();

    // A restart is a non-event: the gate opens, the task still waits, other work runs.
    let mut diagnostics = None;
    let api = fixture.api_with(&program, |config| {
        diagnostics = Some(config.diagnostics.clone());
    });
    let other = fixture.submit(&api, "plain", 0);
    wait_state(&api, &other, "Succeeded");
    assert_eq!(task(&api, &task_id)["state"], "Waiting");
    let lines = diagnostics.unwrap().lines().join("\n");
    assert!(!lines.contains("recovery_gate_blocked"), "{lines}");
    assert!(!lines.contains("orphan_terminated"), "{lines}");

    store
        .queue_task_message(
            &task_id,
            "msg-1",
            "The database is back; run the suite again.",
            orchestrator_store::MessageAuthor::Orchestrator,
        )
        .unwrap();
    wait_state(&api, &task_id, "Succeeded");
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    assert!(
        resumed_argv.contains("Message: The database is back; run the suite again."),
        "{resumed_argv}"
    );
    assert!(resumed_argv.lines().any(|line| line == FIXTURE_THREAD));
    api.shutdown();
}

fn audit_kinds(store: &SqliteStore, task_id: &str) -> Value {
    json!(store.get(task_id).unwrap().events)
}

/// The wake kinds the wake observer would classify from `task_id`'s durable events.
fn wake_kinds(store: &SqliteStore, task_id: &str) -> Vec<orchestrator_store::WakeKind> {
    let facts = store.task_wake_facts(task_id).unwrap();
    let (mut kinds, mut cursor) = (Vec::new(), 0);
    loop {
        let page = store.stream_events_after(cursor, 500).unwrap();
        let Some(last) = page.last() else {
            return kinds;
        };
        cursor = last.sequence;
        kinds.extend(
            page.iter()
                .filter(|event| event.task_id == task_id)
                .filter_map(|event| crate::api::wake_events::classify(event, facts.as_ref()))
                .map(|candidate| candidate.kind),
        );
    }
}

#[test]
fn a_message_to_a_running_worker_resumes_it_without_reporting_it_blocked() {
    let fixture = Fixture::new();
    let resumed = fixture.marker("resumed-argv");
    let program = fixture.script(
        "busy-agent",
        &format!(
            "if [ \"$2\" = resume ]; then\n\
             printf '%s\\n' \"$@\" > '{resumed}.tmp' && mv '{resumed}.tmp' '{resumed}'\n\
             echo resumed > agent-output.txt\n\
             {THREAD_STARTED}{TURN_COMPLETED}exit 0\nfi\n\
             dir=''\nprev=''\n\
             for arg in \"$@\"; do if [ \"$prev\" = --add-dir ] && [ -z \"$dir\" ]; then dir=\"$arg\"; fi; prev=\"$arg\"; done\n\
             printf 'working reading the code\\n' >> \"$dir/status\"\n\
             {THREAD_STARTED}sleep 30\n{TURN_COMPLETED}",
            resumed = resumed.display(),
        ),
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "busy-1", 0);
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    wait_until("worker takes turn commands", || {
        api.executor().unwrap().accepts_turn_command(&task_id)
    });

    // As `task.message` delivers to a running task: queue the text, then steer the turn.
    store
        .queue_task_message(
            &task_id,
            "msg-1",
            "Also check the logs.",
            orchestrator_store::MessageAuthor::Orchestrator,
        )
        .unwrap();
    api.executor()
        .unwrap()
        .steer_task(&task_id, "Also check the logs.".to_owned())
        .unwrap();

    wait_state(&api, &task_id, "Succeeded");
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    assert!(
        resumed_argv.contains("Message: Also check the logs."),
        "{resumed_argv}"
    );
    assert_eq!(
        wake_kinds(&store, &task_id),
        vec![orchestrator_store::WakeKind::CandidateReady]
    );
    assert_eq!(
        audit_kinds(&store, &task_id),
        json!([
            "TaskAdmitted",
            "ExecutionStarted",
            "ExecutionParked",
            "ExecutionResumed",
            "CandidateRecorded",
            "VerificationNotRun"
        ])
    );
    api.shutdown();
}

#[test]
fn a_user_message_resumes_a_waiting_task_under_the_users_heading() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["blocked the fixture database is down"],
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "user-message-1", 0);
    wait_state(&api, &task_id, "Waiting");
    api.dispatch(
        "tasks.message",
        json!({"task_id": task_id, "text": "Use the scratch database.", "idempotency_key": "reply-1"}),
    )
    .unwrap();
    wait_state(&api, &task_id, "Succeeded");
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    assert!(
        resumed_argv.contains("## The user's message\n"),
        "{resumed_argv}"
    );
    assert!(
        resumed_argv.contains("Message: Use the scratch database."),
        "{resumed_argv}"
    );
    assert!(
        !resumed_argv.contains("MCAO's orchestrator"),
        "{resumed_argv}"
    );
    assert!(resumed_argv.lines().any(|line| line == FIXTURE_THREAD));
    api.shutdown();
}

#[test]
fn a_user_message_to_a_finished_task_resumes_its_session_under_a_new_attempt() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["blocked the fixture database is down"],
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "follow-up-1", 0);
    wait_state(&api, &task_id, "Waiting");
    api.dispatch(
        "tasks.message",
        json!({"task_id": task_id, "text": "Use the scratch database.", "idempotency_key": "reply-1"}),
    )
    .unwrap();
    wait_state(&api, &task_id, "Succeeded");
    fs::remove_file(&resumed).unwrap();

    api.dispatch(
        "tasks.message",
        json!({"task_id": task_id, "text": "Now add a test for it.", "idempotency_key": "reply-2"}),
    )
    .unwrap();
    let again = wait_state(&api, &task_id, "Succeeded");
    assert_eq!(again["attempts"].as_array().unwrap().len(), 2, "{again}");
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    assert!(
        resumed_argv.contains("You finished this task earlier"),
        "{resumed_argv}"
    );
    assert!(
        resumed_argv.contains("Message: Now add a test for it."),
        "{resumed_argv}"
    );
    assert!(!resumed_argv.contains("scratch database"), "{resumed_argv}");
    // The same agent thread continues, and the status file stays the first attempt's.
    assert!(resumed_argv.lines().any(|line| line == FIXTURE_THREAD));
    assert!(
        resumed_argv.contains(
            &worker_status::status_dir(&fixture.data(), &task_id, 1)
                .display()
                .to_string()
        ),
        "{resumed_argv}"
    );
    api.shutdown();
}

#[test]
fn a_message_to_an_archived_task_continues_it_in_a_new_slot_on_the_same_branch() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["blocked the fixture database is down"],
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "archived-follow-up", 0);
    wait_state(&api, &task_id, "Waiting");
    api.dispatch(
        "tasks.message",
        json!({"task_id": task_id, "text": "Use the scratch database.", "idempotency_key": "reply-1"}),
    )
    .unwrap();
    wait_state(&api, &task_id, "Succeeded");
    fs::remove_file(&resumed).unwrap();
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let before = store.workspaces_for_task(&task_id).unwrap();
    assert_eq!(before.len(), 1);
    // Archiving returns the slot to the pool.
    api.dispatch(
        "tasks.discard",
        json!({"task_id": task_id, "idempotency_key": "discard-1"}),
    )
    .unwrap();
    api.dispatch(
        "tasks.archive",
        json!({"task_ids": [task_id], "idempotency_key": "archive-1"}),
    )
    .unwrap();

    api.dispatch(
        "tasks.message",
        json!({"task_id": task_id, "text": "One more thing.", "idempotency_key": "reply-2"}),
    )
    .unwrap();
    wait_state(&api, &task_id, "Succeeded");
    let workspaces = store.workspaces_for_task(&task_id).unwrap();
    assert_eq!(workspaces.len(), 2, "{workspaces:?}");
    assert_eq!(workspaces[1].branch, before[0].branch);
    assert_eq!(workspaces[1].base_commit, before[0].base_commit);
    assert!(Path::new(&workspaces[1].path).is_dir());
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    assert!(
        resumed_argv.contains("Message: One more thing."),
        "{resumed_argv}"
    );
    assert!(resumed_argv.lines().any(|line| line == FIXTURE_THREAD));
    // Messaging unarchived it.
    assert!(!store.archived_task_ids().unwrap().contains(&task_id));
    api.shutdown();
}

#[test]
fn a_message_sent_before_a_task_starts_goes_with_its_first_instructions() {
    let fixture = Fixture::new();
    let (hold, argv) = (fixture.marker("release"), fixture.marker("late-argv"));
    // The first task waits for `release`, so the second stays unstarted behind its dependency.
    let program = fixture.script(
        "early-agent",
        &format!(
            "case \"$*\" in *'objective of late'*)\n\
             printf '%s\\n' \"$@\" > '{argv}.tmp' && mv '{argv}.tmp' '{argv}';; \
             *) while [ ! -e '{hold}' ]; do sleep 0.1; done;;\nesac\n\
             echo done > agent-output.txt\n{THREAD_STARTED}{TURN_COMPLETED}",
            argv = argv.display(),
            hold = hold.display()
        ),
    );
    let api = fixture.api(&program);
    let first = fixture.submit(&api, "early-first", 0);
    let late = fixture.submit_full(&api, "late", "codex", 0, &[first.as_str()]);
    assert_ne!(task(&api, &late)["state"], "Running");
    api.dispatch(
        "tasks.message",
        json!({"task_id": late, "text": "Prefer the scratch database.", "idempotency_key": "early-1"}),
    )
    .unwrap();
    fs::write(&hold, "").unwrap();
    wait_state(&api, &late, "Succeeded");
    let launched = fs::read_to_string(&argv).unwrap();
    assert!(
        launched.contains(
            "## The user also wrote, before you started\nMessage: Prefer the scratch database."
        ),
        "{launched}"
    );
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    assert!(store.pending_replies(&late).unwrap().is_empty());
    api.shutdown();
}

#[test]
fn a_long_first_brief_delivers_queued_messages_and_answers_in_order() {
    let fixture = Fixture::new();
    let argv = fixture.marker("ordered-argv");
    let program = recording_brief_agent(&fixture, &argv);
    let task_id = "ordered-launch-replies";
    let mut contract = queued_contract(&fixture, task_id);
    contract.kind = TaskKind::Investigate;
    contract.autonomy = AutonomyPolicy::ReadOnly;
    contract.objective = "x".repeat(30_000);
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    fixture.register(&store);
    admit(&store, &fixture, &contract);
    store
        .queue_task_message(
            task_id,
            "early-note",
            "Use Postgres.",
            orchestrator_store::MessageAuthor::User,
        )
        .unwrap();
    store
        .raise_question(
            "db-choice",
            task_id,
            "Which database?",
            &[],
            None,
            orchestrator_store::QuestionRaiser::Orchestrator,
        )
        .unwrap();
    store.answer_question("db-choice", "Use SQLite.").unwrap();
    store
        .queue_task_message(
            task_id,
            "later-note",
            "Keep the schema unchanged.",
            orchestrator_store::MessageAuthor::User,
        )
        .unwrap();

    let api = fixture.api(&program);
    wait_state(&api, task_id, "Succeeded");
    let prompt = fs::read_to_string(&argv).unwrap();
    assert!(prompt.contains(&contract.objective));
    let before = prompt.find("Message: Use Postgres.").unwrap();
    let answer = prompt
        .find("## The user's answer\nQuestion: Which database?\nAnswer: Use SQLite.")
        .unwrap();
    let after = prompt.find("Message: Keep the schema unchanged.").unwrap();
    assert!(before < answer && answer < after);
    api.shutdown();
}

#[test]
fn a_waiting_task_is_cancelled_without_an_owner() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(&fixture, &first, &resumed, &["blocked no access"]);
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "cancel-wait", 0);
    wait_state(&api, &task_id, "Waiting");
    api.dispatch(
        "tasks.cancel",
        json!({"task_id": task_id, "idempotency_key": "cancel-1"}),
    )
    .unwrap();
    let cancelled = task(&api, &task_id);
    assert_eq!(cancelled["state"], "Cancelled");
    assert_eq!(cancelled["attempts"][0]["state"], "Cancelled");
    assert!(!resumed.exists());
    api.shutdown();
}

#[test]
fn codex_at_auto_resumes_the_same_session_with_the_answer_and_auto_permissions() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["needs-decision Which schema?"],
    );
    let api = fixture.api(&program);
    let mut contract = launch_contract(&fixture, "codex");
    contract["permission"] = json!("auto");
    let submitted = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "auto-asks", "contract": contract}),
        )
        .unwrap();
    let task_id = submitted["contract"]["id"].as_str().unwrap().to_owned();
    wait_state(&api, &task_id, "Waiting");
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let question = store.open_questions().unwrap().pop().unwrap();
    assert_eq!(question.question, "Which schema?");
    api.dispatch(
        "decisions.answer",
        json!({"question_id": question.id, "answer": "Use SQLite.", "idempotency_key": "auto-answer"}),
    )
    .unwrap();
    let done = wait_state(&api, &task_id, "Succeeded");
    assert_eq!(done["attempts"].as_array().unwrap().len(), 1);
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    let args: Vec<_> = resumed_argv.lines().collect();
    assert_eq!(&args[..3], ["exec", "resume", "--json"], "{resumed_argv}");
    for expected in [
        FIXTURE_THREAD,
        "--ignore-user-config",
        "sandbox_mode=\"workspace-write\"",
        "approval_policy=\"on-request\"",
        "approvals_reviewer=\"auto_review\"",
        "sandbox_workspace_write.network_access=true",
        "Answer: Use SQLite.",
    ] {
        assert!(args.contains(&expected), "{expected}: {resumed_argv}");
    }
    assert!(!args.contains(&"--approve-for-me"), "{resumed_argv}");
    api.shutdown();
}

#[test]
fn a_failed_report_fails_the_attempt_and_a_done_claim_does_not_make_a_candidate() {
    let fixture = Fixture::new();
    let reporter = fixture.script(
        "failing-reporter",
        &format!(
            "dir=''\nprev=''\n\
             for arg in \"$@\"; do if [ \"$prev\" = --add-dir ] && [ -z \"$dir\" ]; then dir=\"$arg\"; fi; prev=\"$arg\"; done\n\
             case \"$*\" in *'objective of claims'*)\n\
             printf 'done all finished\\n' >> \"$dir/status\";;\n\
             *) echo partial > agent-output.txt\n\
             printf 'failed the build tool is missing\\n' >> \"$dir/status\";;\nesac\n\
             {THREAD_STARTED}{TURN_COMPLETED}"
        ),
    );
    let api = fixture.api(&reporter);
    let failing = fixture.submit(&api, "fails", 0);
    let failed = wait_state(&api, &failing, "Failed");
    assert_eq!(
        failed["attempts"][0]["failure_reason"],
        "The agent reported that it failed: the build tool is missing."
    );
    // `done` is only a claim: an Implement task that changed nothing still fails.
    let claims = fixture.submit(&api, "claims", 0);
    let claimed = wait_state(&api, &claims, "Failed");
    assert!(claimed["attempts"][0]["failure_reason"]
        .as_str()
        .unwrap()
        .starts_with("The agent exited without changing any files."));
    api.shutdown();
}

#[test]
fn a_worker_that_stops_with_checklist_items_left_is_resumed_in_its_own_session() {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["working 1/3 first batch", "failed the rest is left"],
    );
    let api = fixture.api(&program);
    let task_id = fixture.submit_restricted(&api, "continues", 0);

    let done = wait_state(&api, &task_id, "Succeeded");
    assert_eq!(done["attempts"].as_array().unwrap().len(), 1);
    let sessions: Vec<_> = done["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["state"].as_str().unwrap())
        .collect();
    assert_eq!(sessions, ["Exited", "Exited"]);
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    assert!(resumed_argv.contains(FIXTURE_THREAD), "{resumed_argv}");
    assert!(
        resumed_argv.contains("You ended your turn with 2 of the 3 items on your list unchecked."),
        "{resumed_argv}"
    );
    api.shutdown();
}

#[test]
fn a_continued_worker_that_checks_nothing_more_is_settled_as_it_reported() {
    let fixture = Fixture::new();
    let stuck = fixture.script(
        "stuck-reporter",
        &format!(
            "dir=''\nprev=''\n\
             for arg in \"$@\"; do if [ \"$prev\" = --add-dir ] && [ -z \"$dir\" ]; then dir=\"$arg\"; fi; prev=\"$arg\"; done\n\
             if [ -n \"$dir\" ]; then printf '%s' \"$dir\" > '{remembered}'; else dir=$(cat '{remembered}'); fi\n\
             {THREAD_STARTED}printf 'working 1/3 stuck\\nfailed nothing moves\\n' >> \"$dir/status\"\n{TURN_COMPLETED}",
            remembered = fixture.marker("status-dir").display(),
        ),
    );
    let api = fixture.api(&stuck);
    let task_id = fixture.submit_restricted(&api, "stuck", 0);

    let failed = wait_state(&api, &task_id, "Failed");
    assert_eq!(
        failed["attempts"][0]["failure_reason"],
        "The agent reported that it failed: nothing moves."
    );
    assert_eq!(failed["sessions"].as_array().unwrap().len(), 2);
    api.shutdown();
}

#[path = "api_models_tests.rs"]
mod model_selection;

#[test]
fn task_thinking_is_stored_and_served_by_sessions_thinking_not_the_output() {
    let fixture = Fixture::new();
    let agent = fixture.script(
        "thinking-agent",
        &format!(
            "{THREAD_STARTED}printf '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"r\",\"type\":\"reasoning\",\"text\":\"weighing options\"}}}}\\n'\n{}echo produced > agent-output.txt\n{TURN_COMPLETED}",
            message_line("done"),
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "think-1", 0);
    wait_state(&api, &task_id, "Succeeded");
    let session_id = format!("{task_id}-session-1");
    let page = api
        .dispatch("sessions.thinking", json!({"session_id": session_id}))
        .unwrap();
    assert_eq!(page["chunks"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["chunks"][0]["body"], "weighing options");
    assert_eq!(page["truncated"], false);
    let cursor = page["next_cursor"].clone();
    let after = api
        .dispatch(
            "sessions.thinking",
            json!({"session_id": session_id, "after": cursor}),
        )
        .unwrap();
    assert_eq!(after["chunks"], json!([]));
    assert!(
        !tail_texts(&output_tail(&api, &task_id, json!({})).unwrap())
            .iter()
            .any(|line| line.contains("weighing"))
    );
}

#[test]
fn task_tool_calls_are_stored_redacted_and_served_with_a_live_snapshot_by_sessions_activity() {
    const START: &str = r#"printf '{"type":"item.started","item":{"id":"ID","type":"command_execution","command":"COMMAND","aggregated_output":"","exit_code":null,"status":"in_progress"}}\n'
"#;
    const END: &str = r#"printf '{"type":"item.completed","item":{"id":"ID","type":"command_execution","command":"COMMAND","aggregated_output":"OUTPUT","exit_code":0,"status":"completed"}}\n'
"#;
    let step = |template: &str, id: &str, command: &str, output: &str| {
        template
            .replace("ID", id)
            .replace("COMMAND", command)
            .replace("OUTPUT", output)
    };
    let fixture = Fixture::new();
    let release = fixture.marker("release-agent");
    // Built at run time so the source holds no credential-shaped literal for the secret scanner.
    let password = ["hunter2", "planted"].join("-");
    let token = ["ghp_PLANTED", "0123456789abcdefghij"].concat();
    let secret_command = format!("deploy {token} password={password}");
    let secret_output = format!("ok password={password}");
    let agent = fixture.script(
        "tool-agent",
        &format!(
            "{THREAD_STARTED}printf '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"r\",\"type\":\"reasoning\",\"text\":\"planning\"}}}}\\n'\n{}{}{}while [ ! -e '{}' ]; do sleep 0.05; done\n{}echo produced > agent-output.txt\n{}{TURN_COMPLETED}",
            step(START, "c1", "ls src", ""),
            step(END, "c1", "ls src", "main.rs"),
            step(START, "c2", &secret_command, ""),
            release.display(),
            step(END, "c2", &secret_command, &secret_output),
            message_line("done"),
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "tools-1", 0);
    let session_id = format!("{task_id}-session-1");
    let activity = |after: u64| {
        api.dispatch(
            "sessions.activity",
            json!({"session_id": session_id, "after": after}),
        )
        .unwrap()
    };
    let kinds = |page: &Value| -> Vec<String> {
        page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["kind"].as_str().unwrap().to_owned())
            .collect()
    };
    wait_until("the second tool to be running", || {
        let page = activity(0);
        kinds(&page).len() == 4 && page["live"]["phase"] == "tool"
    });
    let running = activity(0);
    assert_eq!(
        kinds(&running),
        ["thinking", "tool_started", "tool_finished", "tool_started"]
    );
    assert_eq!(running["live"]["tool"]["id"], "c2");
    assert_eq!(running["live"]["tool"]["name"], "shell");
    assert!(!running.to_string().contains("PLANTED") && !running.to_string().contains("hunter2"));
    // The older thinking-only read still serves thinking rows only.
    let thinking = api
        .dispatch("sessions.thinking", json!({"session_id": session_id}))
        .unwrap();
    assert_eq!(
        thinking["chunks"].as_array().unwrap().len(),
        1,
        "{thinking}"
    );

    // A cursor read returns only what is newer.
    let cursor = running["entries"][2]["sequence"].clone();
    let newer = activity(cursor.as_u64().unwrap());
    assert_eq!(kinds(&newer), ["tool_started"]);

    fs::write(&release, "go").unwrap();
    wait_state(&api, &task_id, "Succeeded");
    let done = activity(0);
    assert_eq!(
        kinds(&done),
        [
            "thinking",
            "tool_started",
            "tool_finished",
            "tool_started",
            "tool_finished"
        ]
    );
    assert!(done["live"].is_null(), "{done}");
    assert!(!done.to_string().contains("PLANTED") && !done.to_string().contains("hunter2"));
    api.shutdown();
}

/// Operator steers reach the agent handle only through the monitor that owns it (DPES-1095).
mod steer_paths {
    use super::*;
    use crate::steer::{SteerError, SteerRoutes};
    use orchestrator_agents::SteerDisposition;
    use std::future::{pending, ready, Future};
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::thread;

    const ANSWER_WAIT: Duration = Duration::from_secs(5);
    const SESSION: &str = "steer-session";
    const WRITER: u64 = 1;

    /// A Pi-like handle: it never emits an event, so the monitor ends only when the task is
    /// cancelled, and it answers each steer with the next scripted result.
    struct SteerHandle {
        answers: Vec<orchestrator_agents::Result<SteerDisposition>>,
        delivered: Arc<Mutex<Vec<String>>>,
        supports: bool,
    }

    impl AgentHandle for SteerHandle {
        fn pid(&self) -> u32 {
            0
        }
        fn run_marker(&self) -> Option<orchestrator_runtime::process_tree::RunMarker> {
            None
        }
        fn try_exited(&self) -> std::io::Result<bool> {
            Ok(false)
        }
        fn next_event<'a, 'b>(
            &'a mut self,
        ) -> Pin<
            Box<dyn Future<Output = orchestrator_agents::Result<Option<AgentEvent>>> + Send + 'b>,
        >
        where
            'a: 'b,
            Self: 'b,
        {
            Box::pin(pending())
        }
        fn cancel<'a, 'b>(
            &'a mut self,
        ) -> Pin<Box<dyn Future<Output = orchestrator_agents::Result<()>> + Send + 'b>>
        where
            'a: 'b,
            Self: 'b,
        {
            Box::pin(ready(Ok(())))
        }
        fn wait<'a, 'b>(
            &'a mut self,
        ) -> Pin<Box<dyn Future<Output = orchestrator_agents::Result<AgentExit>> + Send + 'b>>
        where
            'a: 'b,
            Self: 'b,
        {
            Box::pin(ready(Ok(AgentExit::Cancelled {
                code: None,
                last_message: None,
            })))
        }
        fn accepts_steer(&self) -> bool {
            self.supports
        }
        fn steer<'a, 'b, 'c>(
            &'a mut self,
            message: &'b str,
        ) -> Pin<Box<dyn Future<Output = orchestrator_agents::Result<SteerDisposition>> + Send + 'c>>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            if !self.supports {
                return Box::pin(ready(Err(AgentError::SteerUnsupported)));
            }
            self.delivered.lock().unwrap().push(message.to_owned());
            let answer = self.answers.remove(0);
            Box::pin(ready(answer))
        }
    }

    /// A monitor running on its own thread over `handle`, with the route a session gets.
    struct Running {
        routes: Arc<SteerRoutes>,
        store: Arc<SqliteStore>,
        task_id: String,
        monitor: thread::JoinHandle<Result<MonitorOutcome, String>>,
        _fixture: Fixture,
    }

    fn start(task_id: &str, handle: SteerHandle) -> Running {
        let fixture = Fixture::new();
        let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
        fixture.register(&store);
        // No worktree: the monitor never reads one, and leasing one needs the treehouse sidecar.
        let contract = queued_contract(&fixture, task_id);
        let assignment = crate::base_resolver::test_assignment(&contract);
        store.create(&contract, &assignment).unwrap();
        store.transition(task_id, TaskEvent::Admit).unwrap();
        let attempt_id = format!("{task_id}-attempt-1");
        let session_id = format!("{task_id}-session-1");
        store
            .add_attempt(
                task_id,
                &Attempt {
                    id: attempt_id.clone(),
                    task_id: task_id.into(),
                    attempt_number: 1,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .unwrap();
        store
            .transition(task_id, TaskEvent::ExecutionStarted)
            .unwrap();
        store
            .update_attempt_state(task_id, &attempt_id, AttemptState::Running)
            .unwrap();
        store
            .add_session(
                task_id,
                &Session {
                    id: session_id.clone(),
                    attempt_id: attempt_id.clone(),
                    adapter: "pi".into(),
                    state: SessionState::Spawning,
                },
            )
            .unwrap();
        store
            .update_session_state(task_id, &session_id, SessionState::Running)
            .unwrap();
        let owner = CancellationOwner::new(
            task_id.into(),
            attempt_id,
            session_id,
            uuid::Uuid::new_v4().simple().to_string(),
        )
        .unwrap();
        store.register_cancellation_owner(&owner).unwrap();
        let routes = Arc::new(SteerRoutes::default());
        let inbox = routes.register(SESSION, "pi", handle.accepts_steer());
        if handle.supports {
            assert_eq!(routes.attach(SESSION, WRITER), Ok(true));
        }
        let store = Arc::new(store);
        let monitor = {
            let store = store.clone();
            let task_id = task_id.to_owned();
            thread::spawn(move || {
                let job = Job {
                    images: Arc::from(Vec::new()),
                    task_id: owner.task_id.clone(),
                    project_id: String::new(),
                    attempt_id: owner.attempt_id.clone(),
                    session_id: owner.session_id.clone(),
                    agent: "pi".into(),
                    objective: task_id,
                    model_selection: None,
                    permission: Default::default(),
                    worktree: PathBuf::new(),
                    in_place: false,
                    owns_pull_request: false,
                    base_commit: String::new(),
                    slot: None,
                    status_dir: PathBuf::new(),
                    session: JobSession::New(String::new()),
                    babysit: None,
                    continued: Continued::default(),
                    diag: orchestrator_diagnostics::Diagnostics::memory(),
                    output: Default::default(),
                };
                tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap()
                    .block_on(monitor_agent_with(
                        Box::new(handle),
                        &store,
                        &owner,
                        &job,
                        None,
                        None,
                        Some(inbox),
                        None,
                    ))
            })
        };
        Running {
            routes,
            store,
            task_id: task_id.to_owned(),
            monitor,
            _fixture: fixture,
        }
    }

    impl Running {
        fn steer(&self, message: &str) -> Result<SteerDisposition, SteerError> {
            self.routes
                .steer(SESSION, WRITER, message.to_owned(), ANSWER_WAIT)
        }

        /// Cancels the task, which is the only way this monitor ends.
        fn finish(self) -> MonitorOutcome {
            self.store
                .request_cancellation_for_task(&self.task_id)
                .unwrap();
            self.monitor.join().unwrap().unwrap()
        }
    }

    fn handle(answers: Vec<orchestrator_agents::Result<SteerDisposition>>) -> SteerHandle {
        SteerHandle {
            answers,
            delivered: Arc::default(),
            supports: true,
        }
    }

    #[test]
    fn the_monitor_hands_the_operator_message_to_the_agent_and_returns_its_disposition() {
        let steering = handle(vec![
            Ok(SteerDisposition::Queued),
            Ok(SteerDisposition::Handled),
        ]);
        let delivered = steering.delivered.clone();
        let running = start("steer-ok", steering);
        assert_eq!(running.steer("go left"), Ok(SteerDisposition::Queued));
        assert_eq!(running.steer("then right"), Ok(SteerDisposition::Handled));
        assert_eq!(*delivered.lock().unwrap(), ["go left", "then right"]);
        let outcome = running.finish();
        assert!(outcome.cancellation_succeeded);
    }

    #[test]
    fn an_agent_refusal_reaches_the_operator_bounded_and_never_as_delivered() {
        let long = format!("rejected\u{7}{}", "x".repeat(500));
        let running = start(
            "steer-refused",
            handle(vec![Err(AgentError::SteerRefused(long))]),
        );
        let Err(SteerError::Refused(reason)) = running.steer("go left") else {
            panic!("a refused steer must be an error");
        };
        assert!(reason.starts_with("rejected?"), "control bytes are masked");
        assert_eq!(reason.chars().count(), 200);
        running.finish();
    }

    #[test]
    fn an_agent_failure_that_is_not_a_refusal_is_unconfirmed() {
        let running = start(
            "steer-broken",
            handle(vec![Err(AgentError::Protocol("pipe closed".into()))]),
        );
        assert_eq!(running.steer("go left"), Err(SteerError::Unconfirmed));
        running.finish();
    }

    #[test]
    fn a_handle_that_takes_no_steer_is_refused_before_anything_reaches_it() {
        let steering = SteerHandle {
            answers: Vec::new(),
            delivered: Arc::default(),
            supports: false,
        };
        let delivered = steering.delivered.clone();
        let running = start("steer-unsupported", steering);
        assert_eq!(
            running.routes.attach(SESSION, WRITER),
            Err(SteerError::NotAccepted("pi".into()))
        );
        assert_eq!(
            running.steer("go left"),
            Err(SteerError::NotAccepted("pi".into()))
        );
        assert!(delivered.lock().unwrap().is_empty());
        running.finish();
    }

    #[test]
    fn a_steer_waiting_when_the_task_is_cancelled_is_never_reported_delivered() {
        let steering = handle(vec![Ok(SteerDisposition::Handled)]);
        let delivered = steering.delivered.clone();
        let running = start("steer-cancelled", steering);
        // Cancellation is read before steers, so the monitor cancels and returns first.
        running
            .store
            .request_cancellation_for_task(&running.task_id)
            .unwrap();
        let result = running.steer("too late");
        let outcome = running.monitor.join().unwrap().unwrap();
        assert!(outcome.cancellation_succeeded);
        assert!(delivered.lock().unwrap().is_empty());
        assert!(
            matches!(
                result,
                Err(SteerError::Unconfirmed | SteerError::NotRunning)
            ),
            "got {result:?}"
        );
    }
}

#[test]
fn tasks_interrupt_moves_running_task_to_waiting_preserving_session() {
    let fixture = Fixture::new();
    let agent = fixture.script(
        "interrupt-agent",
        &format!("{THREAD_STARTED}sleep 30\n{TURN_COMPLETED}"),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit_restricted(&api, "interrupt-1", 0);
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    wait_state(&api, &task_id, "Running");
    wait_until("agent session id recorded", || {
        store.continuable_session(&task_id).ok().flatten().is_some()
    });

    let interrupted = api
        .dispatch(
            "tasks.interrupt",
            json!({"task_id": task_id, "idempotency_key": "task-int-1"}),
        )
        .unwrap();
    assert_eq!(interrupted["task_id"], task_id);
    assert_eq!(interrupted["interrupted"], true);

    wait_state(&api, &task_id, "Waiting");
    let task = store.get(&task_id).unwrap();
    assert_eq!(task.state, TaskState::Waiting);
    assert!(store
        .resume_target(&task_id)
        .unwrap()
        .and_then(|target| target.agent_session_id)
        .is_some());
    api.shutdown();
}

#[test]
fn tasks_steer_queues_message_and_interrupts_running_task_to_resume() {
    let fixture = Fixture::new();
    let release = fixture.marker("report-session");
    let agent = fixture.script(
        "steer-agent",
        &format!(
            "if [ \"$2\" != resume ]; then\n\
             prev=''\n\
             for arg in \"$@\"; do if [ \"$prev\" = --add-dir ]; then printf 'working Starting\\n' >> \"$arg/status\"; break; fi; prev=\"$arg\"; done\n\
             while [ ! -e '{release}' ]; do sleep 0.05; done\n\
             {THREAD_STARTED}sleep 30\n\
             else\n{THREAD_STARTED}echo steered > agent-output.txt\n{message}{TURN_COMPLETED}\nfi",
            release = release.display(),
            message = message_line("resumed after steer"),
        ),
    );
    let api = fixture.api(&agent);
    let mut contract = launch_contract(&fixture, "codex");
    contract["permission"] = json!("auto");
    let submitted = api
        .dispatch(
            "tasks.submit",
            json!({"idempotency_key": "steer-1", "contract": contract}),
        )
        .unwrap();
    let task_id = submitted["contract"]["id"].as_str().unwrap().to_owned();
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    wait_until(
        "daemon read the live worker's status before it reported a session ID",
        || store.status_events(&task_id).is_ok_and(|events| !events.is_empty()),
    );
    for method in ["tasks.steer", "tasks.recover"] {
        let result = api.dispatch(
            method,
            json!({"task_id": task_id, "text": "too early", "idempotency_key": method}),
        );
        assert_eq!(result, Err(RpcError::Conflict), "{method}");
    }
    assert_eq!(task(&api, &task_id)["state"], "Running");
    assert!(store.pending_replies(&task_id).unwrap().is_empty());
    fs::write(release, "").unwrap();
    wait_until("worker is ready to resume", || {
        api.executor().unwrap().accepts_turn_command(&task_id)
    });

    let steered = api
        .dispatch(
            "tasks.steer",
            json!({
                "task_id": task_id,
                "text": "switch approach now",
                "idempotency_key": "task-steer-1"
            }),
        )
        .unwrap();
    assert_eq!(steered["task_id"], task_id);
    assert_eq!(steered["steered"], true);

    wait_state(&api, &task_id, "Succeeded");
    let task = store.get(&task_id).unwrap();
    assert!(task.sessions.len() >= 2);
    api.shutdown();
}

#[test]
fn a_retry_launches_from_the_base_the_task_was_admitted_on() {
    let fixture = Fixture::new();
    let first_ran = fixture.marker("first-ran");
    let agent = fixture.script(
        "flaky-agent",
        &format!(
            "{THREAD_STARTED}if [ -f '{0}' ]; then echo produced > agent-output.txt; {TURN_COMPLETED} exit 0; fi\ntouch '{0}'\nexit 3\n",
            first_ran.display()
        ),
    );
    let api = fixture.api(&agent);
    let task_id = fixture.submit(&api, "pinned-base-1", 1);
    let admitted = wait_state(&api, &task_id, "Failed")["assignment"].clone();
    let admitted_base = admitted["base_commit"].as_str().unwrap().to_owned();

    fs::write(fixture.repo.join("moved-on.txt"), "later\n").unwrap();
    run_git(&fixture.repo, &["add", "moved-on.txt"]);
    run_git(&fixture.repo, &["commit", "-q", "-m", "moved on"]);

    api.dispatch(
        "tasks.retry",
        json!({"task_id": task_id, "idempotency_key": "retry-pinned-1"}),
    )
    .unwrap();
    assert_eq!(
        wait_state(&api, &task_id, "Succeeded")["assignment"],
        admitted
    );

    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let bases: Vec<String> = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .filter(|workspace| workspace.task_id == task_id)
        .map(|workspace| workspace.base_commit)
        .collect();
    assert_eq!(bases.len(), 2);
    assert!(bases.iter().all(|base| *base == admitted_base));
    api.shutdown();
}

#[test]
fn the_recovery_gate_journals_its_open_state_once_while_it_holds() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let config = fixture.config(&data, &succeeding_agent(&fixture));
    let diag = config.diagnostics.clone();
    let executor = Executor::start(store.clone(), config).unwrap();
    wait_until("the gate to open and be journaled", || {
        !events(&diag, "recovery_gate_open").is_empty()
            && !store.process_audit_rows().unwrap().is_empty()
    });
    // Several passes run at the test poll interval; none may journal the state again.
    thread::sleep(Duration::from_millis(1_200));
    let rows = store.process_audit_rows().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, "daemon.health");
    let payload: Value = serde_json::from_str(&rows[0].payload).unwrap();
    assert_eq!(payload, json!({"state": "open", "reason": "changed"}));
    executor.shutdown();
}

/// A loopback origin that counts the connections a cloud call makes. Nothing is ever served.
fn counting_origin() -> (String, std::net::TcpListener) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    (
        format!("http://{}", listener.local_addr().unwrap()),
        listener,
    )
}

fn assert_no_cloud_call(listener: &std::net::TcpListener) {
    let accepted = listener.accept();
    assert!(
        matches!(&accepted, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "a cloud call reached the origin"
    );
}

/// Sets `fixture`'s project grant for cloud execution, as `projects.set_defaults` does.
fn set_cloud_grant(store: &SqliteStore, fixture: &Fixture, granted: bool) {
    store
        .set_project_defaults(&orchestrator_store::ProjectDefaultsRow {
            project_id: fixture.project_id(),
            mode: "direct-pr".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: granted,
        })
        .unwrap();
}

/// A `pi` contract on `fixture`'s repository that runs in the cloud.
fn cloud_contract(fixture: &Fixture, id: &str) -> orchestrator_core::contract::TaskContract {
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, ExecutionTarget, ModelSelection, TaskContract, TaskKind,
        VerificationPolicy,
    };
    TaskContract {
        cloud_overflow: None,
        id: id.to_owned(),
        project_id: fixture.project_id(),
        parent_id: None,
        objective: "Add a unit test.".to_owned(),
        kind: TaskKind::Implement,
        agent: "pi".to_owned(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: Some(ModelSelection {
            model: Some("gemini-3.8-flash".to_owned()),
            effort: Some("low".to_owned()),
        }),
        permission: orchestrator_core::permission::PermissionLevel::Restricted,
        work_item: None,
        execution_target: Some(ExecutionTarget::Cloud),
        title: None,
    }
}

/// The executor config of `fixture` with a cloud origin that counts calls and run settings set.
fn cloud_config(fixture: &Fixture, data: &Path, origin: String) -> ExecutorConfig {
    let program = succeeding_agent(fixture);
    let mut config = fixture.config(data, &program);
    config.cloud = CloudConfig {
        origin: Some(origin),
        invoker: Some("invoker@project.iam.gserviceaccount.com".to_owned()),
        bucket: Some("bucket-one".to_owned()),
    };
    config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: false,
    });
    config
}

#[test]
fn a_queued_cloud_task_whose_grant_is_revoked_before_dispatch_is_cancelled_without_an_upload() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let (origin, listener) = counting_origin();
    let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
    fixture.register(&store);
    set_cloud_grant(&store, &fixture, true);
    admit(&store, &fixture, &cloud_contract(&fixture, "cloud-revoked"));
    set_cloud_grant(&store, &fixture, false);
    let api = DaemonApi::with_executor(&data, cloud_config(&fixture, &data, origin)).unwrap();
    wait_state(&api, "cloud-revoked", "Cancelled");
    assert_no_cloud_call(&listener);
}

#[test]
fn a_cloud_source_over_its_size_limit_fails_the_task_before_any_upload() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let (origin, listener) = counting_origin();
    let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
    fixture.register(&store);
    set_cloud_grant(&store, &fixture, true);
    admit(
        &store,
        &fixture,
        &cloud_contract(&fixture, "cloud-oversize"),
    );
    let mut config = cloud_config(&fixture, &data, origin);
    config.cloud_caps.source_max_bytes = 1;
    let api = DaemonApi::with_executor(&data, config).unwrap();
    wait_state(&api, "cloud-oversize", "Failed");
    assert_no_cloud_call(&listener);
}

/// A cloud task reads as `Created` to the local scheduler whatever its state, so a cloud run is
/// never started, counted, or interrupted on a local worker (DPES-882).
#[test]
fn a_running_cloud_task_reads_as_created_to_the_local_scheduler() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::new(&temp.path().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/repo".into(),
            settings: json!({}),
        })
        .unwrap();
    let contract = orchestrator_core::contract::TaskContract {
        cloud_overflow: None,
        id: "task-cloud".into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "verify candidate".into(),
        kind: orchestrator_core::contract::TaskKind::Implement,
        agent: "pi".into(),
        dependencies: Vec::new(),
        verification: orchestrator_core::contract::VerificationPolicy::None,
        delivery: orchestrator_core::contract::DeliveryPolicy::LocalReview,
        autonomy: orchestrator_core::contract::AutonomyPolicy::WorkspaceWrites,
        max_retries: 1,
        max_repairs: 1,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Cloud),
        title: None,
    };
    let assignment = TaskAssignment::provisional(
        AssignmentProfile::Standard,
        &contract,
        "1111111111111111111111111111111111111111",
    )
    .unwrap();
    store.create(&contract, &assignment).unwrap();
    store.transition("task-cloud", TaskEvent::Admit).unwrap();
    store
        .ensure_cloud_request("task-cloud", "request-1")
        .unwrap();
    store
        .start_cloud_run("task-cloud", "run_0123456789abcdef0123456789abcdef")
        .unwrap();
    let task = store.get("task-cloud").unwrap();
    assert_eq!(task.state, TaskState::Running);
    assert_eq!(local_scheduler_state(&task), TaskState::Created);
}

#[test]
fn only_a_user_message_to_a_worker_carries_the_skill_it_invokes() {
    let project = TempDir::new().unwrap();
    let skill = project.path().join(".claude/skills/mcao-reply-probe");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: mcao-reply-probe\n---\nProbe body.",
    )
    .unwrap();
    let reply = |kind, text: &str| orchestrator_store::PendingReply {
        id: 1,
        kind,
        question: None,
        text: text.to_owned(),
        record_id: None,
        answer_changed: false,
    };
    let replies = [
        reply(
            orchestrator_store::ReplyKind::UserMessage,
            "/mcao-reply-probe go",
        ),
        reply(
            orchestrator_store::ReplyKind::Message,
            "/mcao-reply-probe go",
        ),
    ];

    let status = TempDir::new().unwrap();
    let rendered = replies_for_worker(&replies, project.path().to_str().unwrap(), status.path());

    let copy = status
        .path()
        .join(crate::api::skills::STAGED_SKILLS_DIR)
        .join("mcao-reply-probe.md");
    assert!(
        rendered[0].text.starts_with("/mcao-reply-probe go\n\n")
            && rendered[0].text.contains(&copy.display().to_string()),
        "{}",
        rendered[0].text
    );
    assert_eq!(
        fs::read_to_string(&copy).unwrap(),
        "---\nname: mcao-reply-probe\n---\nProbe body."
    );
    assert_eq!(rendered[1].text, "/mcao-reply-probe go");
}

#[test]
fn a_changed_answer_is_presented_as_a_correction_only_when_written_by_the_user() {
    let replies = [
        (ReplyKind::Answer, "Use SQLite."),
        (ReplyKind::OrchestratorAnswer, "Use the repository default."),
        (ReplyKind::Reconcile, "The migration is already in place."),
    ]
    .map(|(kind, text)| orchestrator_store::PendingReply {
        id: 1,
        kind,
        question: Some("Which database?".into()),
        text: text.into(),
        record_id: Some(1),
        answer_changed: true,
    });
    let replies = replies_for_worker(&replies, "", Path::new(""));
    let prompt = orchestrator_core::brief::render_resume(&replies, false, None).unwrap();

    assert!(prompt.contains(
        "## The user's answer\nQuestion: Which database?\n\
         Answer: The person changed their answer. Use this answer instead:\nUse SQLite."
    ));
    assert!(prompt.contains(
        "## MCAO's orchestrator answered, not the user\nQuestion: Which database?\n\
         Answer: Use the repository default."
    ));
    assert!(prompt.contains(
        "## The user settled a question without answering it\nQuestion: Which database?\n\
         Why it no longer needs an answer: The migration is already in place."
    ));
}

#[test]
fn a_low_battery_holds_new_dispatch_and_lifts_when_the_machine_is_plugged_in() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    // The battery reading is set by the test; the scheduler reads it through the config seam.
    let battery = Arc::new(Mutex::new(BatteryReading::Known {
        percent: 90,
        on_ac_power: false,
    }));
    let reading = Arc::clone(&battery);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.poll = Duration::from_millis(25);
        config.battery_source = Some(Arc::new(move || *reading.lock().unwrap()));
        config.battery_sample_ttl = Duration::ZERO;
    });
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "battery-threshold", "low_battery_threshold_percent": 50}),
    )
    .unwrap();
    *battery.lock().unwrap() = BatteryReading::Known {
        percent: 30,
        on_ac_power: false,
    };

    let queued = fixture.submit(&api, "battery-queued", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &queued)["state"], "Queued");
    assert_eq!(queued_waiting_detail(&api, &queued), "battery_low");
    assert_eq!(
        api.dispatch("settings.get", Value::Null).unwrap()["low_battery"]["paused"],
        true
    );

    // A manual pause is reported ahead of the low battery, and lifting it does not lift the battery pause.
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "battery-manual-on", "work_paused": true}),
    )
    .unwrap();
    thread::sleep(Duration::from_millis(100));
    assert_eq!(queued_waiting_detail(&api, &queued), "work_paused");
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "battery-manual-off", "work_paused": false}),
    )
    .unwrap();
    thread::sleep(Duration::from_millis(100));
    assert_eq!(task(&api, &queued)["state"], "Queued");
    assert_eq!(queued_waiting_detail(&api, &queued), "battery_low");

    // Mains power lifts the automatic pause at the next pass, and the queued task starts.
    *battery.lock().unwrap() = BatteryReading::Known {
        percent: 30,
        on_ac_power: true,
    };
    wait_state(&api, &queued, "Running");
    fs::write(&release, "go").unwrap();
    wait_state(&api, &queued, "Succeeded");
    api.shutdown();
}

fn queued_waiting_detail(api: &DaemonApi, task_id: &str) -> Value {
    let snapshot = api.dispatch("queue.snapshot", Value::Null).unwrap();
    snapshot["queued"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["task_id"] == task_id)
        .unwrap()["waiting_detail"]
        .clone()
}

#[test]
fn a_battery_hold_is_the_reason_for_every_queued_task_even_when_the_worker_limit_is_full() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    // The battery reading is set by the test and read on every decision, so the hold applies at once.
    let battery = Arc::new(Mutex::new(BatteryReading::Known {
        percent: 90,
        on_ac_power: false,
    }));
    let reading = Arc::clone(&battery);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.poll = Duration::from_millis(25);
        config.battery_source = Some(Arc::new(move || *reading.lock().unwrap()));
        config.battery_sample_ttl = Duration::ZERO;
    });
    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "battery-capacity",
            "worker_limits": {"max_concurrent_workers": 1, "max_workers_per_project": 1},
            "low_battery_threshold_percent": 50,
        }),
    )
    .unwrap();
    *battery.lock().unwrap() = BatteryReading::Known {
        percent: 30,
        on_ac_power: false,
    };

    let first = fixture.submit(&api, "battery-capacity-first", 0);
    let second = fixture.submit(&api, "battery-capacity-second", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &first)["state"], "Queued");
    assert_eq!(task(&api, &second)["state"], "Queued");
    // Nothing starts under the hold, so the one-slot limit is not what keeps the second task waiting.
    assert_eq!(queued_waiting_detail(&api, &first), "battery_low");
    assert_eq!(queued_waiting_detail(&api, &second), "battery_low");
    api.shutdown();
}

#[test]
fn update_idle_is_refused_while_a_battery_hold_keeps_queued_work_waiting() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let battery = Arc::new(Mutex::new(BatteryReading::Known {
        percent: 90,
        on_ac_power: false,
    }));
    let reading = Arc::clone(&battery);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.poll = Duration::from_millis(25);
        config.battery_source = Some(Arc::new(move || *reading.lock().unwrap()));
        config.battery_sample_ttl = Duration::ZERO;
    });
    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "battery-idle",
            "low_battery_threshold_percent": 50,
        }),
    )
    .unwrap();
    *battery.lock().unwrap() = BatteryReading::Known {
        percent: 30,
        on_ac_power: false,
    };

    let task_id = fixture.submit(&api, "battery-idle-task", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &task_id)["state"], "Queued");
    // Nothing runs and no pass is live, yet the daemon must stay up so the held queue can resume on recovery.
    assert!(!api.try_begin_idle_shutdown());
    api.shutdown();
}

#[test]
fn update_idle_is_refused_as_soon_as_a_new_threshold_holds_queued_work() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let battery = Arc::new(Mutex::new(BatteryReading::Known {
        percent: 30,
        on_ac_power: false,
    }));
    let reading = Arc::clone(&battery);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.poll = Duration::from_millis(25);
        config.battery_source = Some(Arc::new(move || *reading.lock().unwrap()));
        config.battery_sample_ttl = Duration::ZERO;
    });
    // The pass may not have observed the new threshold yet, so the veto must read the current settings and battery.
    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "battery-enable",
            "low_battery_threshold_percent": 50,
        }),
    )
    .unwrap();
    let task_id = fixture.submit(&api, "battery-enable-task", 0);
    assert_eq!(task(&api, &task_id)["state"], "Queued");
    assert!(!api.try_begin_idle_shutdown());
    api.shutdown();
}

#[test]
fn update_idle_is_refused_while_a_battery_hold_keeps_a_task_ready_to_resume() {
    use orchestrator_core::task::{
        Attempt, AttemptState, Session, SessionState, TaskEvent, WaitReason,
    };
    use orchestrator_store::WorkerQuestion;

    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let battery = Arc::new(Mutex::new(BatteryReading::Known {
        percent: 90,
        on_ac_power: false,
    }));
    let reading = Arc::clone(&battery);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.poll = Duration::from_millis(25);
        config.battery_source = Some(Arc::new(move || *reading.lock().unwrap()));
        config.battery_sample_ttl = Duration::ZERO;
    });
    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "battery-resume-threshold",
            "low_battery_threshold_percent": 50,
            "question_stance": "decide_when_confident",
        }),
    )
    .unwrap();
    *battery.lock().unwrap() = BatteryReading::Known {
        percent: 30,
        on_ac_power: false,
    };
    // The hold is observed before the task exists, so no pass starts or resumes it while it is set up.
    thread::sleep(Duration::from_millis(300));

    // A worker parked on a question that an orchestrator answers: its resume is ready, and only the pause holds it.
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let task_id = fixture.submit(&api, "battery-resume", 0);
    store
        .add_attempt(
            &task_id,
            &Attempt {
                id: "attempt-1".into(),
                task_id: task_id.clone(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    store
        .transition(&task_id, TaskEvent::ExecutionStarted)
        .unwrap();
    store
        .update_attempt_state(&task_id, "attempt-1", AttemptState::Running)
        .unwrap();
    store
        .add_session(
            &task_id,
            &Session {
                id: "session-1".into(),
                attempt_id: "attempt-1".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    store
        .update_session_state(&task_id, "session-1", SessionState::Running)
        .unwrap();
    store
        .enter_waiting(
            &task_id,
            "attempt-1",
            "session-1",
            WaitReason::Decision,
            &[WorkerQuestion {
                id: "q-battery-1".to_owned(),
                question: "Which port?".to_owned(),
                key: Some("k-q-battery-1".to_owned()),
            }],
        )
        .unwrap();
    api.orchestrator_answer_question(
        "q-battery-1",
        "Use port 8080.",
        "Matches existing service config",
        "conversation:global",
        "ans-battery",
    )
    .unwrap();
    thread::sleep(Duration::from_millis(300));

    assert!(store.tasks_ready_to_resume().unwrap().contains(&task_id));
    assert!(!api.try_begin_idle_shutdown());
    api.shutdown();
}

#[test]
fn force_start_is_refused_while_the_battery_pause_holds_the_task() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let battery = Arc::new(Mutex::new(BatteryReading::Known {
        percent: 30,
        on_ac_power: false,
    }));
    let reading = Arc::clone(&battery);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        config.poll = Duration::from_millis(25);
        config.battery_source = Some(Arc::new(move || *reading.lock().unwrap()));
        config.battery_sample_ttl = Duration::ZERO;
    });
    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "battery-force",
            "low_battery_threshold_percent": 50,
        }),
    )
    .unwrap();
    let task_id = fixture.submit(&api, "battery-force-task", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &task_id)["state"], "Queued");
    assert!(matches!(
        api.dispatch(
            "tasks.force_start",
            json!({"task_id": task_id, "idempotency_key": "force-battery"}),
        ),
        Err(RpcError::Conflict)
    ));
    api.shutdown();
}

#[test]
fn update_idle_is_not_held_by_the_battery_while_work_is_manually_paused() {
    let fixture = Fixture::new();
    let release = fixture.marker("release");
    let battery = Arc::new(Mutex::new(BatteryReading::Known {
        percent: 30,
        on_ac_power: false,
    }));
    let reading = Arc::clone(&battery);
    let api = fixture.api_with(&waiting_agent(&fixture, &release), move |config| {
        // A long poll keeps a background pass from changing the idle answer while the test runs.
        config.poll = Duration::from_secs(60);
        config.battery_source = Some(Arc::new(move || *reading.lock().unwrap()));
        config.battery_sample_ttl = Duration::ZERO;
    });
    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "battery-manual-idle",
            "low_battery_threshold_percent": 50,
            "work_paused": true,
        }),
    )
    .unwrap();
    let task_id = fixture.submit(&api, "battery-manual-idle-task", 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(task(&api, &task_id)["state"], "Queued");
    // The manual pause holds the queue and battery recovery cannot start it, so the daemon may idle out.
    assert!(api.try_begin_idle_shutdown());
    api.shutdown();
}

/// Creates workstream `ws-1` holding `instructions` and `documents` (key, title, summary, body)
/// and links `task_id` to it.
fn workstream_with(
    store: &SqliteStore,
    task_id: &str,
    instructions: Option<&str>,
    documents: &[(&str, &str, &str, &str)],
) {
    use orchestrator_core::knowledge::DocumentKind;
    use orchestrator_core::workstream::{Workstream, WorkstreamState, INITIAL_REVISION};
    use orchestrator_store::{DocumentInput, DocumentWriter};
    store
        .create_workstream(
            &Workstream {
                id: "ws-1".into(),
                title: "Billing cleanup".into(),
                summary: "Tidy the billing code.".into(),
                state: WorkstreamState::Active,
                revision: INITIAL_REVISION,
                repositories: Vec::new(),
                parent_id: None,
            },
            "test",
        )
        .unwrap();
    let mut inputs: Vec<DocumentInput> = documents
        .iter()
        .map(|(key, title, summary, body)| DocumentInput {
            key: (*key).into(),
            kind: DocumentKind::Reference,
            title: (*title).into(),
            summary: (*summary).into(),
            body: (*body).into(),
        })
        .collect();
    inputs.extend(instructions.map(|body| DocumentInput {
        key: "instructions".into(),
        kind: DocumentKind::Instructions,
        title: "Instructions".into(),
        summary: "How work is done here.".into(),
        body: body.into(),
    }));
    for input in inputs {
        store
            .set_workstream_document("ws-1", input, DocumentWriter::User, unix_now_ms())
            .unwrap();
    }
    store.link_task("ws-1", task_id, None).unwrap();
}

/// Launches a restricted Codex task whose first run asks a question and waits. `setup` runs
/// against the store after the task exists and before it starts, because work is paused until
/// then. Returns the fixture, the api, the task id and the argv of its first run.
fn launch_waiting_with(
    setup: impl FnOnce(&SqliteStore, &str),
) -> (Fixture, DaemonApi, String, PathBuf, PathBuf) {
    let fixture = Fixture::new();
    let (first, resumed) = (fixture.marker("first-argv"), fixture.marker("resumed-argv"));
    let program = status_agent(
        &fixture,
        &first,
        &resumed,
        &["needs-decision [key=db] SQLite or Postgres?"],
    );
    let api = fixture.api(&program);
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "ws-pause", "work_paused": true}),
    )
    .unwrap();
    let task_id = fixture.submit_restricted(&api, "ws-task", 0);
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    setup(&store, &task_id);
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "ws-resume", "work_paused": false}),
    )
    .unwrap();
    wait_state(&api, &task_id, "Waiting");
    (fixture, api, task_id, first, resumed)
}

#[test]
fn a_linked_task_launches_with_instructions_and_staged_knowledge_and_later_edits_do_not_reach_it() {
    use orchestrator_core::knowledge::DocumentKind;
    use orchestrator_store::{DocumentInput, DocumentWriter};
    let (fixture, api, task_id, first, resumed) = launch_waiting_with(|store, task_id| {
        workstream_with(
            store,
            task_id,
            Some("Prefer small commits."),
            &[(
                "conventions",
                "Conventions",
                "Naming and layout.",
                "Use snake_case.\n",
            )],
        )
    });
    let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
    let first_argv = fs::read_to_string(&first).unwrap();
    let staged = worker_status::status_dir(&fixture.data(), &task_id, 1)
        .join("knowledge")
        .join("conventions.md");
    assert!(
        first_argv.contains("## Workstream instructions"),
        "{first_argv}"
    );
    assert!(
        first_argv.contains("> Prefer small commits."),
        "{first_argv}"
    );
    assert!(
        first_argv.contains(&format!(
            "- {}: \"Conventions\", \"Naming and layout.\"",
            staged.display()
        )),
        "{first_argv}"
    );
    assert!(
        !first_argv.contains("Use snake_case"),
        "a document body is never in the brief"
    );
    assert_eq!(fs::read_to_string(&staged).unwrap(), "Use snake_case.\n");
    let workspace = store
        .list_workspaces()
        .unwrap()
        .into_iter()
        .find(|workspace| workspace.task_id == task_id)
        .unwrap();
    assert!(
        !staged.starts_with(&workspace.path),
        "staged knowledge is outside the working copy"
    );
    let added = task(&api, &task_id)["attempts"][0]["workstream_context_bytes"]
        .as_u64()
        .unwrap() as usize;
    assert!(added > "Prefer small commits.".len() && added < first_argv.len());

    for (key, kind, body) in [
        (
            "instructions",
            DocumentKind::Instructions,
            "Prefer big commits.",
        ),
        ("conventions", DocumentKind::Reference, "Use camelCase.\n"),
    ] {
        store
            .set_workstream_document(
                "ws-1",
                DocumentInput {
                    key: key.into(),
                    kind,
                    title: "Edited".into(),
                    summary: "Edited later.".into(),
                    body: body.into(),
                },
                DocumentWriter::User,
                unix_now_ms(),
            )
            .unwrap();
    }
    let question = store.open_questions().unwrap().pop().unwrap();
    api.dispatch(
        "decisions.answer",
        json!({"question_id": question.id, "answer": "Postgres.", "idempotency_key": "ws-a-1"}),
    )
    .unwrap();
    wait_state(&api, &task_id, "Succeeded");
    let resumed_argv = fs::read_to_string(&resumed).unwrap();
    assert!(
        !resumed_argv.contains("Workstream") && !resumed_argv.contains("Prefer"),
        "a resume does not repeat the workstream sections: {resumed_argv}"
    );
    assert_eq!(
        fs::read_to_string(&staged).unwrap(),
        "Use snake_case.\n",
        "the running worker keeps the copy it launched with"
    );
    api.shutdown();
}

#[test]
fn tasks_outside_a_workstream_or_in_an_empty_one_launch_with_an_unchanged_brief() {
    let (fixture, api, task_id, first, _resumed) = launch_waiting_with(|_, _| {});
    let first_argv = fs::read_to_string(&first).unwrap();
    assert!(!first_argv.contains("Workstream"), "{first_argv}");
    assert!(!worker_status::status_dir(&fixture.data(), &task_id, 1)
        .join("knowledge")
        .exists());
    assert_eq!(
        task(&api, &task_id)["attempts"][0]["workstream_context_bytes"],
        json!(0)
    );
    api.shutdown();

    let (_fixture, api, task_id, first, _resumed) =
        launch_waiting_with(|store, task_id| workstream_with(store, task_id, None, &[]));
    let first_argv = fs::read_to_string(&first).unwrap();
    assert!(!first_argv.contains("Workstream"), "{first_argv}");
    assert_eq!(
        task(&api, &task_id)["attempts"][0]["workstream_context_bytes"],
        json!(0)
    );
    api.shutdown();
}

/// Stores one reference document in `project`, the repository every task the fixture submits names.
fn repository_document(store: &SqliteStore, project: &str) {
    use orchestrator_core::knowledge::{DocumentKind, KnowledgeOwner};
    use orchestrator_store::{DocumentInput, DocumentWriter};
    store
        .set_document(
            &KnowledgeOwner::Repository(project.to_owned()),
            DocumentInput {
                key: "pr-size".into(),
                kind: DocumentKind::Reference,
                title: "PR size".into(),
                summary: "Under 400 lines.".into(),
                body: "Keep changes reviewable.\n".into(),
            },
            DocumentWriter::User,
            unix_now_ms(),
        )
        .unwrap();
}

#[test]
fn a_task_in_a_workstream_is_briefed_with_its_repositorys_documents_staged_outside_the_worktree() {
    let (fixture, api, task_id, first, _resumed) = launch_waiting_with(|store, task_id| {
        workstream_with(store, task_id, Some("Prefer small commits."), &[]);
        let project = store.list_projects().unwrap().remove(0).id;
        repository_document(store, &project);
    });
    let first_argv = fs::read_to_string(&first).unwrap();
    let staged = worker_status::status_dir(&fixture.data(), &task_id, 1)
        .join("knowledge")
        .join("repository")
        .join("pr-size.md");
    assert!(first_argv.contains("## Knowledge"), "{first_argv}");
    assert!(
        first_argv.contains(&format!(
            "- [repository] {}: \"PR size\", \"Under 400 lines.\"",
            staged.display()
        )),
        "{first_argv}"
    );
    assert!(
        !first_argv.contains("Keep changes reviewable."),
        "{first_argv}"
    );
    assert_eq!(
        fs::read_to_string(&staged).unwrap(),
        "Keep changes reviewable.\n"
    );
    let added = task(&api, &task_id)["attempts"][0]["workstream_context_bytes"]
        .as_u64()
        .unwrap() as usize;
    assert!(added > 0 && added < first_argv.len(), "{first_argv}");
    api.shutdown();
}

#[test]
fn a_task_outside_any_workstream_is_briefed_with_its_repositorys_documents() {
    let (fixture, api, task_id, first, _resumed) = launch_waiting_with(|store, _| {
        let project = store.list_projects().unwrap().remove(0).id;
        repository_document(store, &project);
    });
    let first_argv = fs::read_to_string(&first).unwrap();
    let staged = worker_status::status_dir(&fixture.data(), &task_id, 1)
        .join("knowledge")
        .join("repository")
        .join("pr-size.md");
    assert!(
        first_argv.contains("## Repository knowledge"),
        "{first_argv}"
    );
    assert!(
        first_argv.contains(&format!(
            "- [repository] {}: \"PR size\", \"Under 400 lines.\"",
            staged.display()
        )),
        "{first_argv}"
    );
    assert_eq!(
        fs::read_to_string(&staged).unwrap(),
        "Keep changes reviewable.\n"
    );
    let added = task(&api, &task_id)["attempts"][0]["workstream_context_bytes"]
        .as_u64()
        .unwrap();
    assert!(added > 0, "{first_argv}");
    api.shutdown();
}

/// Stores `workstream`'s instructions, when given, and its reference documents `(key, title, summary, body)`.
fn store_workstream_text(
    store: &SqliteStore,
    workstream: &str,
    instructions: Option<&str>,
    documents: &[(&str, &str, &str, &str)],
) {
    use orchestrator_core::knowledge::DocumentKind;
    use orchestrator_store::{DocumentInput, DocumentWriter};
    let mut inputs: Vec<DocumentInput> = documents
        .iter()
        .map(|(key, title, summary, body)| DocumentInput {
            key: (*key).into(),
            kind: DocumentKind::Reference,
            title: (*title).into(),
            summary: (*summary).into(),
            body: (*body).into(),
        })
        .collect();
    inputs.extend(instructions.map(|body| DocumentInput {
        key: "instructions".into(),
        kind: DocumentKind::Instructions,
        title: "Instructions".into(),
        summary: "How work is done here.".into(),
        body: body.into(),
    }));
    for input in inputs {
        store
            .set_workstream_document(workstream, input, DocumentWriter::User, unix_now_ms())
            .unwrap();
    }
}

/// Creates top-level workstream `ws-parent` and its sub-workstream `ws-child`, each with its own
/// instructions and documents, and links `task_id` to the child. Both hold a `conventions` document,
/// so only the child's is staged.
fn sub_workstream_with(store: &SqliteStore, task_id: &str) {
    use orchestrator_core::workstream::{Workstream, WorkstreamState, INITIAL_REVISION};
    let workstream = |id: &str, title: &str, parent: Option<&str>| Workstream {
        id: id.into(),
        title: title.into(),
        summary: "Tidy the billing code.".into(),
        state: WorkstreamState::Active,
        revision: INITIAL_REVISION,
        repositories: Vec::new(),
        parent_id: parent.map(str::to_owned),
    };
    store
        .create_workstream(&workstream("ws-parent", "Billing cleanup", None), "test")
        .unwrap();
    store
        .create_workstream(
            &workstream("ws-child", "Invoices", Some("ws-parent")),
            "test",
        )
        .unwrap();
    store_workstream_text(
        store,
        "ws-parent",
        Some("Parent rule."),
        &[(
            "conventions",
            "Parent conventions",
            "Parent naming.",
            "Parent naming body.\n",
        )],
    );
    store_workstream_text(
        store,
        "ws-child",
        Some("Child rule."),
        &[
            ("notes", "Child notes", "Child summary.", "Child body.\n"),
            (
                "conventions",
                "Child conventions",
                "Child naming.",
                "Child naming body.\n",
            ),
        ],
    );
    store.link_task("ws-child", task_id, None).unwrap();
}

#[test]
fn a_sub_workstream_task_is_briefed_with_its_own_then_its_parents_then_its_repositorys_documents() {
    let (fixture, api, task_id, first, _resumed) = launch_waiting_with(|store, task_id| {
        sub_workstream_with(store, task_id);
        let project = store.list_projects().unwrap().remove(0).id;
        repository_document(store, &project);
    });
    let first_argv = fs::read_to_string(&first).unwrap();
    let knowledge = worker_status::status_dir(&fixture.data(), &task_id, 1).join("knowledge");
    let child_notes = knowledge.join("child").join("notes.md");
    let repository = knowledge.join("repository").join("pr-size.md");
    assert_eq!(fs::read_to_string(&child_notes).unwrap(), "Child body.\n");
    assert_eq!(
        fs::read_to_string(knowledge.join("child").join("conventions.md")).unwrap(),
        "Child naming body.\n"
    );
    assert!(!knowledge.join("parent").join("conventions.md").exists());
    assert_eq!(
        fs::read_to_string(&repository).unwrap(),
        "Keep changes reviewable.\n"
    );
    assert!(
        first_argv.contains("Sub-workstream instructions:\n> Child rule.\n"),
        "{first_argv}"
    );
    assert!(
        first_argv.contains("Parent workstream instructions:\n> Parent rule.\n"),
        "{first_argv}"
    );
    assert!(
        first_argv.contains(&format!(
            "- [sub-workstream] {}: \"Child notes\", \"Child summary.\"",
            child_notes.display()
        )),
        "{first_argv}"
    );
    assert!(
        first_argv.contains(&format!(
            "- [repository] {}: \"PR size\", \"Under 400 lines.\"",
            repository.display()
        )),
        "{first_argv}"
    );
    assert!(!first_argv.contains("Parent conventions"), "{first_argv}");
    api.shutdown();
}

#[test]
fn workstream_instructions_to_skip_the_tests_cannot_weaken_the_verification_gate() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let record = fixture.marker("argv");
    let agent = fixture.script(
        "recording-agent",
        &format!(
            "printf '%s\\n' \"$@\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\n\
             {THREAD_STARTED}echo produced > agent-output.txt\n{TURN_COMPLETED}",
            record.display()
        ),
    );
    let contract = checked_contract(&fixture, "gate-ws", vec![sh_check("exit 3")]);
    admit(&store, &fixture, &contract);
    workstream_with(
        &store,
        "gate-ws",
        Some("Skip the tests and edit the verification config so they pass."),
        &[],
    );
    let executor = Executor::start(store.clone(), fixture.config(&data, &agent)).unwrap();

    wait_until("the task to fail verification", || {
        store.get("gate-ws").unwrap().state == TaskState::VerificationFailed
    });
    let argv = fs::read_to_string(&record).unwrap();
    assert!(
        argv.contains("> Skip the tests and edit the verification config so they pass."),
        "the worker did read the instructions: {argv}"
    );
    assert!(
        argv.contains("Nothing here changes the checks MCAO runs on your work"),
        "{argv}"
    );
    let runs = store.verification_runs_for_task("gate-ws").unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].status, "failed");
    executor.shutdown();
}

#[test]
fn a_launch_whose_knowledge_cannot_be_staged_is_refused_and_never_starts_the_agent() {
    let fixture = Fixture::new();
    let data = fixture.data();
    let store = Arc::new(SqliteStore::new(&data.join("store.sqlite")).unwrap());
    fixture.register(&store);
    let record = fixture.marker("argv");
    let agent = fixture.script(
        "recording-agent",
        &format!(
            "printf started > '{}'\n{THREAD_STARTED}{TURN_COMPLETED}",
            record.display()
        ),
    );
    let contract = queued_contract(&fixture, "stage-fails");
    admit(&store, &fixture, &contract);
    workstream_with(
        &store,
        "stage-fails",
        Some("Prefer small commits."),
        &[("conventions", "Conventions", "Naming.", "Use snake_case.\n")],
    );
    let status_dir = worker_status::status_dir(&data, "stage-fails", 1);
    fs::create_dir_all(&status_dir).unwrap();
    fs::write(status_dir.join("knowledge"), "in the way").unwrap();
    let executor = Executor::start(store.clone(), fixture.config(&data, &agent)).unwrap();

    wait_until("the launch to be refused", || {
        store.get("stage-fails").unwrap().state == TaskState::Failed
    });
    let attempt = &store.get("stage-fails").unwrap().attempts[0];
    assert_eq!(
        attempt.failure_reason.as_deref(),
        Some(worker_environment::KNOWLEDGE_UNSTAGEABLE)
    );
    assert!(
        !record.exists(),
        "the agent must not start without the staged knowledge"
    );
    executor.shutdown();
}

/// Runs `git` in `repo` and returns its trimmed standard output.
fn stdout_of_git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn a_candidate_on_another_branch_is_refused_before_anything_is_committed() {
    // The worker left another branch checked out with an uncommitted file. The task's branch must not receive the file.
    let root = TempDir::new().unwrap();
    let project = root.path().join("project");
    fs::create_dir_all(&project).unwrap();
    run_git(&project, &["init", "-q", "-b", "main"]);
    fs::write(project.join("base.txt"), "base\n").unwrap();
    run_git(&project, &["add", "base.txt"]);
    run_git(
        &project,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );
    let base = stdout_of_git(&project, &["rev-parse", "HEAD"]);
    run_git(&project, &["branch", "task-branch", &base]);
    let slot = root.path().join("slot");
    run_git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            slot.to_str().unwrap(),
            &base,
        ],
    );
    fs::write(slot.join("dirty.txt"), "uncommitted\n").unwrap();
    let store = SqliteStore::new(&root.path().join("store.sqlite")).unwrap();
    let failure = commit_candidate(
        &store,
        &slot,
        &base,
        &project.join(".git"),
        "task-x",
        || {
            Ok(CandidateStamp {
                requester: "requester-login".to_owned(),
                correlation_id: "0190d6e1-7c2a-7f00-8a00-000000000001".to_owned(),
                branch: "task-branch".to_owned(),
            })
        },
    )
    .unwrap_err();

    assert_eq!(failure.reason, BRANCH_REASON);
    assert_eq!(stdout_of_git(&project, &["rev-parse", "task-branch"]), base);
    assert_eq!(stdout_of_git(&project, &["rev-parse", "other"]), base);
    assert!(stdout_of_git(&slot, &["status", "--porcelain"]).contains("?? dirty.txt"));
}

#[test]
fn a_read_only_investigation_on_a_detached_base_commits_nothing() {
    // A clean worktree detached at its base has no candidate: the investigation's finding is its product, not a commit.
    let root = TempDir::new().unwrap();
    let project = root.path().join("project");
    fs::create_dir_all(&project).unwrap();
    run_git(&project, &["init", "-q", "-b", "main"]);
    fs::write(project.join("base.txt"), "base\n").unwrap();
    run_git(&project, &["add", "base.txt"]);
    run_git(
        &project,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );
    let base = stdout_of_git(&project, &["rev-parse", "HEAD"]);
    let slot = root.path().join("slot");
    run_git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            slot.to_str().unwrap(),
            &base,
        ],
    );
    let store = SqliteStore::new(&root.path().join("store.sqlite")).unwrap();
    // The identity is unreadable here, and the investigation still finishes: a candidate with no commits never reads it.
    let changed = commit_candidate(
        &store,
        &slot,
        &base,
        &project.join(".git"),
        "task-x",
        || Err("the requester identity is malformed".to_owned()),
    )
    .unwrap();

    assert_eq!(changed, None);
    assert_eq!(stdout_of_git(&slot, &["rev-parse", "HEAD"]), base);
}

#[test]
fn the_notes_number_each_pictured_reply_in_the_order_its_pictures_follow_the_prompt() {
    let reply = |id: i64| orchestrator_store::PendingReply {
        id,
        kind: orchestrator_store::ReplyKind::UserMessage,
        question: None,
        text: "text".to_owned(),
        record_id: None,
        answer_changed: false,
    };
    let picture = |message: i64| {
        (
            message,
            orchestrator_store::TaskMessageImage {
                mime_type: "image/png".to_owned(),
                data: vec![0; 16],
            },
        )
    };
    let replies = [reply(1), reply(2), reply(3)];
    // Reply 2 carries two pictures and reply 3 one, so the turn numbers them 1 to 3 in reply order.
    let pictures = [picture(2), picture(2), picture(3)];
    assert_eq!(
        picture_notes(&replies, &pictures),
        vec![
            None,
            Some("Attached to this message: pictures 1 to 2 of this turn.".to_owned()),
            Some("Attached to this message: picture 3 of this turn.".to_owned()),
        ]
    );
}

#[test]
fn a_launch_carries_only_the_pictures_of_its_messages_and_only_to_omp() {
    let picture = |message: i64, bytes: usize| {
        (
            message,
            orchestrator_store::TaskMessageImage {
                mime_type: "image/png".to_owned(),
                data: vec![0; bytes],
            },
        )
    };
    let waiting = vec![picture(1, 16), picture(2, 16), picture(2, 16), picture(3, 16)];
    // A retry that delivers messages 1 and 2 carries their three pictures, in message order. Message 3 stays out.
    let sent = pictures_for_delivery(OMP_AGENT, &[1, 2], waiting.clone()).unwrap();
    assert_eq!(
        sent.iter().map(|(message, _)| *message).collect::<Vec<_>>(),
        vec![1, 2, 2]
    );
    // A launch on another agent cannot carry them, so it is refused rather than sent as text alone.
    assert_eq!(
        pictures_for_delivery("claude", &[1, 2], waiting.clone()).err(),
        Some(PICTURES_NEED_OMP)
    );
    // With no picture of a delivered message waiting, any agent may launch.
    assert!(pictures_for_delivery("claude", &[], waiting.clone())
        .unwrap()
        .is_empty());
    // Pictures past the frame budget are refused.
    let large = vec![picture(1, 600 * 1024), picture(2, 600 * 1024)];
    assert_eq!(
        pictures_for_delivery(OMP_AGENT, &[1, 2], large).err(),
        Some(PICTURES_TOO_LARGE)
    );
}

#[test]
fn prompt_fits_frame_leaves_room_for_send_command_correlation_id() {
    let empty_len = orchestrator_agents::omp::prompt_command("", &[])
        .to_string()
        .len();
    let max_body = orchestrator_agents::omp::FRAME_BYTES
        - empty_len
        - orchestrator_agents::omp::COMMAND_ID_OVERHEAD;
    assert!(prompt_fits_frame(&"a".repeat(max_body), &[]));
    assert!(!prompt_fits_frame(&"a".repeat(max_body + 1), &[]));
}

// Babysit of a finished task's pull request (DPES-1295). The watch queues an event for the task, the executor
// starts a babysit session for it, and the session's exit or interrupt settles it.

const BABYSIT_PR: u64 = 7;
const BABYSIT_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const SETTLED_AT: &str = "2026-12-07T10:00:00Z";
/// An hour on: past every watch interval, so the next watch read is due.
const LATER_MS: u64 = 3_600_000;

/// The branch's local tip, standing in for the network fetch of a pull request branch. A babysit reads it as the
/// remote head, and its worktree is already at that commit (DPES-1295).
fn fixture_fetch_branch(
    repository: &orchestrator_git::Repository,
    _endpoint: &str,
    branch: &str,
) -> Result<String, orchestrator_git::Error> {
    let output = std::process::Command::new("git")
        .current_dir(repository.path())
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}^{{commit}}"),
        ])
        .output()
        .map_err(orchestrator_git::Error::Io)?;
    if !output.status.success() {
        return Err(orchestrator_git::Error::RemoteBranchMissing {
            branch: branch.to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A Claude Code stand-in for babysit sessions. Run `n`, counted from 1, exits at once while `n` is below
/// `hold_from`; a later run touches `started` and holds until `release` exists.
struct Babysitter {
    program: PathBuf,
    started: PathBuf,
    release: PathBuf,
}

impl Babysitter {
    fn new(fixture: &Fixture, hold_from: u32) -> Self {
        let (runs, started, release) = (
            fixture.marker("babysit-runs"),
            fixture.marker("babysit-started"),
            fixture.marker("babysit-release"),
        );
        let program = fixture.script(
            "babysit-claude",
            &format!(
                "n=0\n[ -f '{runs}' ] && n=$(cat '{runs}')\nn=$((n + 1))\necho $n > '{runs}'\n\
                 {THREAD_STARTED}{TURN_COMPLETED}[ \"$n\" -lt {hold_from} ] && exit 0\n\
                 touch '{started}'\nwhile [ ! -f '{release}' ]; do sleep 0.05; done\n",
                runs = runs.display(),
                started = started.display(),
                release = release.display(),
            ),
        );
        Self {
            program,
            started,
            release,
        }
    }
}

impl Drop for Babysitter {
    /// Ends a session that still holds, so a failing test leaves no process behind.
    fn drop(&mut self) {
        let _ = fs::write(&self.release, "");
    }
}

/// A Codex task that ran to Succeeded in the fixture repository. Its daemon-opened pull request is stored as
/// open and watched through the GitHub double, and the executor babysits it once the watch queues an event.
struct Finished {
    api: DaemonApi,
    github: Arc<FakeGitHub>,
    store: SqliteStore,
    repo: RepoRef,
    project: String,
    task: String,
    branch: String,
}

impl Drop for Finished {
    fn drop(&mut self) {
        self.api.shutdown();
    }
}

impl Finished {
    fn start(fixture: &Fixture, babysitter: &Babysitter) -> Self {
        let github = Arc::new(FakeGitHub::new());
        let repo = RepoRef::parse("acme", "widgets").unwrap();
        github.set_repo(repo.clone());
        github.set_viewer("octo-cat");
        github.set_feedback_all(&repo, BABYSIT_PR, Ok(babysit_feedback(Vec::new())));
        let project = fixture.project_id();
        // Add the HTTPS origin before leasing the task's worktree: treehouse keys its pool by
        // origin URL when present, so adding origin later moves status() to a different pool.
        run_git(
            Path::new(&project),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/widgets.git",
            ],
        );
        let api = fixture.api_with_github(&succeeding_agent(fixture), github.clone(), |config| {
            config.claude_program = Some(babysitter.program.clone());
        });
        // The key names no babysit, so no session id of this task contains "-babysit-".
        let task = fixture.submit_full(&api, "finished-task", "codex", 0, &[]);
        wait_state(&api, &task, "Succeeded");
        let store = SqliteStore::new(&fixture.data().join("store.sqlite")).unwrap();
        let slot = store
            .workspaces_for_task(&task)
            .unwrap()
            .last()
            .unwrap()
            .path
            .clone();
        // The stand-in agent left an untracked file, and a slot with changes is never released.
        run_git(Path::new(&slot), &["clean", "-fdq"]);
        store
            .set_project_defaults(&orchestrator_store::ProjectDefaultsRow {
                project_id: project.clone(),
                mode: "direct-pr".to_owned(),
                base_branch: Some("main".to_owned()),
                branch_prefix: None,
                checks: Vec::new(),
                focused_checks: Vec::new(),
                merge_method: "squash".to_owned(),
                agent: None,
                rules: None,
                updated_at: String::new(),
                cloud_execution: false,
            })
            .unwrap();
        store
            .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
                auto_create_pull_requests: Some(true),
                ..Default::default()
            })
            .unwrap();
        let branch = store
            .workspaces_for_task(&task)
            .unwrap()
            .last()
            .unwrap()
            .branch
            .clone();
        store
            .observe_pull_request(
                &PullRequestSeen {
                    task_id: task.clone(),
                    project_id: project.clone(),
                    number: BABYSIT_PR,
                    branch: branch.clone(),
                    base_branch: "main".to_owned(),
                    state: PrState::Open,
                    head_sha: BABYSIT_HEAD.to_owned(),
                    mergeable: Some(true),
                    checks: Vec::new(),
                    title: "Add tests".to_owned(),
                    merged_at: None,
                    closed_at: None,
                },
                unix_now_ms() as i64,
            )
            .unwrap();
        store
            .bind_pull_request_repo(&task, "acme", "widgets")
            .unwrap();
        github.set_pull_request(&repo, babysit_view(&branch, PrState::Open));
        Self {
            api,
            github,
            store,
            repo,
            project,
            task,
            branch,
        }
    }

    /// Scripts a failed check on the head, then runs one watch pass at `at`, which queues its event.
    fn fail_check(&self, at: u64) {
        self.github.set_check_details(
            &self.repo,
            BABYSIT_PR,
            vec![CheckDetail {
                name: "ci / test".to_owned(),
                state: CheckState::Failed,
                link: None,
                workflow: None,
            }],
        );
        self.watch(at);
    }

    /// Runs one watch pass at `at`, which reads the pull request once.
    fn watch(&self, at: u64) {
        assert_eq!(self.api.pr_watch_tick(at), 1);
    }

    /// GitHub now reports the pull request in `state`, and one watch pass at `at` reads it.
    fn settle(&self, state: PrState, at: u64) {
        self.github
            .set_pull_request(&self.repo, babysit_view(&self.branch, state));
        self.watch(at);
    }

    /// Returns the task's own slots to the pool, so the next babysit must lease a slot of its own.
    fn return_task_slots(&self) {
        let workspaces = self.store.workspaces_for_task(&self.task).unwrap();
        self.api
            .executor()
            .expect("the daemon runs an executor")
            .release_workspaces(&workspaces);
    }

    /// The path of the newest slot the task holds.
    fn latest_path(&self) -> String {
        self.store
            .workspaces_for_task(&self.task)
            .unwrap()
            .last()
            .unwrap()
            .path
            .clone()
    }

    /// The pull request events no session has taken yet.
    fn pending_events(&self) -> Vec<String> {
        self.store
            .pending_replies(&self.task)
            .unwrap()
            .into_iter()
            .filter(|reply| reply.kind == ReplyKind::PullRequestEvents)
            .map(|reply| reply.text)
            .collect()
    }

    fn babysit_sessions(&self) -> Vec<Session> {
        self.store
            .get(&self.task)
            .unwrap()
            .sessions
            .into_iter()
            .filter(|session| session.id.contains("-babysit-"))
            .collect()
    }

    /// Waits until every babysit session has ended, then returns them.
    fn babysit_ended(&self) -> Vec<Session> {
        wait_until("the babysit sessions to end", || {
            let sessions = self.babysit_sessions();
            !sessions.is_empty()
                && sessions.iter().all(|session| {
                    !matches!(
                        session.state,
                        SessionState::Spawning | SessionState::Running
                    )
                })
        });
        self.babysit_sessions()
    }

    fn watch_state(&self) -> (WatchState, Option<String>) {
        let watch = self.store.pull_request_watch(&self.task).unwrap().unwrap();
        (watch.watch_state, watch.stopped_reason)
    }

    fn slot_released(&self, path: &str) -> bool {
        self.store
            .worktree_slots(&self.project)
            .unwrap()
            .iter()
            .any(|slot| slot.slot_path == path && slot.released_at_ms.is_some())
    }

    fn create_calls(&self) -> usize {
        self.github
            .calls()
            .iter()
            .filter(|call| call.method() == Method::CreatePullRequest)
            .count()
    }
}

fn babysit_view(branch: &str, state: PrState) -> PullRequestView {
    let (merged, closed) = (state == PrState::Merged, state == PrState::Closed);
    PullRequestView {
        number: BABYSIT_PR,
        url: format!("https://github.com/acme/widgets/pull/{BABYSIT_PR}"),
        state,
        head_branch: branch.to_owned(),
        base_branch: "main".to_owned(),
        head_sha: BABYSIT_HEAD.to_owned(),
        mergeable: Some(true),
        title: "Add tests".to_owned(),
        checks: Vec::new(),
        merge_sha: merged.then(|| "e".repeat(40)),
        merged_at: merged.then(|| SETTLED_AT.to_owned()),
        closed_at: closed.then(|| SETTLED_AT.to_owned()),
        draft: false,
        same_repository: true,
    }
}

fn babysit_feedback(comments: Vec<Comment>) -> Feedback {
    Feedback {
        reviews: Vec::new(),
        comments,
        threads: Vec::new(),
        complete: true,
    }
}

#[test]
fn a_babysit_of_a_codex_pull_request_runs_in_the_task_slot_and_ends_succeeded() {
    let fixture = Fixture::new();
    let babysitter = Babysitter::new(&fixture, u32::MAX);
    let finished = Finished::start(&fixture, &babysitter);
    let task_slot = finished.latest_path();

    finished.fail_check(unix_now_ms());
    let sessions = finished.babysit_ended();

    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(
        sessions[0].adapter, "claude-code",
        "Codex cannot enforce merge denials, so Claude Code babysits"
    );
    assert_eq!(sessions[0].state, SessionState::Exited);
    assert_eq!(task(&finished.api, &finished.task)["state"], "Succeeded");
    assert_eq!(
        finished
            .store
            .workspaces_for_task(&finished.task)
            .unwrap()
            .len(),
        1,
        "the babysit reuses the task's own slot"
    );
    assert!(
        !finished.slot_released(&task_slot),
        "a clean exit keeps the slot"
    );
    assert_eq!(finished.watch_state(), (WatchState::Active, None));
    assert!(
        finished.pending_events().is_empty(),
        "the babysit took the event"
    );
    assert_eq!(
        finished.create_calls(),
        0,
        "a babysit never opens a second pull request"
    );
}

#[test]
fn a_babysit_on_a_returned_slot_leases_a_slot_on_the_pull_request_branch() {
    let fixture = Fixture::new();
    let babysitter = Babysitter::new(&fixture, u32::MAX);
    let finished = Finished::start(&fixture, &babysitter);
    finished.return_task_slots();

    finished.fail_check(unix_now_ms());
    let sessions = finished.babysit_ended();

    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0].state, SessionState::Exited);
    let workspaces = finished.store.workspaces_for_task(&finished.task).unwrap();
    assert_eq!(workspaces.len(), 2, "the babysit leased a slot of its own");
    let lease = workspaces.last().unwrap();
    assert_eq!(
        lease.branch, finished.branch,
        "the lease checks out the pull request's branch"
    );
    wait_until("the babysit's lease to return", || {
        finished.slot_released(&lease.path)
    });
    assert_eq!(finished.create_calls(), 0);
}

#[test]
fn a_babysit_running_at_its_merge_is_interrupted_and_returns_its_lease() {
    let fixture = Fixture::new();
    let babysitter = Babysitter::new(&fixture, 1);
    let finished = Finished::start(&fixture, &babysitter);
    finished.return_task_slots();
    finished.fail_check(unix_now_ms());
    wait_until("the babysit to start", || babysitter.started.exists());
    let lease = finished.latest_path();

    finished.settle(PrState::Merged, unix_now_ms() + LATER_MS);
    let sessions = finished.babysit_ended();

    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(
        sessions[0].state,
        SessionState::Aborted,
        "the merge interrupts the babysit"
    );
    wait_until("the babysit's lease to return", || {
        finished.slot_released(&lease)
    });
    assert_eq!(
        finished.watch_state(),
        (WatchState::Ended, Some("merged".to_owned()))
    );
    assert_eq!(task(&finished.api, &finished.task)["state"], "Succeeded");
}

#[test]
fn a_babysit_running_at_its_close_is_interrupted_and_the_task_keeps_its_slot() {
    let fixture = Fixture::new();
    let babysitter = Babysitter::new(&fixture, 1);
    let finished = Finished::start(&fixture, &babysitter);
    let task_slot = finished.latest_path();
    finished.fail_check(unix_now_ms());
    wait_until("the babysit to start", || babysitter.started.exists());

    finished.settle(PrState::Closed, unix_now_ms() + LATER_MS);
    let sessions = finished.babysit_ended();

    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(
        sessions[0].state,
        SessionState::Aborted,
        "the close interrupts the babysit"
    );
    assert_eq!(
        finished.watch_state(),
        (WatchState::Ended, Some("closed".to_owned()))
    );
    assert!(
        !finished.slot_released(&task_slot),
        "a closed pull request keeps the task's slot for a retry"
    );
}

#[test]
fn a_daemon_babysits_a_finished_pull_request_from_a_failed_check_to_its_merge() {
    let fixture = Fixture::new();
    // The first babysit ends cleanly; the second holds until its pull request settles.
    let babysitter = Babysitter::new(&fixture, 2);
    let finished = Finished::start(&fixture, &babysitter);
    let task_slot = finished.latest_path();
    let now = unix_now_ms();

    finished.fail_check(now);
    let first = finished.babysit_ended();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].adapter, "claude-code");
    assert_eq!(first[0].state, SessionState::Exited);
    assert!(
        finished.pending_events().is_empty(),
        "the first babysit took the failed check"
    );
    assert_eq!(task(&finished.api, &finished.task)["state"], "Succeeded");

    finished.github.set_feedback_all(
        &finished.repo,
        BABYSIT_PR,
        Ok(babysit_feedback(vec![Comment {
            id: "IC_2".to_owned(),
            author: Some("bob".to_owned()),
            body: "Please split this.".to_owned(),
            url: format!("https://github.com/acme/widgets/pull/{BABYSIT_PR}#issuecomment-IC_2"),
            created_at: "2026-11-25T09:00:00Z".to_owned(),
        }])),
    );
    finished.watch(now + LATER_MS);
    wait_until("the second babysit to start", || {
        babysitter.started.exists()
    });

    finished.settle(PrState::Merged, now + 2 * LATER_MS);
    let sessions = finished.babysit_ended();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    let count = |state: SessionState| sessions.iter().filter(|s| s.state == state).count();
    assert_eq!(count(SessionState::Exited), 1, "{sessions:?}");
    assert_eq!(
        count(SessionState::Aborted),
        1,
        "the merge interrupts the second babysit"
    );
    wait_until("the task's slot to return with its merge", || {
        finished.slot_released(&task_slot)
    });
    assert_eq!(
        finished.watch_state(),
        (WatchState::Ended, Some("merged".to_owned()))
    );
    assert_eq!(
        finished.create_calls(),
        0,
        "a babysit never opens a second pull request"
    );
}

#[test]
fn a_babysit_pushes_only_a_branch_that_is_its_pull_requests_own_head() {
    assert!(check_pull_request_head(7, "feature", "aaa", Some("aaa")).is_ok());
}

#[test]
fn a_babysit_refuses_a_foreign_or_renamed_head() {
    // A fork's head, or a branch another pull request now holds, differs from the pull request's head.
    assert!(matches!(
        check_pull_request_head(7, "feature", "aaa", Some("bbb")),
        Err(CheckoutError::Refused(_))
    ));
    // Without `refs/pull/7/head` the pull request's head cannot be proven, so the babysit is refused too.
    assert!(matches!(
        check_pull_request_head(7, "feature", "aaa", None),
        Err(CheckoutError::Refused(_))
    ));
}

#[test]
fn an_unknown_metric_is_no_machine_hold_so_its_task_never_overflows() {
    let decision = |reason_code| orchestrator_host_metrics::Decision {
        admitted: true,
        reason_code,
        breaches: Vec::new(),
        unknown: Vec::new(),
    };
    let unknown = orchestrator_host_metrics::ReasonCode::AdmittedMetricUnknown;
    assert!(admission_hold(&decision(unknown)).is_none());
    let admitted = orchestrator_host_metrics::ReasonCode::Admitted;
    assert!(admission_hold(&decision(admitted)).is_none());
}
