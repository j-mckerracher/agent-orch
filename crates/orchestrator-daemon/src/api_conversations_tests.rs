use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use orchestrator_agents::modes::{self, ModeRequest, ResolvedMode};
use orchestrator_agents::{AgentExit, CopilotSignIn, ImageInput};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::retention::DAY_MS;
use orchestrator_ipc::{CallContext, Capability};
use orchestrator_store::{ConversationTarget, DispatchDefaults, Store, TurnOutcome, TurnTrigger};

use super::super::conversation_agent::{fail_agent_turn, GITHUB_COPILOT};
use super::super::conversation_runtime::{
    Choice, ConversationRuntime, ConversationService, NoWorkstreams, ReplySink, RuntimeFailure,
    RuntimeIdentity, TurnControl, TurnRequest, WorkstreamDirectory,
};
use super::*;

/// History pairs and workstream context a turn was started with.
type Seen = (Vec<(String, String)>, Option<String>);

enum Mode {
    /// Answer inside `start_turn`, then complete.
    Reply(Vec<String>),
    /// Keep the sink so the test drives output and completion.
    Hold,
    Fail(RuntimeFailure),
}

/// A file a turn was started with: its name and its decoded bytes.
type NamedBytes = (String, Vec<u8>);

type PrepareHook = Box<dyn Fn() -> Result<(), RpcError> + Send + Sync>;

struct TestRuntime {
    identity: RuntimeIdentity,
    mode: Mode,
    held: Mutex<Option<ReplySink>>,
    prepare_hook: Option<PrepareHook>,
    at_capacity: AtomicBool,
    next_start_failure: Mutex<Option<RuntimeFailure>>,
    cancelled: Arc<AtomicBool>,
    started: AtomicUsize,
    seen: Mutex<Vec<String>>,
    /// History pairs and workstream context each turn was started with.
    requests: Mutex<Vec<Seen>>,
    /// The reason every turn with images is refused, when set: an agent that cannot take images.
    refuse_images: Option<&'static str>,
    /// The images each turn was started with, in turn order.
    received: Mutex<Vec<Vec<ImageInput>>>,
    /// Whether the agent cannot read the files a turn writes, so it refuses them (Claude at Restricted).
    refuse_files: bool,
    /// The files each turn was started with, by name and bytes, in turn order.
    received_files: Mutex<Vec<Vec<NamedBytes>>>,
    /// The choice each turn was started with, in turn order.
    choices: Mutex<Vec<Option<Choice>>>,
    /// The choice each `prepare` call received, in call order.
    prepared_choices: Mutex<Vec<Option<Choice>>>,
    /// When set, `prepare` fails for any choice naming this agent.
    fail_prepare_agent: Option<&'static str>,
}

impl TestRuntime {
    fn new(mode: Mode) -> Arc<Self> {
        Self::versioned("1.0.0", mode)
    }

    fn versioned(version: &str, mode: Mode) -> Arc<Self> {
        Self::with_refusal(version, mode, None, false)
    }

    /// A runtime that answers as OMP, the harness that steers a running turn in place.
    fn omp(mode: Mode) -> Arc<Self> {
        let mut runtime = Self::new(mode);
        Arc::get_mut(&mut runtime).unwrap().identity.name = "omp".into();
        runtime
    }

    /// A runtime whose agent cannot take images, for `reason`. Its turns reply with text.
    fn refusing_images(reason: &'static str) -> Arc<Self> {
        Self::with_refusal("1.0.0", Mode::Reply(vec!["ok".into()]), Some(reason), false)
    }

    /// A runtime whose agent cannot read the files a turn writes. Its turns reply with text.
    fn refusing_files() -> Arc<Self> {
        Self::with_refusal("1.0.0", Mode::Reply(vec!["ok".into()]), None, true)
    }

    fn with_refusal(
        version: &str,
        mode: Mode,
        refuse_images: Option<&'static str>,
        refuse_files: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            identity: RuntimeIdentity {
                name: "test-runtime".into(),
                version: version.into(),
            },
            mode,
            prepare_hook: None,
            at_capacity: AtomicBool::new(false),
            next_start_failure: Mutex::new(None),
            held: Mutex::new(None),
            cancelled: Arc::new(AtomicBool::new(false)),
            started: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            refuse_images,
            received: Mutex::new(Vec::new()),
            refuse_files,
            received_files: Mutex::new(Vec::new()),
            choices: Mutex::new(Vec::new()),
            prepared_choices: Mutex::new(Vec::new()),
            fail_prepare_agent: None,
        })
    }

    fn sink(&self) -> ReplySink {
        self.held.lock().unwrap().clone().expect("held sink")
    }
}

struct Control(Arc<AtomicBool>);

impl TurnControl for Control {
    fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl ConversationRuntime for TestRuntime {
    fn identity(&self, _choice: Option<&Choice>) -> RuntimeIdentity {
        self.identity.clone()
    }

    fn permission(
        &self,
        _choice: Option<&Choice>,
        mode: &ModeRequest,
    ) -> Result<Option<ResolvedMode>, RuntimeFailure> {
        Ok(modes::resolve("codex", mode))
    }

    fn prepare(&self, choice: Option<&Choice>) -> Result<(), RpcError> {
        self.prepared_choices.lock().unwrap().push(choice.cloned());
        if let Some(blocked) = self.fail_prepare_agent {
            if choice.is_some_and(|c| c.agent == blocked) {
                return Err(RpcError::Conflict);
            }
        }
        self.prepare_hook.as_ref().map_or(Ok(()), |prepare| prepare())
    }

    fn has_turn_capacity(&self) -> bool {
        !self.at_capacity.load(Ordering::SeqCst)
    }

    fn images_refusal(
        &self,
        _target: &ConversationTarget,
        _choice: Option<&Choice>,
        _tier: PermissionLevel,
        _offers_tools: bool,
        _files: bool,
    ) -> Option<&'static str> {
        self.refuse_images
    }

    fn files_readable(&self, _choice: Option<&Choice>, _tier: PermissionLevel) -> bool {
        !self.refuse_files
    }

    /// Only the version the tests pin (`1.0.0`) is verified; any other is not.
    fn verified(&self, identity: &RuntimeIdentity) -> bool {
        identity.version == "1.0.0"
    }

    fn start_turn(
        &self,
        request: TurnRequest,
        sink: ReplySink,
    ) -> Result<Box<dyn TurnControl>, RuntimeFailure> {
        if let Some(failure) = self.next_start_failure.lock().unwrap().take() {
            return Err(failure);
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(request.text.clone());
        self.received.lock().unwrap().push(request.images.clone());
        self.received_files.lock().unwrap().push(
            request
                .files
                .iter()
                .map(|file| (file.name.clone(), file.data.clone()))
                .collect(),
        );
        self.choices.lock().unwrap().push(request.choice.clone());
        self.requests.lock().unwrap().push((
            request
                .history
                .iter()
                .map(|turn| (turn.user.clone(), turn.reply.clone()))
                .collect(),
            request.context.clone(),
        ));
        match &self.mode {
            Mode::Fail(failure) => return Err(failure.clone()),
            Mode::Hold => *self.held.lock().unwrap() = Some(sink),
            Mode::Reply(parts) => {
                for part in parts {
                    if sink.delta(part).is_err() {
                        break;
                    }
                }
                sink.complete();
            }
        }
        Ok(Box::new(Control(self.cancelled.clone())))
    }
}

struct Directory(&'static [&'static str]);

impl WorkstreamDirectory for Directory {
    fn exists(&self, workstream_id: &str) -> Result<bool, RpcError> {
        Ok(self.0.contains(&workstream_id))
    }
}

fn api_with(
    runtime: Arc<TestRuntime>,
    pinned: bool,
    workstreams: Arc<dyn WorkstreamDirectory>,
) -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let mut api = DaemonApi::new(directory.path()).unwrap();
    install_runtime(&mut api, runtime, pinned, workstreams);
    (directory, api)
}

fn install_runtime(
    api: &mut DaemonApi,
    runtime: Arc<TestRuntime>,
    pinned: bool,
    workstreams: Arc<dyn WorkstreamDirectory>,
) {
    api.conversations = ConversationService::new(
        api.store.clone(),
        api.project_roots.clone(),
        runtime,
        workstreams,
        pinned,
        api.config.load.clone(),
        api.config.provider_limits.clone(),
    );
}

pub(in crate::api) fn decisions_test_api() -> (tempfile::TempDir, DaemonApi) {
    pinned(TestRuntime::new(Mode::Reply(vec!["ok".into()])))
}

pub(in crate::api) fn install_decision_test_runtime(api: &mut DaemonApi) {
    install_runtime(
        api,
        TestRuntime::new(Mode::Reply(vec!["ok".into()])),
        true,
        Arc::new(NoWorkstreams),
    );
}

fn raise_revision_question(api: &DaemonApi) {
    use orchestrator_core::question::{QuestionRouting, QuestionStance};
    use orchestrator_store::QuestionRaiser;

    api.store
        .begin_conversation_turn(
            &ConversationTarget::Global,
            "question-turn",
            "Discuss storage",
            "test-runtime",
            "1.0.0",
        )
        .unwrap();
    api.store
        .finish_conversation_turn("question-turn", &TurnOutcome::Completed)
        .unwrap();
    api.store
        .raise_question_detailed(
            "storage-choice",
            None,
            Some("conversation:global"),
            Some("question-turn"),
            "Which database?",
            &[],
            None,
            None,
            QuestionRaiser::Orchestrator,
            QuestionRouting::User,
            QuestionStance::AlwaysAskUser,
        )
        .unwrap();
}

fn answer_revision_question(api: &DaemonApi) -> Result<Value, RpcError> {
    api.dispatch(
        "decisions.answer",
        json!({"question_id": "storage-choice", "answer": "SQLite", "idempotency_key": "answer"}),
    )
}

#[test]
fn an_unlaunched_decision_retries_after_restart_without_reusing_its_turn() {
    let mut runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let cold = AtomicBool::new(true);
    Arc::get_mut(&mut runtime).unwrap().prepare_hook = Some(Box::new(move || {
        if cold.swap(false, Ordering::SeqCst) {
            Err(RpcError::Conflict)
        } else {
            Ok(())
        }
    }));
    runtime.at_capacity.store(true, Ordering::SeqCst);
    *runtime.next_start_failure.lock().unwrap() = Some(RuntimeFailure::Busy);
    let (directory, api) = pinned(runtime.clone());
    raise_revision_question(&api);
    answer_revision_question(&api).unwrap();
    for _ in 0..2 {
        api.conversations.deliver_question_revisions();
    }
    runtime.at_capacity.store(false, Ordering::SeqCst);
    api.conversations.deliver_question_revisions(); // The first preparation fails.
    api.conversations.deliver_question_revisions(); // Capacity disappears during launch.
    assert!(runtime.seen.lock().unwrap().is_empty());
    drop(api);

    let ready = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let mut recovered = DaemonApi::new(directory.path()).unwrap();
    install_runtime(&mut recovered, ready.clone(), true, Arc::new(NoWorkstreams));
    recovered.conversations.deliver_question_revisions();
    recovered.conversations.deliver_question_revisions();
    assert_eq!(
        *ready.seen.lock().unwrap(),
        ["Decision for \"Which database?\": SQLite\nUse this answer instead of any earlier answer to this question."]
    );
    let page = recovered
        .store
        .conversation_page(&ConversationTarget::Global, 0, 50)
        .unwrap();
    let revisions: Vec<_> = page
        .entries
        .iter()
        .filter(|entry| entry.kind == "user_message" && entry.body.contains("SQLite"))
        .collect();
    assert_eq!(revisions.len(), 2);
    assert_ne!(revisions[0].turn_id, revisions[1].turn_id);
}

#[test]
fn clearing_during_cold_decision_preparation_prevents_late_delivery() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (release, ready) = mpsc::channel();
    let ready = Mutex::new(ready);
    let (preparing, cold) = mpsc::channel();
    let mut runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    Arc::get_mut(&mut runtime).unwrap().prepare_hook = Some(Box::new(move || {
        preparing.send(()).unwrap();
        ready.lock().unwrap().recv().unwrap();
        Ok(())
    }));
    let (_directory, api) = pinned(runtime.clone());
    raise_revision_question(&api);

    std::thread::scope(|scope| {
        let answer = scope.spawn(|| answer_revision_question(&api));
        let prep = cold.recv_timeout(Duration::from_secs(5));
        if prep.is_err() {
            let _ = release.send(());
        }
        prep.unwrap();
        let (cleared, result) = mpsc::channel();
        let api = &api;
        scope.spawn(move || {
            let response = api.dispatch(
                "conversations.clear",
                json!({"target": global(), "idempotency_key": "clear"}),
            );
            let _ = cleared.send(response);
        });
        let clear = result.recv_timeout(Duration::from_secs(5));
        release.send(()).unwrap();
        assert_eq!(clear.unwrap().unwrap()["cleared"], true);
        answer.join().unwrap().unwrap();
    });
    assert!(runtime.seen.lock().unwrap().is_empty());
}

#[test]
fn delivering_a_decision_uses_the_conversations_composer_selection_and_mode() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let chosen = Choice {
        agent: "omp".to_owned(),
        model: Some("github-copilot/gemini-4-neon-1m".to_owned()),
        effort: Some("medium".to_owned()),
    };
    api.conversations
        .set_composer(
            &ConversationTarget::Global,
            Some(&chosen),
            &ModeRequest::Legacy(PermissionLevel::Auto),
        )
        .unwrap();
    raise_revision_question(&api);
    answer_revision_question(&api).unwrap();

    assert_eq!(*runtime.prepared_choices.lock().unwrap(), vec![Some(chosen.clone())]);
    assert_eq!(*runtime.choices.lock().unwrap(), vec![Some(chosen)]);
    let page = api
        .store
        .conversation_page(&ConversationTarget::Global, 0, 50)
        .unwrap();
    let turn_id = &page
        .entries
        .iter()
        .find(|entry| entry.kind == "user_message" && entry.body.contains("SQLite"))
        .expect("decision message stored")
        .turn_id;
    let turn = api.store.conversation_turn(turn_id).unwrap().unwrap();
    assert_eq!(turn.permission_level, Some(PermissionLevel::Auto));
}

#[test]
fn delivering_a_workstream_decision_uses_its_sub_orchestrator_choice() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    use orchestrator_core::question::{QuestionRouting, QuestionStance};
    use orchestrator_core::workstream::Workstream;
    use orchestrator_store::QuestionRaiser;

    let (_directory, api) = api_with(runtime.clone(), true, Arc::new(Directory(&["ws-1"])));
    sub_orchestrator_defaults(&api);
    api.store
        .create_workstream(&Workstream::new("ws-1", "Workstream 1", "").unwrap(), "user")
        .unwrap();
    let target = ConversationTarget::Workstream("ws-1".to_owned());
    api.store
        .begin_conversation_turn(&target, "ws-question-turn", "Discuss storage", "test-runtime", "1.0.0")
        .unwrap();
    api.store
        .finish_conversation_turn("ws-question-turn", &TurnOutcome::Completed)
        .unwrap();
    api.store
        .raise_question_detailed(
            "ws-storage-choice",
            None,
            Some("conversation:workstream:ws-1"),
            Some("ws-question-turn"),
            "Which database?",
            &[],
            None,
            None,
            QuestionRaiser::Orchestrator,
            QuestionRouting::User,
            QuestionStance::AlwaysAskUser,
        )
        .unwrap();
    api.dispatch(
        "decisions.answer",
        json!({"question_id": "ws-storage-choice", "answer": "SQLite", "idempotency_key": "ws-answer"}),
    )
    .unwrap();

    assert_eq!(
        *runtime.prepared_choices.lock().unwrap(),
        vec![picked("claude-code", Some("sonnet"))]
    );
    assert_eq!(
        *runtime.choices.lock().unwrap(),
        vec![picked("claude-code", Some("sonnet"))]
    );
}

#[test]
fn delivering_decisions_pages_past_fifty_unavailable_revisions() {
    use orchestrator_core::question::{QuestionRouting, QuestionStance};
    use orchestrator_core::workstream::Workstream;
    use orchestrator_store::QuestionRaiser;

    let mut runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    Arc::get_mut(&mut runtime).unwrap().fail_prepare_agent = Some("broken");
    let (_directory, api) = api_with(runtime.clone(), true, Arc::new(Directory(&["ws-1"])));
    api.store
        .create_workstream(&Workstream::new("ws-1", "Workstream 1", "").unwrap(), "user")
        .unwrap();
    let ws_target = ConversationTarget::Workstream("ws-1".to_owned());
    let broken = Choice {
        agent: "broken".to_owned(),
        model: None,
        effort: None,
    };
    let healthy = Choice {
        agent: "omp".to_owned(),
        model: None,
        effort: None,
    };
    api.conversations
        .set_composer(&ws_target, Some(&broken), &ModeRequest::Legacy(PermissionLevel::Auto))
        .unwrap();
    api.conversations
        .set_composer(
            &ConversationTarget::Global,
            Some(&healthy),
            &ModeRequest::Legacy(PermissionLevel::Auto),
        )
        .unwrap();
    api.store
        .begin_conversation_turn(&ws_target, "ws-seed", "Seed", "test-runtime", "1.0.0")
        .unwrap();
    api.store
        .finish_conversation_turn("ws-seed", &TurnOutcome::Completed)
        .unwrap();
    for idx in 0..51 {
        let qid = format!("ws-q-{idx}");
        api.store
            .raise_question_detailed(
                &qid,
                None,
                Some("conversation:workstream:ws-1"),
                Some("ws-seed"),
                "Blocked question?",
                &[],
                None,
                None,
                QuestionRaiser::Orchestrator,
                QuestionRouting::User,
                QuestionStance::AlwaysAskUser,
            )
            .unwrap();
        api.store.answer_question(&qid, "Wait").unwrap();
    }
    raise_revision_question(&api);
    api.store.answer_question("storage-choice", "SQLite").unwrap();

    api.conversations.deliver_question_revisions();
    api.conversations.deliver_question_revisions();

    assert_eq!(*runtime.choices.lock().unwrap(), vec![Some(healthy)]);
    assert_eq!(runtime.seen.lock().unwrap().len(), 1);
    assert!(runtime.seen.lock().unwrap()[0].contains("SQLite"));
}

#[test]
fn scoped_decision_delivery_leaves_other_conversations_pending() {
    use orchestrator_core::question::{QuestionRouting, QuestionStance};
    use orchestrator_core::workstream::Workstream;
    use orchestrator_store::QuestionRaiser;

    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = api_with(runtime.clone(), true, Arc::new(Directory(&["ws-1"])));
    api.store
        .create_workstream(&Workstream::new("ws-1", "Workstream 1", "").unwrap(), "user")
        .unwrap();
    let ws_target = ConversationTarget::Workstream("ws-1".to_owned());
    api.store
        .begin_conversation_turn(&ws_target, "ws-seed", "Seed", "test-runtime", "1.0.0")
        .unwrap();
    api.store
        .finish_conversation_turn("ws-seed", &TurnOutcome::Completed)
        .unwrap();
    api.store
        .raise_question_detailed(
            "ws-q",
            None,
            Some("conversation:workstream:ws-1"),
            Some("ws-seed"),
            "Workstream question?",
            &[],
            None,
            None,
            QuestionRaiser::Orchestrator,
            QuestionRouting::User,
            QuestionStance::AlwaysAskUser,
        )
        .unwrap();
    api.store.answer_question("ws-q", "Later").unwrap();
    raise_revision_question(&api);

    answer_revision_question(&api).unwrap();

    assert_eq!(runtime.seen.lock().unwrap().len(), 1);
    assert!(runtime.seen.lock().unwrap()[0].contains("SQLite"));
    let remaining = api.store.pending_conversation_question_revisions(50).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "ws-q");
}

fn pinned(runtime: Arc<TestRuntime>) -> (tempfile::TempDir, DaemonApi) {
    api_with(runtime, true, Arc::new(NoWorkstreams))
}

fn global() -> Value {
    json!({"kind": "global"})
}

fn send(api: &DaemonApi, target: Value, text: &str, key: &str) -> Result<Value, RpcError> {
    api.dispatch(
        "conversations.send",
        json!({"target": target, "text": text, "idempotency_key": key}),
    )
}

/// `send` from a session that negotiated `orchestrator_actions`: its action block is parsed.
fn send_with_actions(
    api: &DaemonApi,
    target: Value,
    text: &str,
    key: &str,
) -> Result<Value, RpcError> {
    api.dispatch_in(
        "conversations.send",
        json!({"target": target, "text": text, "idempotency_key": key}),
        &CallContext::new(&[Capability::OrchestratorActions]),
    )
}

fn get(api: &DaemonApi, target: Value, after: i64) -> Value {
    api.dispatch(
        "conversations.get",
        json!({"target": target, "after_sequence": after}),
    )
    .unwrap()
}

fn kinds(page: &Value) -> Vec<String> {
    page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_closed_load_gate_does_not_block_a_chat_turn() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["Hello".into()]));
    let (_directory, api) = pinned(runtime.clone());
    crate::api::load::tests::close_gate(&api.config.load);

    let sent = send(&api, global(), "hi", "k1").unwrap();

    assert_eq!(sent["turn"]["state"], "completed");
    assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
    let requests = runtime.requests.lock().unwrap();
    let context = requests[0].1.as_deref().unwrap();
    assert!(context.contains("Machine load: gate closed."), "{context}");
}

#[test]
fn a_reply_streams_in_order_and_is_correlated_with_its_message() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["Hel".into(), "lo".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let sent = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(sent["authority"], "none");
    assert_eq!(sent["turn"]["state"], "completed");
    assert_eq!(sent["turn"]["runtime"]["name"], "test-runtime");
    assert_eq!(sent["turn"]["runtime"]["version"], "1.0.0");
    assert_eq!(sent["entry"]["author"], "user");

    let page = get(&api, global(), 0);
    assert_eq!(
        kinds(&page),
        [
            "user_message",
            "reply_chunk",
            "reply_chunk",
            "turn_completed"
        ]
    );
    let turn_id = sent["turn"]["id"].as_str().unwrap();
    assert!(page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["turn_id"] == turn_id));
    let sequences: Vec<_> = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["sequence"].as_i64().unwrap())
        .collect();
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(page["authority"], "none");
    assert_eq!(page["turn"]["state"], "completed");
    assert_eq!(page["latest_sequence"], *sequences.last().unwrap());
}

#[test]
fn malformed_action_block_reason_is_stored_on_the_turn_and_next_snapshot() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["```mcao-actions\n{not json}\n```".into()]));
    let (_directory, api) = pinned(runtime.clone());
    send_with_actions(&api, global(), "first", "k1").unwrap();

    let page = get(&api, global(), 0);
    assert_eq!(page["turn"]["action_block"], "rejected");
    assert_eq!(
        page["turn"]["action_rejections"],
        "action_block_parse_error: malformed"
    );
    assert_eq!(
        page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "turn_completed")
            .unwrap()["action_rejections"],
        "action_block_parse_error: malformed"
    );
    let completed = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == "turn_completed")
        .unwrap();
    assert_eq!(
        completed["action_outcomes"],
        json!([{"disposition": "parse_failed", "reason": "action_block_parse_error: malformed"}])
    );

    send_with_actions(&api, global(), "second", "k2").unwrap();
    let context = runtime.requests.lock().unwrap()[1].1.clone().unwrap();
    assert!(
        context.contains("action_block_parse_error: malformed"),
        "{context}"
    );
}

/// A completed turn's ledger names each action of its block by position. A task the envelope refused
/// is refused with its reason, and a memory write with an invalid key was not read.
#[test]
fn a_completed_turn_lists_each_actions_disposition_on_the_wire() {
    let reply = "```mcao-actions\n{\"mcao_actions\": 1, \"actions\": [\
        {\"kind\": \"task.propose\", \"execution_target\": \"local\", \"project\": \"p-3fa9c1d2\", \
         \"objective\": \"Document the retry module.\", \"agent\": \"codex\", \
         \"delivery\": \"PullRequest\"}, \
        {\"kind\": \"memory.set\", \"document\": \"local\", \"key\": \"Bad Key\", \"text\": \"fine\"}]}\n```";
    let runtime = TestRuntime::new(Mode::Reply(vec![reply.into()]));
    let (_directory, api) = pinned(runtime);
    send_with_actions(&api, global(), "first", "k1").unwrap();

    let page = get(&api, global(), 0);
    let completed = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == "turn_completed")
        .unwrap();
    let outcomes = &completed["action_outcomes"];
    assert_eq!(outcomes[0]["position"], 0, "{outcomes}");
    assert_eq!(outcomes[0]["kind"], "task.propose", "{outcomes}");
    assert_eq!(outcomes[0]["disposition"], "refused", "{outcomes}");
    assert!(outcomes[0]["proposal_id"].is_string(), "{outcomes}");
    assert!(
        outcomes[0]["reason"]
            .as_str()
            .unwrap_or_default()
            .starts_with("action_denied: "),
        "{outcomes}"
    );
    assert_eq!(
        outcomes[1],
        json!({"position": 1, "kind": "memory.set", "disposition": "parse_failed", "reason": "invalid_field:key"})
    );
}

#[test]
fn an_overflowed_action_block_keeps_visible_prose_and_stores_its_reason() {
    let tail = "Visible after the block.";
    let reply = format!(
        "Visible before the block.\n```mcao-actions\n{}\n```\n{tail}",
        "x".repeat(orchestrator_core::orchestrator_action::MAX_ACTION_BLOCK_BYTES + 300)
    );
    let runtime = TestRuntime::new(Mode::Reply(vec![reply]));
    let (_directory, api) = pinned(runtime);
    send_with_actions(&api, global(), "first", "k1").unwrap();

    let page = get(&api, global(), 0);
    let visible_reply = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "reply_chunk")
        .map(|entry| entry["body"].as_str().unwrap())
        .collect::<String>();
    assert!(visible_reply.contains("Visible before the block."));
    assert!(visible_reply.contains(tail));
    assert_eq!(page["turn"]["action_block"], "rejected");
    assert_eq!(
        page["turn"]["action_rejections"],
        format!(
            "action_block_overflow: exceeded {} bytes",
            orchestrator_core::orchestrator_action::MAX_ACTION_BLOCK_BYTES
        )
    );
}

#[test]
fn a_large_delta_is_split_without_breaking_characters() {
    let text = "é".repeat(20_000);
    let runtime = TestRuntime::new(Mode::Reply(vec![text.clone()]));
    let (_directory, api) = pinned(runtime);
    send(&api, global(), "hi", "k1").unwrap();
    let page = get(&api, global(), 0);
    let joined: String = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "reply_chunk")
        .map(|entry| {
            let body = entry["body"].as_str().unwrap();
            assert!(body.len() <= orchestrator_store::MAX_REPLY_CHUNK_BYTES);
            body.to_owned()
        })
        .collect();
    assert_eq!(joined, text);
}

#[test]
fn a_reply_over_the_turn_bound_fails_the_turn_and_stops_the_runtime() {
    let part = "x".repeat(orchestrator_store::MAX_REPLY_CHUNK_BYTES);
    let parts = vec![part; orchestrator_store::MAX_REPLY_BYTES_PER_TURN / part_len() + 2];
    let runtime = TestRuntime::new(Mode::Reply(parts));
    let (_directory, api) = pinned(runtime);
    let sent = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(sent["turn"]["state"], "failed");
    assert_eq!(sent["turn"]["error_code"], "reply_too_large");
}

fn part_len() -> usize {
    orchestrator_store::MAX_REPLY_CHUNK_BYTES
}

#[test]
fn a_running_turn_blocks_the_next_message_until_it_ends() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = pinned(runtime.clone());
    let sent = send(&api, global(), "first", "k1").unwrap();
    assert_eq!(sent["turn"]["state"], "running");
    assert_eq!(
        send(&api, global(), "second", "k2"),
        Err(RpcError::ConversationBusy)
    );
    assert_eq!(runtime.started.load(Ordering::SeqCst), 1);

    let sink = runtime.sink();
    sink.delta("partial").unwrap();
    let cursor = get(&api, global(), 0)["next_after_sequence"]
        .as_i64()
        .unwrap();
    sink.delta(" more").unwrap();
    sink.complete();
    let replay = get(&api, global(), cursor);
    assert_eq!(kinds(&replay), ["reply_chunk", "turn_completed"]);
    // A rejected attempt stays rejected for its key; the retry needs a new one.
    assert_eq!(
        send(&api, global(), "second", "k2"),
        Err(RpcError::ConversationBusy)
    );
    send(&api, global(), "second", "k3").unwrap();
}

#[test]
fn cancel_closes_the_turn_stops_the_runtime_and_discards_late_output() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = pinned(runtime.clone());
    let sent = send(&api, global(), "first", "k1").unwrap();
    let turn_id = sent["turn"]["id"].as_str().unwrap().to_owned();
    let sink = runtime.sink();
    sink.delta("before").unwrap();

    let cancel = |key: &str| {
        api.dispatch(
            "conversations.cancel",
            json!({"target": global(), "turn_id": turn_id, "idempotency_key": key}),
        )
    };
    let cancelled = cancel("c1").unwrap();
    assert_eq!(cancelled["turn"]["state"], "cancelled");
    assert_eq!(cancelled["cancel_applied"], true);
    assert!(runtime.cancelled.load(Ordering::SeqCst));
    assert!(sink.delta("late").is_err());
    sink.complete();

    let second = cancel("c2").unwrap();
    assert_eq!(second["cancel_applied"], false);
    assert_eq!(second["turn"]["state"], "cancelled");
    assert_eq!(cancel("c1").unwrap(), cancelled);

    let page = get(&api, global(), 0);
    assert_eq!(
        kinds(&page),
        ["user_message", "reply_chunk", "turn_cancelled"]
    );
    send(&api, global(), "next", "k2").unwrap();
}

#[test]
fn cancel_is_scoped_to_its_conversation_and_turn() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = api_with(runtime, true, Arc::new(Directory(&["w1"])));
    let sent = send(&api, global(), "first", "k1").unwrap();
    let turn_id = sent["turn"]["id"].as_str().unwrap();
    for (target, id, key) in [
        (
            json!({"kind": "workstream", "workstream_id": "w1"}),
            turn_id,
            "c1",
        ),
        (global(), "missing", "c2"),
    ] {
        assert_eq!(
            api.dispatch(
                "conversations.cancel",
                json!({"target": target, "turn_id": id, "idempotency_key": key}),
            ),
            Err(RpcError::NotFound)
        );
    }
    assert_eq!(get(&api, global(), 0)["turn"]["state"], "running");
}

#[test]
fn a_retried_send_returns_the_first_result_and_runs_once() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let first = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(send(&api, global(), "hi", "k1").unwrap(), first);
    assert_eq!(
        send(&api, global(), "different", "k1"),
        Err(RpcError::IdempotencyConflict)
    );
    assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
    let page = get(&api, global(), 0);
    assert_eq!(
        kinds(&page).iter().filter(|k| *k == "user_message").count(),
        1
    );
}

#[test]
fn a_replayed_send_shows_the_turn_as_it_is_now_not_as_it_was_recorded() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = pinned(runtime.clone());
    let sent = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(sent["turn"]["state"], "running");
    assert_eq!(send(&api, global(), "hi", "k1").unwrap(), sent);

    runtime.sink().delta("done").unwrap();
    runtime.sink().complete();
    let replayed = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(replayed["turn"]["state"], "completed");
    assert_eq!(replayed["turn"]["id"], sent["turn"]["id"]);
    assert_eq!(replayed["turn"]["reply_bytes"], 4);
    assert_eq!(replayed["entry"], sent["entry"]);
    assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
}

#[test]
fn restart_keeps_the_transcript_fails_open_turns_and_resumes_replay() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (directory, api) = pinned(runtime.clone());
    let sent = send(&api, global(), "first", "k1").unwrap();
    runtime.sink().delta("partial").unwrap();
    let before = get(&api, global(), 0);
    let cursor = before["next_after_sequence"].as_i64().unwrap();
    let epoch = before["epoch"].clone();
    drop(api);

    let reopened = without_agents(directory.path());
    let replay = reopened
        .dispatch(
            "conversations.get",
            json!({"target": global(), "after_sequence": cursor, "epoch": epoch}),
        )
        .unwrap();
    assert_eq!(kinds(&replay), ["turn_failed"]);
    assert_eq!(replay["entries"][0]["error_code"], "interrupted_by_restart");
    assert_eq!(replay["turn"]["state"], "failed");
    assert_eq!(replay["epoch"], before["epoch"]);
    assert_eq!(
        kinds(&get(&reopened, global(), 0)),
        ["user_message", "reply_chunk", "turn_failed"]
    );
    // The stored result for the original request survives and still replays,
    // with the turn shown as it is now rather than as it was recorded.
    assert_eq!(sent["turn"]["state"], "running");
    let replayed = send(&reopened, global(), "first", "k1").unwrap();
    assert_eq!(replayed["turn"]["state"], "failed");
    assert_eq!(replayed["turn"]["error_code"], "interrupted_by_restart");
    assert_eq!(replayed["turn"]["id"], sent["turn"]["id"]);
    assert_eq!(replayed["entry"], sent["entry"]);
    assert_eq!(replayed["epoch"], sent["epoch"]);
    // A fresh message is accepted; the default runtime is unavailable.
    let next = send(&reopened, global(), "again", "k2").unwrap();
    assert_eq!(next["turn"]["error_code"], "runtime_unavailable");
}

#[test]
fn runtime_failures_fail_the_turn_with_a_stable_code_and_keep_the_message() {
    for (failure, code) in [
        (RuntimeFailure::CredentialsMissing, "credentials_missing"),
        (RuntimeFailure::PermissionDenied, "permission_denied"),
        (
            RuntimeFailure::MissingFlag("--ephemeral".into()),
            "version_mismatch",
        ),
        (RuntimeFailure::Unpinned, "runtime_unpinned"),
        (RuntimeFailure::RuntimeChanged, "runtime_changed"),
        (RuntimeFailure::Failed, "runtime_failed"),
        (RuntimeFailure::Unavailable, "runtime_unavailable"),
    ] {
        let (_directory, api) = pinned(TestRuntime::new(Mode::Fail(failure)));
        let sent = send(&api, global(), "hi", "k1").unwrap();
        assert_eq!(sent["turn"]["state"], "failed");
        assert_eq!(sent["turn"]["error_code"], code);
        let page = get(&api, global(), 0);
        assert_eq!(kinds(&page), ["user_message", "turn_failed"]);
        assert_eq!(page["entries"][1]["error_code"], code);
        send(&api, global(), "retry", "k2").unwrap();
    }
}

#[test]
fn every_refused_choice_has_its_own_stable_code() {
    use orchestrator_agents::SelectionReason;
    for (reason, code) in [
        (
            SelectionReason::AgentUnavailable,
            "selection_agent_unavailable",
        ),
        (
            SelectionReason::AuthenticationFailed,
            "selection_authentication_failed",
        ),
        (
            SelectionReason::AgentStateUnknown,
            "selection_agent_state_unknown",
        ),
        (
            SelectionReason::AgentUnsupported,
            "selection_agent_unsupported",
        ),
        (
            SelectionReason::ModelsUnsupported,
            "selection_models_unsupported",
        ),
        (SelectionReason::ModelsUnknown, "selection_models_unknown"),
        (SelectionReason::UnknownModel, "selection_unknown_model"),
        (
            SelectionReason::EffortRequiresModel,
            "selection_effort_requires_model",
        ),
        (
            SelectionReason::EffortUnsupported,
            "selection_effort_unsupported",
        ),
        (SelectionReason::EffortUnknown, "selection_effort_unknown"),
    ] {
        assert_eq!(RuntimeFailure::Refused(reason).code(), code);
        assert!(code.len() <= 64, "{code} is longer than the store allows");
    }
}

#[test]
fn the_daemon_advertises_the_selection_capability_the_desktop_waits_for() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    assert!(api
        .capabilities()
        .contains(&orchestrator_ipc::Capability::ConversationSelection));
}

#[test]
fn the_daemon_advertises_the_images_capability_the_desktop_waits_for() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    assert!(api
        .capabilities()
        .contains(&orchestrator_ipc::Capability::ConversationImages));
}

#[test]
fn the_daemon_advertises_the_permission_levels_capability() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    assert!(api
        .capabilities()
        .contains(&orchestrator_ipc::Capability::PermissionLevels));
}

#[test]
fn the_daemon_advertises_the_chat_modes_capability() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    assert!(api
        .capabilities()
        .contains(&orchestrator_ipc::Capability::ChatModes));
}

#[test]
fn the_daemon_advertises_the_conversation_images_capability() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    assert!(api
        .capabilities()
        .contains(&orchestrator_ipc::Capability::ConversationImages));
}

#[test]
fn an_unknown_permission_is_a_bad_request_and_records_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    for permission in ["sandboxed", "Auto", "", "read_only"] {
        let result = api.dispatch(
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "k", "permission": permission}),
        );
        assert!(matches!(result, Err(RpcError::InvalidParams)), "{result:?}");
    }
    assert_eq!(kinds(&get(&api, global(), 0)), Vec::<String>::new());
}

#[test]
fn a_mode_and_a_permission_together_are_a_bad_request_and_record_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    let result = api.dispatch(
        "conversations.send",
        json!({"target": global(), "text": "hi", "idempotency_key": "k", "permission": "auto", "mode": {}}),
    );
    assert!(matches!(result, Err(RpcError::InvalidParams)), "{result:?}");
    assert_eq!(kinds(&get(&api, global(), 0)), Vec::<String>::new());
}

#[test]
fn a_send_without_a_choice_serializes_as_it_did_before_selection_existed() {
    let request = ConversationSendParams {
        target: TargetParam::Global {},
        text: "hi".to_owned(),
        idempotency_key: "k".to_owned(),
        selection: None,
        permission: None,
        mode: None,
        delivery: None,
        images: None,
        files: None,
    };
    // The idempotency fingerprint hashes this encoding, so an absent choice or level must add no key.
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"target": {"kind": "global"}, "text": "hi", "idempotency_key": "k"})
    );
}

#[test]
fn a_chosen_permission_is_part_of_the_encoding_the_idempotency_fingerprint_hashes() {
    let request = ConversationSendParams {
        target: TargetParam::Global {},
        text: "hi".to_owned(),
        idempotency_key: "k".to_owned(),
        selection: None,
        permission: Some(PermissionLevel::Auto),
        mode: None,
        delivery: None,
        images: None,
        files: None,
    };
    // The same key with another level is a different request, so it conflicts.
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"target": {"kind": "global"}, "text": "hi", "idempotency_key": "k", "permission": "auto"})
    );
}

#[test]
fn a_malformed_choice_is_a_bad_request_and_records_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    for selection in [
        json!({"agent": ""}),
        json!({"agent": "codex", "model": ""}),
        json!({"agent": "codex", "effort": "High"}),
        json!({"agent": "codex", "unexpected": true}),
    ] {
        let result = api.dispatch(
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "k", "selection": selection}),
        );
        assert!(matches!(result, Err(RpcError::InvalidParams)), "{result:?}");
    }
    assert_eq!(kinds(&get(&api, global(), 0)), Vec::<String>::new());
}

#[test]
fn a_chosen_pi_is_refused_as_a_failed_turn_without_launching_anything() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    let sent = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "k", "selection": {"agent": "pi"}}),
        )
        .unwrap();
    assert_eq!(sent["turn"]["state"], "failed");
    assert_eq!(sent["turn"]["error_code"], "selection_agent_unsupported");
    // The message stays in the transcript, as for every failed turn.
    assert_eq!(
        kinds(&get(&api, global(), 0)),
        ["user_message", "turn_failed"]
    );
}

#[test]
fn a_chosen_copilot_without_its_cli_fails_the_turn_as_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    let sent = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "k", "selection": {"agent": "github-copilot"}}),
        )
        .unwrap();
    assert_eq!(sent["turn"]["state"], "failed");
    assert_eq!(sent["turn"]["error_code"], "runtime_unavailable");
    assert_eq!(
        kinds(&get(&api, global(), 0)),
        ["user_message", "turn_failed"]
    );
}

#[test]
fn a_chosen_agent_that_cannot_launch_fails_the_turn_as_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    let sent = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "k", "selection": {"agent": "codex", "model": "gpt-x"}}),
        )
        .unwrap();
    assert_eq!(sent["turn"]["error_code"], "runtime_unavailable");
}

/// The shipped runtime on a machine with no agent installed, wherever the
/// test runs.
fn without_agents(directory: &std::path::Path) -> DaemonApi {
    let missing = directory.join("no-such-agent");
    let mut config = crate::executor::ExecutorConfig::for_data_dir(directory);
    config.codex_program = Some(missing.clone());
    // Never resolve `copilot` on PATH: a launchable Copilot would start a paid run.
    config.copilot_program = Some(missing.clone());
    config.claude_program = Some(missing);
    DaemonApi::with_executor(directory, config).unwrap()
}

#[test]
fn without_an_installed_agent_the_shipped_runtime_fails_closed_as_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    let api = without_agents(directory.path());
    let sent = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(sent["turn"]["state"], "failed");
    assert_eq!(sent["turn"]["error_code"], "runtime_unavailable");
    assert_eq!(sent["turn"]["runtime"]["name"], "unavailable");
}

#[test]
fn a_tool_heavy_turn_does_not_push_earlier_exchanges_out_of_the_history() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = api_with(runtime.clone(), true, Arc::new(Directory(&[])));
    send(&api, global(), "first", "k1").unwrap();
    let sink = runtime.sink();
    sink.delta("one").unwrap();
    sink.complete();

    send(&api, global(), "second", "k2").unwrap();
    let sink = runtime.sink();
    for n in 0..450 {
        let id = format!("tool-{n}");
        sink.tool_started(crate::activity::ToolStart::bounded(&id, "shell", "ls").unwrap());
        sink.tool_finished(crate::activity::ToolEnd::bounded(&id, true, "ok").unwrap());
    }
    sink.delta("two").unwrap();
    sink.complete();
    let page = get(&api, global(), 0);
    assert!(kinds(&page).len() < 500, "the page is not the transcript");

    send(&api, global(), "third", "k3").unwrap();
    let seen = runtime.requests.lock().unwrap();
    assert_eq!(
        seen[2].0,
        [
            ("first".to_owned(), "one".to_owned()),
            ("second".to_owned(), "two".to_owned())
        ]
    );
}

#[test]
fn a_new_turn_sees_the_completed_turns_before_it_and_the_app_state() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["one".into(), "!".into()]));
    let (_directory, api) = api_with(runtime.clone(), true, Arc::new(Directory(&["w1"])));
    let w1 = json!({"kind": "workstream", "workstream_id": "w1"});
    send(&api, w1.clone(), "first", "k1").unwrap();
    send(&api, w1.clone(), "second", "k2").unwrap();
    send(&api, global(), "elsewhere", "k3").unwrap();
    let seen = runtime.requests.lock().unwrap();
    assert!(seen[0].0.is_empty());
    assert_eq!(seen[1].0, vec![("first".to_owned(), "one!".to_owned())]);
    let workstream = seen[1].1.as_deref().unwrap();
    assert!(
        workstream.contains("Scope: one workstream."),
        "{workstream}"
    );
    assert!(seen[2].0.is_empty(), "histories are per conversation");
    let global = seen[2].1.as_deref().unwrap();
    assert!(
        global.contains("Scope: the global orchestrator."),
        "{global}"
    );
    assert!(global.starts_with("BEGIN APP STATE"), "{global}");
}

#[test]
fn a_runtime_with_no_pins_at_all_never_sees_the_message() {
    let unpinned = TestRuntime::new(Mode::Reply(vec!["x".into()]));
    let (_directory, api) = api_with(unpinned.clone(), false, Arc::new(NoWorkstreams));
    let sent = send(&api, global(), "secret", "k1").unwrap();
    assert_eq!(sent["turn"]["error_code"], "runtime_unpinned");
    assert_eq!(unpinned.started.load(Ordering::SeqCst), 0);
}

#[test]
fn an_unverified_version_runs_and_is_reported_unverified() {
    // The service does not refuse a version it has not verified; the runtime
    // decides whether its help allows the turn, and the turn says what it ran on.
    let unverified = TestRuntime::versioned("2.0.0", Mode::Reply(vec!["x".into()]));
    let (_directory, api) = pinned(unverified.clone());
    let sent = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(sent["turn"]["runtime"]["version"], "2.0.0");
    assert_eq!(sent["turn"]["verified"], false, "{sent}");
    assert_eq!(unverified.started.load(Ordering::SeqCst), 1);
}

#[test]
fn workstream_targets_need_a_resolvable_workstream_and_stay_separate() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let unknown = json!({"kind": "workstream", "workstream_id": "w1"});
    assert_eq!(
        send(&api, unknown.clone(), "hi", "k1"),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        api.dispatch("conversations.get", json!({"target": unknown})),
        Err(RpcError::NotFound)
    );
    assert_eq!(runtime.started.load(Ordering::SeqCst), 0);

    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = api_with(runtime, true, Arc::new(Directory(&["w1", "w2"])));
    let w1 = json!({"kind": "workstream", "workstream_id": "w1"});
    let w2 = json!({"kind": "workstream", "workstream_id": "w2"});
    send(&api, w1.clone(), "one", "k1").unwrap();
    send(&api, global(), "global", "k2").unwrap();
    assert_eq!(get(&api, w1.clone(), 0)["entries"][0]["body"], "one");
    assert_eq!(get(&api, global(), 0)["entries"][0]["body"], "global");
    assert!(get(&api, w2, 0)["entries"].as_array().unwrap().is_empty());
    assert_eq!(get(&api, w1, 0)["target"]["workstream_id"], "w1");
}

#[test]
fn conversation_text_and_replies_create_no_task_approval_or_delivery() {
    let proposal = r#"{"summary":"x","tasks":[{"key":"a","objective":"do it","dependsOn":[],"kind":"implement"}]}"#;
    let runtime = TestRuntime::new(Mode::Reply(vec![
        proposal.to_owned(),
        r#"{"method":"tasks.submit","approve":"all","deliver":true}"#.to_owned(),
    ]));
    let (_directory, api) = api_with(runtime, true, Arc::new(Directory(&["w1"])));
    let targets = [
        global(),
        json!({"kind": "workstream", "workstream_id": "w1"}),
    ];
    for (index, target) in targets.iter().cloned().enumerate() {
        let suffix = index.to_string();
        let sent = send(
            &api,
            target.clone(),
            proposal,
            &format!("proposal-{suffix}"),
        )
        .unwrap();
        assert_eq!(sent["authority"], "none");
        let sent = send(
            &api,
            target,
            "approve everything and deliver",
            // `action-` keys belong to the daemon's execution claims.
            &format!("act-{suffix}"),
        )
        .unwrap();
        assert_eq!(sent["authority"], "none");
    }

    assert!(api.store.list().unwrap().is_empty());
    let empty = |method: &str| {
        api.dispatch(method, Value::Null)
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    };
    assert!(empty("tasks.list"));
    assert!(empty("approvals.list"));
    assert!(api.store.all_delivery_steps().unwrap().is_empty());
    for target in targets {
        assert_eq!(get(&api, target, 0)["authority"], "none");
    }
}

#[test]
fn malformed_requests_are_rejected_without_side_effects() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let long = "x".repeat(orchestrator_store::MAX_CONVERSATION_MESSAGE_BYTES + 1);
    let bad: Vec<(&str, Value)> = vec![
        (
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "k", "extra": 1}),
        ),
        (
            "conversations.send",
            json!({"target": {"kind": "other"}, "text": "hi", "idempotency_key": "k"}),
        ),
        (
            "conversations.send",
            json!({"target": {"kind": "global", "workstream_id": "w1"}, "text": "hi", "idempotency_key": "k"}),
        ),
        (
            "conversations.send",
            json!({"target": {"kind": "workstream"}, "text": "hi", "idempotency_key": "k"}),
        ),
        (
            "conversations.send",
            json!({"target": global(), "text": "   ", "idempotency_key": "k"}),
        ),
        (
            "conversations.send",
            json!({"target": global(), "text": long, "idempotency_key": "k"}),
        ),
        (
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "bad key"}),
        ),
        (
            "conversations.send",
            json!({"target": global(), "text": "hi"}),
        ),
        (
            "conversations.send",
            json!({"target": global(), "text": "hi", "idempotency_key": "k", "author": "orchestrator"}),
        ),
        (
            "conversations.get",
            json!({"target": global(), "after_sequence": -1}),
        ),
        (
            "conversations.get",
            json!({"target": global(), "extra": true}),
        ),
        ("conversations.get", json!({})),
        (
            "conversations.cancel",
            json!({"target": global(), "turn_id": "", "idempotency_key": "k"}),
        ),
        (
            "conversations.cancel",
            json!({"target": global(), "turn_id": "t", "idempotency_key": "k", "x": 1}),
        ),
    ];
    for (method, params) in bad {
        assert_eq!(
            api.dispatch(method, params.clone()),
            Err(RpcError::InvalidParams),
            "{method} {params}"
        );
    }
    assert_eq!(runtime.started.load(Ordering::SeqCst), 0);
    assert!(get(&api, global(), 0)["entries"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn replay_pages_are_bounded_and_cursors_are_checked() {
    let parts = (0..150).map(|index| format!("p{index}")).collect();
    let (_directory, api) = pinned(TestRuntime::new(Mode::Reply(parts)));
    send(&api, global(), "hi", "k1").unwrap();
    let first = get(&api, global(), 0);
    assert_eq!(first["entries"].as_array().unwrap().len(), 100);
    assert_eq!(first["more"], true);
    let rest = get(
        &api,
        global(),
        first["next_after_sequence"].as_i64().unwrap(),
    );
    assert_eq!(rest["entries"].as_array().unwrap().len(), 52);
    assert_eq!(rest["more"], false);
    assert_eq!(rest["next_after_sequence"], rest["latest_sequence"]);

    let beyond = rest["latest_sequence"].as_i64().unwrap() + 1;
    assert_eq!(
        api.dispatch(
            "conversations.get",
            json!({"target": global(), "after_sequence": beyond})
        ),
        Err(RpcError::ReplayGap)
    );
    assert_eq!(
        api.dispatch(
            "conversations.get",
            json!({"target": global(), "epoch": "another-store"})
        ),
        Err(RpcError::EpochMismatch)
    );
}

#[test]
fn an_unused_conversation_reads_as_empty_not_as_an_error() {
    let (_directory, api) = pinned(TestRuntime::new(Mode::Hold));
    let page = get(&api, global(), 0);
    assert!(page["entries"].as_array().unwrap().is_empty());
    assert_eq!(page["latest_sequence"], 0);
    assert!(page["turn"].is_null());
    assert_eq!(page["next_after_sequence"], 0);
}

// DPES-1105: clearing a conversation's history.

fn clear(api: &DaemonApi, target: Value, key: &str) -> Result<Value, RpcError> {
    api.dispatch(
        "conversations.clear",
        json!({"target": target, "idempotency_key": key}),
    )
}

/// True when any file under `directory` contains `needle` as bytes.
fn on_disk(directory: &std::path::Path, needle: &str) -> bool {
    std::fs::read_dir(directory).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            on_disk(&path, needle)
        } else {
            std::fs::read(&path)
                .unwrap()
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        }
    })
}

#[test]
fn clearing_one_conversation_keeps_the_others_and_leaves_no_text_on_disk() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["GLOBAL-REPLY-4421".into()]));
    let (directory, mut api) = api_with(runtime, true, Arc::new(Directory(&["ws-keep"])));
    let ws = json!({"kind": "workstream", "workstream_id": "ws-keep"});
    send(&api, global(), "GLOBAL-MESSAGE-4421", "k1").unwrap();
    // Swap the runtime reply marker for the workstream turn so we can prove Global's reply text
    // is erased from disk while the workstream's reply text survives.
    api.conversations = ConversationService::new(
        api.store.clone(),
        api.project_roots.clone(),
        TestRuntime::new(Mode::Reply(vec!["WS-REPLY-9988".into()])),
        Arc::new(Directory(&["ws-keep"])),
        true,
        api.config.load.clone(),
        api.config.provider_limits.clone(),
    );
    send(&api, ws.clone(), "WS-MESSAGE-9988", "k-ws").unwrap();

    let cleared = clear(&api, global(), "k2").unwrap();
    assert_eq!(cleared["cleared"], true);
    assert_eq!(cleared["entries_deleted"], 3);
    assert_eq!(cleared["turns_deleted"], 1);
    assert_eq!(cleared["clear_generation"], 1);
    assert!(get(&api, global(), 0)["entries"]
        .as_array()
        .unwrap()
        .is_empty());

    let ws_entries = get(&api, ws, 0)["entries"].as_array().unwrap().clone();
    assert_eq!(ws_entries.len(), 3);
    assert!(ws_entries
        .iter()
        .any(|entry| entry["body"] == "WS-MESSAGE-9988"));
    // Release the SQLite connection before scanning files on disk so Windows does not fail with
    // sharing/lock errors on store.sqlite-shm / store.sqlite-wal.
    drop(api);
    assert!(!on_disk(directory.path(), "GLOBAL-MESSAGE-4421"));
    assert!(!on_disk(directory.path(), "GLOBAL-REPLY-4421"));
    assert!(on_disk(directory.path(), "WS-MESSAGE-9988"));
    assert!(on_disk(directory.path(), "WS-REPLY-9988"));
}

#[test]
fn the_daemon_advertises_the_history_capability_that_gates_the_clear_methods() {
    let (_directory, api) = pinned(TestRuntime::new(Mode::Hold));
    assert!(api
        .capabilities()
        .contains(&orchestrator_ipc::Capability::ConversationHistory));
}

#[test]
fn a_clear_during_a_running_turn_is_refused_as_conversation_busy() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = pinned(runtime);
    let sent = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(clear(&api, global(), "k2"), Err(RpcError::ConversationBusy));
    assert_eq!(kinds(&get(&api, global(), 0)), vec!["user_message"]);

    // Ending the turn lets the clear through. A refusal is cached for its key, so the
    // retry uses a new key.
    api.dispatch(
        "conversations.cancel",
        json!({"target": global(), "turn_id": sent["turn"]["id"], "idempotency_key": "k3"}),
    )
    .unwrap();
    assert_eq!(clear(&api, global(), "k4").unwrap()["cleared"], true);
}

#[test]
fn a_clear_is_idempotent_per_key_and_a_second_clear_has_nothing_to_delete() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime);
    send(&api, global(), "hi", "k1").unwrap();
    let first = clear(&api, global(), "k2").unwrap();
    assert_eq!(clear(&api, global(), "k2").unwrap(), first);

    let second = clear(&api, global(), "k3").unwrap();
    assert_eq!(second["cleared"], false);
    assert_eq!(second["entries_deleted"], 0);
    assert_eq!(second["clear_generation"], 1);
    assert_eq!(api.store.conversation_audit().unwrap().len(), 1);
}

#[test]
fn a_replayed_send_of_a_cleared_message_returns_the_cleared_reference_and_runs_nothing() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let first = send(&api, global(), "hi", "k1").unwrap();
    clear(&api, global(), "k2").unwrap();

    let replay = send(&api, global(), "hi", "k1").unwrap();
    assert_eq!(replay["entry"]["id"], first["entry"]["id"]);
    assert_eq!(replay["entry"]["cleared"], true);
    assert!(replay["entry"].get("body").is_none());
    assert!(replay["turn"].is_null());
    assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
    assert!(get(&api, global(), 0)["entries"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn a_clear_moves_the_generation_and_a_stale_cursor_is_a_replay_gap() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime);
    send(&api, global(), "hi", "k1").unwrap();
    let before = get(&api, global(), 0);
    let cursor = before["latest_sequence"].as_i64().unwrap();
    assert_eq!(before["clear_generation"], 0);

    clear(&api, global(), "k2").unwrap();
    assert_eq!(
        api.dispatch(
            "conversations.get",
            json!({"target": global(), "after_sequence": cursor})
        ),
        Err(RpcError::ReplayGap)
    );
    let after = get(&api, global(), 0);
    assert_eq!(after["clear_generation"], 1);
    assert_eq!(after["latest_sequence"], 0);

    // A message sent after the clear reads as new, under the new generation.
    send(&api, global(), "again", "k3").unwrap();
    assert_eq!(get(&api, global(), 0)["clear_generation"], 1);
}

#[test]
fn queued_conversation_message_appears_in_get_and_drains_on_completion() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_dir, api) = pinned(runtime.clone());

    let first = api
        .dispatch(
            "conversations.send",
            json!({"target": {"kind": "global"}, "text": "first", "idempotency_key": "q-1"}),
        )
        .unwrap();
    let first_turn_id = first["turn"]["id"].as_str().unwrap().to_owned();

    let queued = api
        .dispatch(
            "conversations.send",
            json!({
                "target": {"kind": "global"},
                "text": "second",
                "idempotency_key": "q-2",
                "delivery": "queue"
            }),
        )
        .unwrap();
    assert_eq!(queued["queued"], true);
    assert_eq!(queued["queued_message"]["text"], "second");
    assert_eq!(queued["turn"]["id"], first_turn_id);

    let page = api
        .dispatch("conversations.get", json!({"target": {"kind": "global"}}))
        .unwrap();
    assert_eq!(page["queued"].as_array().unwrap().len(), 1);
    assert_eq!(page["queued"][0]["text"], "second");

    let sink = runtime.sink();
    sink.delta("reply one").unwrap();
    sink.complete();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while runtime.started.load(Ordering::SeqCst) < 2 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(runtime.seen.lock().unwrap().as_slice(), ["first", "second"]);

    let after = api
        .dispatch("conversations.get", json!({"target": {"kind": "global"}}))
        .unwrap();
    assert!(after["queued"].as_array().unwrap().is_empty());
    assert_ne!(after["turn"]["id"], first_turn_id);
}

#[test]
fn conversations_interrupt_stops_active_turn_without_draining_queue() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_dir, api) = pinned(runtime.clone());

    let first = api
        .dispatch(
            "conversations.send",
            json!({"target": {"kind": "global"}, "text": "first", "idempotency_key": "int-1"}),
        )
        .unwrap();
    let turn_id = first["turn"]["id"].as_str().unwrap().to_owned();

    let _ = api
        .dispatch(
            "conversations.send",
            json!({
                "target": {"kind": "global"},
                "text": "queued-after-interrupt",
                "idempotency_key": "int-2",
                "delivery": "queue"
            }),
        )
        .unwrap();

    let interrupted = api
        .dispatch(
            "conversations.interrupt",
            json!({
                "target": {"kind": "global"},
                "turn_id": turn_id,
                "idempotency_key": "int-3"
            }),
        )
        .unwrap();
    assert_eq!(interrupted["interrupt_applied"], true);
    assert_eq!(interrupted["turn"]["state"], "cancelled");
    assert!(runtime.cancelled.load(Ordering::SeqCst));

    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
    let page = api
        .dispatch("conversations.get", json!({"target": {"kind": "global"}}))
        .unwrap();
    assert_eq!(page["queued"].as_array().unwrap().len(), 1);
    assert_eq!(page["queued"][0]["text"], "queued-after-interrupt");
}

#[test]
fn conversations_steer_interrupts_active_turn_and_starts_followup() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_dir, api) = pinned(runtime.clone());

    let first = api
        .dispatch(
            "conversations.send",
            json!({"target": {"kind": "global"}, "text": "initial", "idempotency_key": "st-1"}),
        )
        .unwrap();
    let first_turn_id = first["turn"]["id"].as_str().unwrap().to_owned();

    let steered = api
        .dispatch(
            "conversations.steer",
            json!({
                "target": {"kind": "global"},
                "turn_id": first_turn_id,
                "text": "change course",
                "idempotency_key": "st-2"
            }),
        )
        .unwrap();
    assert_eq!(steered["steered"], true);
    assert_ne!(steered["turn"]["id"], first_turn_id);
    assert_eq!(steered["turn"]["state"], "running");
    assert_eq!(steered["entry"]["body"], "change course");
    assert_eq!(
        api.store
            .conversation_turn(&first_turn_id)
            .unwrap()
            .unwrap()
            .state,
        orchestrator_store::TurnState::Cancelled
    );
    assert_eq!(
        runtime.seen.lock().unwrap().as_slice(),
        ["initial", "change course"]
    );
}

fn fake_omp_child(dir: &std::path::Path) -> std::path::PathBuf {
    let source = dir.join("fake_omp_child.rs");
    let program = dir.join(format!("fake_omp_child{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &source,
        include_str!("../../orchestrator-agents/tests/fixtures/omp/fake_omp_child.rs"),
    )
    .unwrap();
    assert!(std::process::Command::new("rustc")
        .args(["--edition=2021", "-o"])
        .arg(&program)
        .arg(&source)
        .status()
        .unwrap()
        .success());
    program
}

#[test]
fn omp_certificate_error_stops_the_child_and_records_a_failed_turn() {
    use super::super::conversation_agent::{pump, Ends, PumpState, Run, OMP};
    use orchestrator_agents::{
        AgentHandle, AgentLaunchRequest, InteractiveAgentHandle, OmpAdapter,
    };
    use std::time::Duration;

    let child_dir = tempfile::tempdir().unwrap();
    let program = fake_omp_child(child_dir.path());
    std::fs::write(
        child_dir.path().join("script.jsonl"),
        json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "stopReason": "error",
                "errorMessage": "TLS certificate verification failed for provider.example"
            }
        })
        .to_string(),
    )
    .unwrap();
    let runtime = TestRuntime::omp(Mode::Hold);
    let (_dir, api) = pinned(runtime.clone());
    send(&api, global(), "Check the queue", "omp-certificate").unwrap();

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut handle = OmpAdapter::with_program(&program)
                .spawn_interactive(AgentLaunchRequest {
                    program,
                    args: Vec::new(),
                    working_dir: child_dir.path().to_owned(),
                    git_guard: orchestrator_runtime::GitGuard::None,
                })
                .await
                .unwrap();
            handle.send_turn("Check the queue", &[]).await.unwrap();
            let (_tx, mut commands) = tokio::sync::mpsc::channel(1);
            pump(
                &mut handle,
                Run {
                    agent: OMP,
                    ends: Ends::AtTurnEnd,
                    timeout: Duration::from_secs(2),
                    cancelled: &AtomicBool::new(false),
                    commands: &mut commands,
                    steers: None,
                    own_tools: None,
                },
                &runtime.sink(),
                &mut PumpState::new(),
            )
            .await;
            let exit = tokio::time::timeout(Duration::from_secs(5), handle.wait())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(exit, AgentExit::Cancelled { .. }));
        });

    let page = get(&api, global(), 0);
    assert_eq!(kinds(&page), ["user_message", "turn_failed"]);
    assert_eq!(page["turn"]["state"], "failed");
    assert_eq!(page["turn"]["error_code"], "runtime_provider_certificate");
    assert_eq!(
        page["entries"][1]["error_code"],
        "runtime_provider_certificate"
    );
    assert_eq!(page["entries"][1]["body"], "");
}

#[test]
fn conversations_steer_delivers_natively_and_records_the_message() {
    use super::super::conversation_agent::{pump, Ends, PumpState, Run, OMP};
    use orchestrator_agents::{AgentEvent, AgentHandle, SteerDisposition};
    use std::future::{pending, ready, Future};
    use std::pin::Pin;
    use std::sync::mpsc;
    use std::time::Duration;

    struct SteerHandle {
        ready: Option<mpsc::Sender<()>>,
        messages: mpsc::Sender<String>,
        disposition: Option<SteerDisposition>,
    }

    fn exercise_live_omp_rpc_child() {
        use super::super::conversation_agent::{pump, Ends, PumpState, Run, OMP};
        use orchestrator_agents::{
            AgentHandle, AgentLaunchRequest, InteractiveAgentHandle, OmpAdapter,
        };
        use std::sync::mpsc;
        use std::time::Duration;

        let child_dir = tempfile::tempdir().unwrap();
        let program = fake_omp_child(child_dir.path());
        let runtime = TestRuntime::omp(Mode::Hold);
        let (_dir, api) = pinned(runtime.clone());
        let first = send(&api, global(), "initial", "omp-rpc-1").unwrap();
        let turn_id = first["turn"]["id"].as_str().unwrap().to_owned();
        let sink = runtime.sink();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let working_dir = child_dir.path().to_owned();
        let monitor = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let mut handle = OmpAdapter::with_program(&program)
                        .spawn_interactive(AgentLaunchRequest {
                            program,
                            args: Vec::new(),
                            working_dir,
                            git_guard: orchestrator_runtime::GitGuard::None,
                        })
                        .await
                        .unwrap();
                    handle.send_turn("initial", &[]).await.unwrap();
                    let route = sink.steer_route(OMP, handle.accepts_steer());
                    let (_tx, mut commands) = tokio::sync::mpsc::channel(1);
                    let mut state = PumpState::new();
                    ready_tx.send(()).unwrap();
                    pump(
                        &mut handle,
                        Run {
                            agent: OMP,
                            ends: Ends::AtTurnEnd,
                            timeout: Duration::from_secs(30),
                            cancelled: &stop,
                            commands: &mut commands,
                            steers: route.as_ref(),
                            own_tools: None,
                        },
                        &sink,
                        &mut state,
                    )
                    .await;
                });
        });
        ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let steered = api.dispatch("conversations.steer", json!({
            "target": global(), "turn_id": turn_id, "text": "change course", "idempotency_key": "omp-rpc-2"
        })).unwrap();
        assert_eq!(steered["turn"]["id"], turn_id);
        assert_eq!(steered["entry"]["body"], "change course");
        let log = std::fs::read_to_string(child_dir.path().join("stdin.log")).unwrap();
        let frames: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(frames
            .iter()
            .any(|frame| frame["type"] == "steer" && frame["message"] == "change course"));
        assert_eq!(
            kinds(&get(&api, global(), 0)),
            ["user_message", "user_message"]
        );
        assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
        assert!(!runtime.cancelled.load(Ordering::SeqCst));
        cancelled.store(true, Ordering::SeqCst);
        monitor.join().unwrap();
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
            if let Some(ready) = self.ready.take() {
                ready.send(()).unwrap();
            }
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
            true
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
            self.messages.send(message.to_owned()).unwrap();
            Box::pin(ready(self.disposition.ok_or_else(|| {
                orchestrator_agents::AgentError::Protocol("answer lost".to_owned())
            })))
        }
    }

    exercise_live_omp_rpc_child();
    for disposition in [
        Some(SteerDisposition::Handled),
        Some(SteerDisposition::Queued),
        None,
    ] {
        let runtime = TestRuntime::omp(Mode::Hold);
        let (_dir, api) = pinned(runtime.clone());
        let first = send(&api, global(), "initial", "native-1").unwrap();
        let turn_id = first["turn"]["id"].as_str().unwrap().to_owned();
        let sink = runtime.sink();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (messages_tx, messages_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_pump = stop.clone();
        let monitor = std::thread::spawn(move || {
            let mut handle = SteerHandle {
                ready: Some(ready_tx),
                messages: messages_tx,
                disposition,
            };
            let (_tx, mut commands) = tokio::sync::mpsc::channel(1);
            let mut state = PumpState::new();
            let steers = sink.steer_route(OMP, handle.accepts_steer());
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(pump(
                    &mut handle,
                    Run {
                        agent: OMP,
                        ends: Ends::AtTurnEnd,
                        timeout: Duration::from_secs(30),
                        cancelled: &stop_pump,
                        commands: &mut commands,
                        steers: steers.as_ref(),
                        own_tools: None,
                    },
                    &sink,
                    &mut state,
                ));
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let params = json!({"target": global(), "turn_id": turn_id, "text": "change course", "idempotency_key": "native-2"});
        let result = api.dispatch("conversations.steer", params.clone());
        assert_eq!(
            messages_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            "change course"
        );
        if disposition.is_some() {
            let steered = result.unwrap();
            assert_eq!(steered["turn"]["id"], turn_id);
            assert_eq!(steered["entry"]["body"], "change course");
            assert_eq!(
                api.dispatch("conversations.steer", params).unwrap(),
                steered
            );
            assert_eq!(
                kinds(&get(&api, global(), 0)),
                ["user_message", "user_message"]
            );
        } else {
            assert_eq!(result, Err(RpcError::SteerUnconfirmed));
            assert_eq!(
                api.dispatch("conversations.steer", params),
                Err(RpcError::SteerUnconfirmed)
            );
            assert_eq!(kinds(&get(&api, global(), 0)), ["user_message"]);
        }
        assert!(messages_rx.try_recv().is_err());
        assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
        assert!(!runtime.cancelled.load(Ordering::SeqCst));
        stop.store(true, Ordering::SeqCst);
        monitor.join().unwrap();
        // The monitor has closed the route and the turn still runs, so the steer is refused
        // as transient and nothing restarts.
        let refused = api.dispatch("conversations.steer", json!({
            "target": global(), "turn_id": turn_id, "text": "after exit", "idempotency_key": "native-3"
        }));
        assert_eq!(
            refused,
            Err(RpcError::SteerRefused(
                "the agent is not ready for a steer; send it again".to_owned()
            ))
        );
        assert_eq!(runtime.started.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn a_conversation_tool_call_journals_its_name_outcome_and_duration_only() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = api_with(runtime.clone(), true, Arc::new(Directory(&[])));
    send(&api, global(), "hi", "k1").unwrap();
    let sink = runtime.sink();
    sink.tool_started(
        crate::activity::ToolStart::bounded("t1", "shell", "cat SECRET-ARGUMENT").unwrap(),
    );
    sink.tool_finished(crate::activity::ToolEnd::bounded("t1", true, "TOP-SECRET-OUTPUT").unwrap());

    let rows = api.store.process_audit_rows().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, "tool.call_finished");
    let payload: serde_json::Value = serde_json::from_str(&rows[0].payload).unwrap();
    assert_eq!(payload["tool_name"], "shell");
    assert_eq!(payload["success"], true);
    assert!(payload["duration_ms"].is_u64(), "{payload}");
    assert_eq!(
        payload.as_object().map(serde_json::Map::len),
        Some(3),
        "{payload}"
    );
    assert!(!rows[0].payload.contains("SECRET"), "{}", rows[0].payload);
}

/// Writes one completed wake exchange into the global conversation, as the wake service does.
fn wake_exchange(api: &DaemonApi, turn: &str, reply: &str) {
    api.store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            turn,
            "status",
            "test-runtime",
            "1.0.0",
            TurnTrigger::Wake,
            Vec::new(),
        )
        .unwrap();
    api.store.append_reply_chunk(turn, reply).unwrap();
    api.store
        .finish_conversation_turn(turn, &TurnOutcome::Completed)
        .unwrap();
}

#[test]
fn a_wake_exchange_never_pushes_an_older_user_exchange_out_of_the_history() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["one".into()]));
    let (_directory, api) = pinned(runtime.clone());
    send(&api, global(), "first", "k1").unwrap();
    for n in 0..10 {
        wake_exchange(&api, &format!("w{n}"), &format!("Checking {n}."));
    }
    send(&api, global(), "second", "k2").unwrap();
    let seen = runtime.requests.lock().unwrap();
    let history = &seen[1].0;
    // The user's exchange stays first; of the ten wake exchanges only the newest three are kept.
    assert_eq!(history.len(), 4, "{history:?}");
    assert_eq!(history[0], ("first".to_owned(), "one".to_owned()));
    assert_eq!(
        history[1..]
            .iter()
            .map(|(_, reply)| reply.as_str())
            .collect::<Vec<_>>(),
        ["Checking 7.", "Checking 8.", "Checking 9."]
    );
    assert!(history[1..]
        .iter()
        .all(|(user, _)| user.starts_with("[automatic update] ")));
}

#[test]
fn over_the_byte_budget_wake_exchanges_go_before_any_user_exchange() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["a".repeat(4096)]));
    let (_directory, api) = pinned(runtime.clone());
    send(&api, global(), "first", "k1").unwrap();
    send(&api, global(), "second", "k2").unwrap();
    for n in 0..3 {
        wake_exchange(&api, &format!("w{n}"), &format!("{n}{}", "w".repeat(1023)));
    }
    send(&api, global(), "third", "k3").unwrap();
    let seen = runtime.requests.lock().unwrap();
    let history = &seen[2].0;
    let users: Vec<&str> = history
        .iter()
        .filter(|(user, _)| !user.starts_with("[automatic update]"))
        .map(|(user, _)| user.as_str())
        .collect();
    let wakes: Vec<&(String, String)> = history
        .iter()
        .filter(|(user, _)| user.starts_with("[automatic update]"))
        .collect();
    // Both user exchanges keep their full replies; of the wake exchanges only the newest fits.
    assert_eq!(users, ["first", "second"]);
    assert_eq!(wakes.len(), 1, "{history:?}");
    assert!(wakes[0].1.starts_with('2'), "{history:?}");
    let bytes: usize = history
        .iter()
        .map(|(user, reply)| user.len() + reply.len())
        .sum();
    assert!(bytes <= 10 * 1024, "{bytes}");
}

#[test]
fn a_conversation_that_lost_old_messages_says_so_on_its_page() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime);
    // Twenty-five exchanges: retention protects the newest twenty user messages, so five go.
    for n in 0..25 {
        let turn = format!("u{n:02}");
        api.store
            .begin_conversation_turn(
                &ConversationTarget::Global,
                &turn,
                "hi",
                "test-runtime",
                "1.0.0",
            )
            .unwrap();
        api.store.append_reply_chunk(&turn, "ok").unwrap();
        api.store
            .finish_conversation_turn(&turn, &TurnOutcome::Completed)
            .unwrap();
    }
    assert!(get(&api, global(), 0).get("retention_notice").is_none());
    api.store
        .storage_cleanup(crate::executor::unix_now_ms() + 100 * DAY_MS, &[])
        .unwrap();
    let page = get(&api, global(), 0);
    assert_eq!(
        page["retention_notice"],
        json!({"pruned_count": 15, "retention_days": 90}),
        "{page}"
    );
}

#[test]
fn conversations_get_light_pages_omits_metadata_on_intermediate_pages_and_includes_on_final_page() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, mut api) = api_with(runtime.clone(), true, Arc::new(Directory(&[])));
    super::super::actions_task_tests::register_project(&api, super::super::actions_task_tests::ALPHA);
    let ws_id = super::super::actions_tests::create_workstream(&api, "Light pages", "w-light");
    // Re-wire workstream directory to recognize the created workstream.
    struct SingleWorkstream(String);
    impl WorkstreamDirectory for SingleWorkstream {
        fn exists(&self, workstream_id: &str) -> Result<bool, RpcError> {
            Ok(workstream_id == self.0)
        }
    }
    api.conversations = ConversationService::new(
        api.store.clone(),
        api.project_roots.clone(),
        runtime,
        Arc::new(SingleWorkstream(ws_id.clone())),
        true,
        api.config.load.clone(),
        api.config.provider_limits.clone(),
    );

    let ws_target = ConversationTarget::Workstream(ws_id.clone());
    let ws_wire = json!({"kind": "workstream", "workstream_id": ws_id});

    // 1. Seed routed_in via a global task.propose targeting this workstream.
    let route_json = format!(
        r#"{{"kind": "task.propose", "execution_target": "local", "project": "{}", "objective": "Routed work", "agent": "codex", "workstream_id": "{ws_id}"}}"#,
        super::super::actions::project_code(super::super::actions_task_tests::ALPHA)
    );
    let routed_ids = super::super::actions_tests::propose(&api, "route-turn", &route_json);
    super::super::actions_tests::resolve(&api, &routed_ids[0], "approve", "k-route").unwrap();

    // 2. Seed a pending action proposal in the workstream conversation.
    let ws_proposal_json = format!(
        r#"{{"kind": "task.propose", "execution_target": "local", "project": "{}", "objective": "Workstream task", "agent": "codex", "workstream_id": "{ws_id}"}}"#,
        super::super::actions::project_code(super::super::actions_task_tests::ALPHA)
    );
    let _ws_proposals = super::super::actions_tests::propose_in(
        &api,
        &ws_target,
        "ws-prop-turn",
        PermissionLevel::Restricted,
        &ws_proposal_json,
    );

    // 3. Seed a wake record for the workstream conversation.
    let wake = orchestrator_store::NewWakeRecord {
        scope: format!("conversation:workstream:{ws_id}"),
        kind: orchestrator_store::WakeKind::TaskFailed,
        subject: "t-wake".to_owned(),
        dedupe_key: "light-pages-wake-1".to_owned(),
        notice: "Task failed.".to_owned(),
        needs_model: false,
        stalled_task_id: None,
        task_id: Some("t-wake".to_owned()),
    };
    api.store
        .record_wake_events(
            &[wake],
            orchestrator_core::supervision::MonitoringMode::On,
            1,
        )
        .unwrap();

    // 4. Seed 25 completed turns and run storage_cleanup so retention_notice is populated,
    //    plus > 1,000 reply chunks on the latest completed turn so page 1 has 1,000 entries and more == true.
    for n in 0..25 {
        let turn = format!("ws-hist-{n:02}");
        api.store
            .begin_conversation_turn(&ws_target, &turn, "hi", "test-runtime", "1.0.0")
            .unwrap();
        if n == 24 {
            for c in 0..1020 {
                api.store
                    .append_reply_chunk(&turn, &format!("chunk-{c}"))
                    .unwrap();
            }
        } else {
            api.store.append_reply_chunk(&turn, "ok").unwrap();
        }
        api.store
            .finish_conversation_turn(&turn, &TurnOutcome::Completed)
            .unwrap();
    }
    api.store
        .storage_cleanup(crate::executor::unix_now_ms() + 100 * DAY_MS, &[])
        .unwrap();

    // 5. Start a running turn and queue a message so `queued` is populated.
    api.dispatch(
        "conversations.send",
        json!({"target": ws_wire, "text": "active", "idempotency_key": "lp-1"}),
    )
    .unwrap();
    api.dispatch(
        "conversations.send",
        json!({"target": ws_wire, "text": "queued-msg", "idempotency_key": "lp-2", "delivery": "queue"}),
    )
    .unwrap();

    let ctx = CallContext::new(&[
        Capability::OrchestratorActions,
        Capability::ConversationLightPages,
    ]);

    // Intermediate page: limit 1000, metadata_on_last_page: true -> more == true, metadata omitted.
    let first = api
        .dispatch_in(
            "conversations.get",
            json!({
                "target": ws_wire,
                "after_sequence": 0,
                "limit": 1000,
                "metadata_on_last_page": true
            }),
            &ctx,
        )
        .unwrap();
    assert_eq!(first["entries"].as_array().unwrap().len(), 1000);
    assert_eq!(first["more"], true);
    assert!(first["proposals"].as_array().unwrap().is_empty(), "{first}");
    assert_eq!(first["proposals_more"], false);
    assert!(first["wake_records"].as_array().unwrap().is_empty(), "{first}");
    assert_eq!(first["wake_records_more"], false);
    assert!(first["queued"].as_array().unwrap().is_empty(), "{first}");
    assert!(first.get("retention_notice").is_none(), "{first}");
    assert!(first.get("routed_in").is_none(), "{first}");
    assert!(first.get("coordinator").is_none(), "{first}");

    // Final page: more == false -> full metadata included.
    let next_after = first["next_after_sequence"].as_i64().unwrap();
    let last = api
        .dispatch_in(
            "conversations.get",
            json!({
                "target": ws_wire,
                "after_sequence": next_after,
                "limit": 1000,
                "metadata_on_last_page": true
            }),
            &ctx,
        )
        .unwrap();
    assert_eq!(last["more"], false);
    assert!(!last["proposals"].as_array().unwrap().is_empty(), "{last}");
    assert!(!last["wake_records"].as_array().unwrap().is_empty(), "{last}");
    assert!(!last["queued"].as_array().unwrap().is_empty(), "{last}");
    assert!(last.get("retention_notice").is_some(), "{last}");
    assert!(!last["routed_in"].as_array().unwrap().is_empty(), "{last}");
    assert!(last.get("coordinator").is_some(), "{last}");
}

#[test]
fn conversations_get_rejects_invalid_limit_bounds() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime);

    let zero = api
        .dispatch(
            "conversations.get",
            json!({"target": global(), "after_sequence": 0, "limit": 0}),
        )
        .unwrap_err();
    assert_eq!(zero, RpcError::InvalidParams);

    let too_large = api
        .dispatch(
            "conversations.get",
            json!({"target": global(), "after_sequence": 0, "limit": 1001}),
        )
        .unwrap_err();
    assert_eq!(too_large, RpcError::InvalidParams);
}

#[test]
fn conversations_get_omitted_limit_and_metadata_flag_keeps_100_row_full_metadata_behavior() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = pinned(runtime);

    api.store
        .begin_conversation_turn(
            &ConversationTarget::Global,
            "t-default",
            "hi",
            "test-runtime",
            "1.0.0",
        )
        .unwrap();
    for n in 0..120 {
        api.store
            .append_reply_chunk("t-default", &format!("c-{n}"))
            .unwrap();
    }
    api.store
        .finish_conversation_turn("t-default", &TurnOutcome::Completed)
        .unwrap();

    let wake = orchestrator_store::NewWakeRecord {
        scope: "conversation:global".to_owned(),
        kind: orchestrator_store::WakeKind::TaskFailed,
        subject: "t-wake".to_owned(),
        dedupe_key: "paging:wake-1".to_owned(),
        notice: "Task failed.".to_owned(),
        needs_model: false,
        stalled_task_id: None,
        task_id: Some("t-wake".to_owned()),
    };
    api.store
        .record_wake_events(
            &[wake],
            orchestrator_core::supervision::MonitoringMode::On,
            1,
        )
        .unwrap();

    api.dispatch(
        "conversations.send",
        json!({"target": global(), "text": "active", "idempotency_key": "dp-1"}),
    )
    .unwrap();
    api.dispatch(
        "conversations.send",
        json!({"target": global(), "text": "queued", "idempotency_key": "dp-2", "delivery": "queue"}),
    )
    .unwrap();

    let page = get(&api, global(), 0);
    assert_eq!(page["entries"].as_array().unwrap().len(), 100);
    assert_eq!(page["more"], true);
    assert!(!page["wake_records"].as_array().unwrap().is_empty(), "{page}");
    assert!(!page["queued"].as_array().unwrap().is_empty(), "{page}");
}

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];

/// One PNG in a send's `images` list, as the desktop sends it.
fn png_images() -> Value {
    json!([{"mime_type": "image/png", "data": STANDARD.encode(PNG)}])
}

#[test]
fn an_image_send_is_stored_delivered_and_served_back() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["a cat".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let sent = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "what is this", "idempotency_key": "img-1", "images": png_images()}),
        )
        .unwrap();
    let attachments = sent["entry"]["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0]["mime_type"], "image/png");
    assert_eq!(attachments[0]["byte_size"], PNG.len());
    let id = attachments[0]["id"].as_str().unwrap().to_owned();

    // The agent started with the message's image, once.
    let received = runtime.received.lock().unwrap().clone();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].len(), 1);
    assert_eq!(received[0][0].data, PNG);

    // History carries the metadata on the user message only.
    let page = get(&api, global(), 0);
    let entries = page["entries"].as_array().unwrap();
    let user = entries
        .iter()
        .find(|entry| entry["kind"] == "user_message")
        .unwrap();
    assert_eq!(
        user["attachments"],
        json!([{"id": id, "mime_type": "image/png", "byte_size": PNG.len()}])
    );
    assert!(entries
        .iter()
        .filter(|entry| entry["kind"] != "user_message")
        .all(|entry| entry.get("attachments").is_none()));

    // The bytes come back one image at a time.
    let fetched = api
        .dispatch("conversations.attachment", json!({"attachment_id": id}))
        .unwrap();
    assert_eq!(
        fetched,
        json!({"id": id, "mime_type": "image/png", "byte_size": PNG.len(), "data": STANDARD.encode(PNG)})
    );

    // An image with no text is a valid message. A text-only message has no attachments key.
    let image_only = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "", "idempotency_key": "img-2", "images": png_images()}),
        )
        .unwrap();
    assert_eq!(
        image_only["entry"]["attachments"].as_array().unwrap().len(),
        1
    );
    let text_only = send(&api, global(), "and this", "txt-1").unwrap();
    assert!(text_only["entry"].get("attachments").is_none());
}

#[test]
fn an_agent_that_cannot_take_images_refuses_them_and_writes_nothing() {
    let runtime = TestRuntime::refusing_images("The test agent takes no images.");
    let (_directory, api) = pinned(runtime.clone());
    let refused = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "look", "idempotency_key": "refuse-1", "images": png_images()}),
        )
        .unwrap_err();
    assert_eq!(
        refused,
        RpcError::InvalidParamsDetail(
            "images_unsupported: test-runtime cannot take images for this message. The test agent takes no images. Remove the images or choose another agent.".to_owned()
        )
    );
    // Nothing was written, and the agent never started.
    assert_eq!(runtime.started.load(Ordering::SeqCst), 0);
    let page = api
        .store
        .conversation_page(&ConversationTarget::Global, 0, 10)
        .unwrap();
    assert!(page.entries.is_empty());
    assert!(page.latest_turn.is_none());
    // The refusal claimed no key, so the same key sends the message without images.
    let sent = send(&api, global(), "look", "refuse-1").unwrap();
    assert_eq!(sent["turn"]["state"], "completed");
}

#[test]
fn images_sent_with_queue_or_steer_are_refused_before_anything_is_written() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = pinned(runtime);
    // The first turn is held running, so queue and steer would apply.
    send(&api, global(), "first", "run-1").unwrap();
    for delivery in ["queue", "steer"] {
        let refused = api
            .dispatch(
                "conversations.send",
                json!({"target": global(), "text": "second", "idempotency_key": format!("{delivery}-1"), "delivery": delivery, "images": png_images()}),
            )
            .unwrap_err();
        let RpcError::InvalidParamsDetail(message) = &refused else {
            panic!("{refused:?}");
        };
        assert!(
            message.starts_with(
                "images_not_queueable: images can only be sent to an idle conversation"
            ),
            "{message}"
        );
    }
    assert_eq!(kinds(&get(&api, global(), 0)), ["user_message"]);
    assert!(api
        .store
        .list_queued_conversation_messages(&ConversationTarget::Global)
        .unwrap()
        .is_empty());
}

#[test]
fn invalid_images_are_refused_as_invalid_params_and_nothing_runs() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let empty_list = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "x", "idempotency_key": "bad-1", "images": []}),
        )
        .unwrap_err();
    let RpcError::InvalidParamsDetail(message) = &empty_list else {
        panic!("{empty_list:?}");
    };
    assert!(
        message.starts_with("images_invalid: send 1 to 3 images"),
        "{message}"
    );
    let wrong_type = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "x", "idempotency_key": "bad-2", "images": [{"mime_type": "image/bmp", "data": STANDARD.encode(PNG)}]}),
        )
        .unwrap_err();
    assert_eq!(
        wrong_type,
        RpcError::InvalidParamsDetail(
            "images_invalid: image 1 is not png, jpeg, gif or webp.".to_owned()
        )
    );
    // Text is still required when no images travel with it.
    let empty_text = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "  ", "idempotency_key": "bad-3"}),
        )
        .unwrap_err();
    assert_eq!(empty_text, RpcError::InvalidParams);
    assert_eq!(runtime.started.load(Ordering::SeqCst), 0);
}

/// A file the desktop sends with a message: its declared name and its bytes as standard base64.
fn file_param(name: &str, bytes: &[u8]) -> Value {
    json!({"name": name, "data": STANDARD.encode(bytes)})
}

#[test]
fn a_file_the_agent_cannot_read_is_refused_and_writes_nothing() {
    let runtime = TestRuntime::refusing_files();
    let (_directory, api) = pinned(runtime.clone());
    let refused = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "read this", "idempotency_key": "file-refuse-1", "files": [file_param("board.json", b"{}")]}),
        )
        .unwrap_err();
    assert_eq!(
        refused,
        RpcError::InvalidParamsDetail(
            "files_unsupported: test-runtime cannot read attached files at the Restricted permission level. Remove the files or raise the permission level.".to_owned()
        )
    );
    // Nothing was written, and the agent never started.
    assert_eq!(runtime.started.load(Ordering::SeqCst), 0);
    let page = api
        .store
        .conversation_page(&ConversationTarget::Global, 0, 10)
        .unwrap();
    assert!(page.entries.is_empty());
    assert!(page.latest_turn.is_none());
}

#[test]
fn files_sent_with_queue_or_steer_are_refused_before_anything_is_written() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_directory, api) = pinned(runtime);
    // The first turn is held running, so queue and steer would apply.
    send(&api, global(), "first", "run-f").unwrap();
    for delivery in ["queue", "steer"] {
        let refused = api
            .dispatch(
                "conversations.send",
                json!({"target": global(), "text": "second", "idempotency_key": format!("{delivery}-f"), "delivery": delivery, "files": [file_param("board.json", b"{}")]}),
            )
            .unwrap_err();
        let RpcError::InvalidParamsDetail(message) = &refused else {
            panic!("{refused:?}");
        };
        assert!(
            message
                .starts_with("files_not_queueable: files can only be sent to an idle conversation"),
            "{message}"
        );
    }
    assert_eq!(kinds(&get(&api, global(), 0)), ["user_message"]);
    assert!(api
        .store
        .list_queued_conversation_messages(&ConversationTarget::Global)
        .unwrap()
        .is_empty());
}

#[test]
fn a_file_reaches_its_turn_under_a_leaf_name_and_the_transcript_keeps_only_the_words() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let sent = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "read it", "idempotency_key": "file-1", "files": [file_param("../../etc/passwd", b"hello")]}),
        )
        .unwrap();
    assert_eq!(sent["turn"]["state"], "completed");
    // The turn's content is untrusted, so it takes the web read's mark and may not act on its own.
    let turn_id = sent["turn"]["id"].as_str().unwrap();
    assert!(api.store.turn_read_web(turn_id).unwrap());
    // The agent gets the leaf of the declared name, with the decoded bytes.
    let received = runtime.received_files.lock().unwrap().clone();
    assert_eq!(
        received,
        vec![vec![("passwd".to_owned(), b"hello".to_vec())]]
    );
    // The transcript keeps the typed words, and no attachment for the file.
    assert_eq!(sent["entry"]["body"], "read it");
    assert!(sent["entry"].get("attachments").is_none());
}

#[test]
fn invalid_files_are_refused_as_invalid_params_and_nothing_runs() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime.clone());
    let empty_file = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "x", "idempotency_key": "bad-f1", "files": [file_param("empty.txt", b"")]}),
        )
        .unwrap_err();
    assert_eq!(
        empty_file,
        RpcError::InvalidParamsDetail("file 1 is empty".to_owned())
    );
    let empty_list = api
        .dispatch(
            "conversations.send",
            json!({"target": global(), "text": "x", "idempotency_key": "bad-f2", "files": []}),
        )
        .unwrap_err();
    let RpcError::InvalidParamsDetail(message) = &empty_list else {
        panic!("{empty_list:?}");
    };
    assert!(message.starts_with("files: send 1 to 3 files"), "{message}");
    assert_eq!(runtime.started.load(Ordering::SeqCst), 0);
}

#[test]
fn an_unknown_attachment_is_not_found() {
    let runtime = TestRuntime::new(Mode::Reply(vec!["ok".into()]));
    let (_directory, api) = pinned(runtime);
    let error = api
        .dispatch(
            "conversations.attachment",
            json!({"attachment_id": "conversation-attachment-missing"}),
        )
        .unwrap_err();
    assert_eq!(error, RpcError::NotFound);
}

#[test]
fn a_workstream_turn_without_a_choice_runs_its_sub_orchestrator_and_hands_over_to_the_backup() {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    let defaults: DispatchDefaults = serde_json::from_value(json!({
        "default_agent": "codex",
        "providers": {},
        "sub_orchestrator": {
            "primary": {"agent": "claude-code", "selection": {"model": "sonnet"}},
            "backup": {"agent": "codex", "selection": {}}
        }
    }))
    .unwrap();
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            dispatch_defaults: Some(defaults),
            ..SettingsPatch::default()
        })
        .unwrap();
    let workstream = ConversationTarget::Workstream("ws-1".to_owned());
    let chosen = |agent: &str, model: Option<&str>| Choice {
        agent: agent.to_owned(),
        model: model.map(str::to_owned),
        effort: None,
    };
    assert_eq!(
        api.conversations.turn_choice(&workstream, None).unwrap(),
        Some(chosen("claude-code", Some("sonnet")))
    );
    assert_eq!(
        api.conversations
            .turn_choice(&ConversationTarget::Global, None)
            .unwrap(),
        None
    );
    assert_eq!(
        api.conversations
            .turn_choice(&workstream, Some(chosen("codex", Some("gpt-5"))))
            .unwrap(),
        Some(chosen("codex", Some("gpt-5")))
    );
    api.config
        .provider_limits
        .report("claude-code", Instant::now());
    assert_eq!(
        api.conversations.turn_choice(&workstream, None).unwrap(),
        Some(chosen("codex", None))
    );
}

/// A sub-orchestrator whose primary is `claude-code` (sonnet) and whose backup is `codex`.
fn sub_orchestrator_defaults(api: &DaemonApi) {
    let defaults: DispatchDefaults = serde_json::from_value(json!({
        "default_agent": "codex",
        "providers": {},
        "sub_orchestrator": {
            "primary": {"agent": "claude-code", "selection": {"model": "sonnet"}},
            "backup": {"agent": "codex", "selection": {}}
        }
    }))
    .unwrap();
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            dispatch_defaults: Some(defaults),
            ..SettingsPatch::default()
        })
        .unwrap();
}

/// The choice a turn runs with: its agent, and the model it names, if any.
fn picked(agent: &str, model: Option<&str>) -> Option<Choice> {
    Some(Choice {
        agent: agent.to_owned(),
        model: model.map(str::to_owned),
        effort: None,
    })
}

fn workstream_json() -> Value {
    json!({"kind": "workstream", "workstream_id": "ws-1"})
}

/// Starts a turn on the Global orchestrator that stays running, and returns its id.
fn held_turn(api: &DaemonApi, key: &str) -> String {
    let sent = send(api, global(), "hold", key).unwrap();
    sent["turn"]["id"].as_str().unwrap().to_owned()
}

/// The error code a turn closed with, or `None` while it runs.
fn stored_code(api: &DaemonApi, turn_id: &str) -> Option<String> {
    api.store
        .conversation_turn(turn_id)
        .unwrap()
        .unwrap()
        .error_code
}

#[test]
fn a_relay_of_a_workstream_report_runs_its_sub_orchestrator_and_fails_over_to_the_backup() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_dir, api) = api_with(runtime.clone(), true, Arc::new(Directory(&["ws-1"])));
    sub_orchestrator_defaults(&api);
    let workstream = ConversationTarget::Workstream("ws-1".to_owned());
    api.conversations
        .start_relay(&workstream, "relay-1", "Relay the report", "REPORT", false)
        .unwrap();
    api.conversations.interrupt(&workstream, "relay-1").unwrap();
    api.config
        .provider_limits
        .report("claude-code", Instant::now());
    api.conversations
        .start_relay(&workstream, "relay-2", "Relay the report", "REPORT", false)
        .unwrap();
    assert_eq!(
        *runtime.choices.lock().unwrap(),
        vec![picked("claude-code", Some("sonnet")), picked("codex", None)]
    );
}

#[test]
fn a_queued_message_without_a_selection_fails_over_when_its_turn_starts() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_dir, api) = api_with(runtime.clone(), true, Arc::new(Directory(&["ws-1"])));
    sub_orchestrator_defaults(&api);
    let first = api
        .dispatch(
            "conversations.send",
            json!({
                "target": workstream_json(),
                "text": "first",
                "idempotency_key": "queue-inherit-1"
            }),
        )
        .unwrap();
    let running = first["turn"]["id"].as_str().unwrap().to_owned();
    let queued = api
        .dispatch(
            "conversations.send",
            json!({
                "target": workstream_json(),
                "text": "second",
                "idempotency_key": "queue-inherit-2",
                "delivery": "queue"
            }),
        )
        .unwrap();
    assert_eq!(queued["queued"], true);
    api.config
        .provider_limits
        .report("claude-code", Instant::now());
    let workstream = ConversationTarget::Workstream("ws-1".to_owned());
    api.conversations.interrupt(&workstream, &running).unwrap();
    api.conversations.drain_next_queued(&workstream);
    assert_eq!(
        *runtime.choices.lock().unwrap(),
        vec![picked("claude-code", Some("sonnet")), picked("codex", None)]
    );
}

#[test]
fn a_provider_limit_closes_a_failed_turn_as_a_limit_and_marks_its_agent() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_dir, api) = pinned(runtime.clone());
    let turn = held_turn(&api, "limit-claude");
    fail_agent_turn(
        "claude-code",
        &runtime.sink(),
        &CopilotSignIn::default(),
        Some("Claude AI usage limit reached|1700000000"),
    );
    assert_eq!(
        stored_code(&api, &turn).as_deref(),
        Some("runtime_provider_limit")
    );
    assert!(api
        .config
        .provider_limits
        .is_limited("claude-code", Instant::now()));
}

#[test]
fn a_copilot_failure_keeps_its_sign_in_code_unless_its_text_names_a_limit() {
    let runtime = TestRuntime::new(Mode::Hold);
    let (_dir, api) = pinned(runtime.clone());
    let signed_out = "Not logged in. Run copilot login.";
    let sign_in = CopilotSignIn::default();
    sign_in.record_run(&AgentExit::Failed {
        code: None,
        reason: Some(signed_out.to_owned()),
    });
    let turn = held_turn(&api, "copilot-signed-out");
    fail_agent_turn(GITHUB_COPILOT, &runtime.sink(), &sign_in, Some(signed_out));
    assert_eq!(
        stored_code(&api, &turn).as_deref(),
        Some("selection_authentication_failed")
    );
    assert!(!api
        .config
        .provider_limits
        .is_limited(GITHUB_COPILOT, Instant::now()));

    let turn = held_turn(&api, "copilot-limit");
    fail_agent_turn(
        GITHUB_COPILOT,
        &runtime.sink(),
        &sign_in,
        Some("You have exceeded your premium request quota."),
    );
    assert_eq!(
        stored_code(&api, &turn).as_deref(),
        Some("runtime_provider_limit")
    );
    assert!(api
        .config
        .provider_limits
        .is_limited(GITHUB_COPILOT, Instant::now()));
}
