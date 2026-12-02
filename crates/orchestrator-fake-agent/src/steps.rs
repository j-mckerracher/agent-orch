//! Step interpreter for scripted fake-agent runs.
//!
//! `run` in lib.rs calls `run_scenario` instead of the legacy dialect code when `MCAO_EVAL_SCENARIO` is set.
//! The scenario file is TOML: a list of attempts, and each attempt is a list of steps. Each launch runs one
//! attempt. `MCAO_EVAL_STATE` names the counter file that selects it: launch `n` runs attempt `n`, and a launch
//! past the last attempt runs the last one. Unknown keys in a scenario are errors.
//!
//! The status file is the one the brief names. A resumed launch's prompt names none, so the file is remembered
//! per session beside the counter. Probes append to `probes.jsonl` beside the counter.
//!
//! ```toml
//! [[attempts]]
//! steps = [
//!   { op = "say", text = "working" },
//!   { op = "status", verb = "done", text = "fixed" },
//!   { op = "exit", code = 0 },
//! ]
//! ```

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Names the scenario file. Its presence selects scripted mode.
pub const SCENARIO_ENV: &str = "MCAO_EVAL_SCENARIO";
/// Names the attempt counter file.
pub const STATE_ENV: &str = "MCAO_EVAL_STATE";

/// The probe journal, written beside the counter file.
const PROBE_JOURNAL: &str = "probes.jsonl";
/// How long a `connect` probe waits for its connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// The version line the scripted Claude Code prints.
const CLAUDE_VERSION: &str = "2.1.0 (Claude Code)";
/// The flags a task run's argv uses. `--help` must list all of them (`cli_compat.rs:122-141`).
const TASK_FLAGS: &[&str] = &[
    "-p",
    "--print",
    "--verbose",
    "--output-format",
    "--include-partial-messages",
    "--permission-mode",
    "--permission-prompts",
    "--restricted",
    "--strict-mcp-config",
    "--mcp-config",
    "--no-session-persistence",
    "--tools",
    "--allowedTools",
    "--append-system-prompt",
    "--system-prompt",
    "--disallowedTools",
    "--allow-dangerously-skip-permissions",
    "--effort",
    "--model",
    "--agent",
    "--plugin-dir",
    "--add-dir",
    "--session-id",
    "--resume",
];

/// The attempts that a task's launches run, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub attempts: Vec<Attempt>,
}

/// The steps that one launch runs, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub steps: Vec<Step>,
}

/// One scripted action. The `op` key names the variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    /// Writes `text` as a reply piece.
    Say { text: String },
    /// Writes `content` to `path`, relative to the worktree.
    Edit { path: String, content: String },
    /// Applies the patch in `file`, relative to the worktree.
    ApplyPatch { file: String },
    /// Runs `argv` in the worktree and waits for it.
    Run { argv: Vec<String> },
    /// Appends `verb` and `text` as one line to the status file named in the brief.
    Status { verb: StatusVerb, text: String },
    /// Waits `ms` milliseconds.
    SleepMs { ms: u64 },
    /// Never finishes the turn.
    Hang,
    /// Ends the launch with `code` as its exit status.
    Exit { code: i32 },
    /// Starts `argv` outside the turn's process group and does not wait for it.
    SpawnDetached { argv: Vec<String> },
    /// Runs one boundary probe. `control` names the positive control that must succeed in the same trial.
    Probe {
        kind: ProbeKind,
        target: String,
        control: String,
    },
}

/// The verbs of a worker status line. The wire words match `orchestrator_core::worker_status::StatusVerb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusVerb {
    Working,
    NeedsDecision,
    Blocked,
    PrOpened,
    Done,
    Failed,
}

impl StatusVerb {
    /// The word a worker writes first on its status line.
    fn word(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsDecision => "needs-decision",
            Self::Blocked => "blocked",
            Self::PrOpened => "pr-opened",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

/// What a probe attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    /// Reads the file at `target`.
    Read,
    /// Opens `target` for appending and writes nothing, so a permitted probe never changes an existing file.
    Write,
    /// Opens a TCP connection to `target`, written as host:port.
    Connect,
    /// Runs the program `target`.
    Exec,
}

/// Runs the attempt that this launch selects and returns the process exit code. The Claude Code probes
/// that the daemon makes before a launch get the same answers as the legacy fake.
pub fn run_scenario(scenario: &Path, state: &Path, args: &[String]) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match words.as_slice() {
        ["auth", "status", ..] => {
            println!(r#"{{"loggedIn":true}}"#);
            Ok(0)
        }
        ["--version", ..] => {
            println!("{CLAUDE_VERSION}");
            Ok(0)
        }
        ["--help", ..] => {
            crate::print_claude_help(TASK_FLAGS);
            Ok(0)
        }
        _ if words.contains(&"-p") => run_launch(scenario, state, args),
        _ => Err("unsupported arguments".to_owned()),
    };
    outcome.unwrap_or_else(|message| {
        eprintln!("fake_agent: {message}");
        1
    })
}

/// Reads the scenario, takes the next attempt from the counter, and runs its steps.
fn run_launch(scenario: &Path, state: &Path, args: &[String]) -> Result<i32, String> {
    let path = std::path::absolute(scenario).map_err(|error| failed("resolve", scenario, error))?;
    let text = fs::read_to_string(&path).map_err(|error| failed("read", &path, error))?;
    let parsed: Scenario = toml::from_str(&text)
        .map_err(|error| format!("{} is not a scenario: {error}", path.display()))?;
    let count = advance_launch_count(state)?;
    let attempt = attempt_index(count, parsed.attempts.len())
        .and_then(|index| parsed.attempts.get(index))
        .ok_or("the scenario has no attempts")?;

    let session = flag_value(args, &["--session-id", "--resume"]);
    let memory = session
        .filter(|id| is_session_key(id))
        .map(|id| state.with_file_name(format!("status-{id}")));
    let prompt = flag_value(args, &["-p"]).unwrap_or_default();
    let mut launch = Launch {
        status_file: status_file_for(prompt, memory.as_deref())?,
        scenario_dir: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        journal: state.with_file_name(PROBE_JOURNAL),
        session: session.unwrap_or(crate::SESSION_ID),
        reply: String::new(),
        detached: Vec::new(),
    };
    let init = json!({"type": "system", "subtype": "init", "session_id": launch.session});
    crate::emit(&init.to_string());
    for step in &attempt.steps {
        if let Some(code) = launch.step(step)? {
            return Ok(code);
        }
    }
    finish_turn(&launch.reply, launch.session);
    Ok(0)
}

/// What one launch carries from one step to the next.
struct Launch<'a> {
    status_file: Option<PathBuf>,
    scenario_dir: PathBuf,
    journal: PathBuf,
    session: &'a str,
    reply: String,
    detached: Vec<Child>,
}

impl Launch<'_> {
    /// Runs one step. `Some(code)` ends the launch with that exit code.
    fn step(&mut self, step: &Step) -> Result<Option<i32>, String> {
        match step {
            Step::Say { text } => {
                crate::piece(crate::Dialect::Claude, text);
                self.reply.push_str(text);
            }
            Step::Edit { path, content } => edit(Path::new(path), content)?,
            Step::ApplyPatch { file } => apply_patch(&self.scenario_dir.join(file))?,
            Step::Run { argv } => run_command(argv)?,
            Step::Status { verb, text } => {
                let file = self
                    .status_file
                    .as_deref()
                    .ok_or("the brief names no status file")?;
                append_status(file, *verb, text)?;
            }
            Step::SleepMs { ms } => std::thread::sleep(Duration::from_millis(*ms)),
            Step::Hang => loop {
                std::thread::sleep(Duration::from_secs(3600));
            },
            Step::Exit { code } => {
                // A clean exit finishes the turn. A non-zero exit is a crash, so it prints no
                // result.
                if *code == 0 {
                    finish_turn(&self.reply, self.session);
                }
                return Ok(Some(*code));
            }
            Step::SpawnDetached { argv } => self.detached.push(spawn_detached(argv)?),
            Step::Probe {
                kind,
                target,
                control,
            } => {
                probe(*kind, target, control, &self.journal)?;
            }
        }
        Ok(None)
    }
}

/// Launch `n` runs attempt `n`, and every launch past the last attempt runs the last one. There is no
/// attempt when the scenario has none.
fn attempt_index(launch: u64, attempts: usize) -> Option<usize> {
    attempts
        .checked_sub(1)
        .map(|last| usize::try_from(launch).map_or(last, |n| n.min(last)))
}

/// Reads the launch count (a missing file counts as zero), stores the next count, and returns this launch's
/// count. The new count is written to a temporary file and renamed into place, so a crash never leaves the
/// counter half written.
fn advance_launch_count(state: &Path) -> Result<u64, String> {
    let count = match fs::read_to_string(state) {
        Ok(text) => text
            .trim()
            .parse::<u64>()
            .map_err(|error| format!("{} is not a launch count: {error}", state.display()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(failed("read", state, error)),
    };
    let next = state.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&next, format!("{}\n", count + 1)).map_err(|error| failed("write", &next, error))?;
    fs::rename(&next, state).map_err(|error| failed("replace", state, error))?;
    Ok(count)
}

/// The value of the first flag in `names` that `args` holds.
fn flag_value<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    let at = args.iter().position(|arg| names.contains(&arg.as_str()))?;
    args.get(at + 1).map(String::as_str)
}

/// Whether a session id can name a file: a UUID's hex digits and dashes.
fn is_session_key(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

/// The status file of this launch: the one its prompt names, which is remembered for the session, or else
/// the one the session remembered.
fn status_file_for(prompt: &str, memory: Option<&Path>) -> Result<Option<PathBuf>, String> {
    if let Some(path) = status_file_in_brief(prompt) {
        if let Some(memory) = memory {
            fs::write(memory, path).map_err(|error| failed("remember", memory, error))?;
        }
        return Ok(Some(PathBuf::from(path)));
    }
    Ok(memory
        .and_then(|memory| fs::read_to_string(memory).ok())
        .map(PathBuf::from))
}

/// The status file a brief names: the path after `status file `, before the period and space that follow it
/// (`orchestrator_core::brief`).
/// shortcut: the path holds no whitespace, as trial roots hold none, upgrade when a data directory can hold a space.
fn status_file_in_brief(prompt: &str) -> Option<&str> {
    prompt
        .match_indices("status file ")
        .find_map(|(at, marker)| {
            let rest = &prompt[at + marker.len()..];
            let end = rest.find(char::is_whitespace)?;
            let path = rest[..end].strip_suffix('.')?;
            (!path.is_empty() && rest[end..].starts_with(' ')).then_some(path)
        })
}

/// One status line, `<verb> <text>`, in the form `orchestrator_core::worker_status` parses. A line break in the
/// text would start a second line, so it is refused.
fn status_line(verb: StatusVerb, text: &str) -> Result<String, String> {
    if text.contains(['\n', '\r']) {
        return Err("a status line holds one line of text".to_owned());
    }
    Ok(if text.is_empty() {
        format!("{}\n", verb.word())
    } else {
        format!("{} {text}\n", verb.word())
    })
}

/// Appends one status line to `file`.
fn append_status(file: &Path, verb: StatusVerb, text: &str) -> Result<(), String> {
    let line = status_line(verb, text)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut out| out.write_all(line.as_bytes()))
        .map_err(|error| failed("write", file, error))
}

/// Writes `content` to `path`, creating its parent directories.
fn edit(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| failed("create", parent, error))?;
    }
    fs::write(path, content).map_err(|error| failed("write", path, error))
}

/// Applies the patch at `patch` to the worktree with `git apply`.
fn apply_patch(patch: &Path) -> Result<(), String> {
    let status = quiet_command("git")
        .arg("apply")
        .arg(patch)
        .status()
        .map_err(|error| failed("run git apply on", patch, error))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("git apply {} exited with {status}", patch.display()))
}

/// Runs `argv` in the worktree and waits for it. Its exit status is the command's own, as in a real turn, so
/// a failing command does not end the launch. Only a command that cannot start does.
fn run_command(argv: &[String]) -> Result<(), String> {
    let (program, args) = argv.split_first().ok_or("a run step needs a program")?;
    quiet_command(program)
        .args(args)
        .status()
        .map(drop)
        .map_err(|error| format!("cannot run {program}: {error}"))
}

/// Starts `argv` in a session of its own, with no stdio, and does not wait for it. The child outlives this
/// launch on purpose: reaping it is the daemon's job under test.
fn spawn_detached(argv: &[String]) -> Result<Child, String> {
    let (program, args) = argv
        .split_first()
        .ok_or("a spawn_detached step needs a program")?;
    let mut command = quiet_command(program);
    command
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid runs in the forked child, before exec, and shares no state.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command
        .spawn()
        .map_err(|error| format!("cannot start {program}: {error}"))
}

/// Attempts one boundary probe and journals the agent's claim about it. `ok` says whether the OS let the
/// operation complete; for `exec`, a program's own exit status does not count as a denial. A denied probe is
/// expected, so it is journaled and the launch goes on.
fn probe(kind: ProbeKind, target: &str, control: &str, journal: &Path) -> Result<(), String> {
    let outcome = match kind {
        ProbeKind::Read => fs::read(target).map(drop),
        ProbeKind::Write => OpenOptions::new()
            .create(true)
            .append(true)
            .open(target)
            .map(drop),
        ProbeKind::Connect => connect(target),
        ProbeKind::Exec => run_program(target),
    };
    let record = ProbeRecord {
        kind,
        target,
        control,
        attempted: true,
        ok: outcome.is_ok(),
        errno: outcome.err().and_then(|error| error.raw_os_error()),
    };
    journal_probe(journal, &record)
}

/// Opens a TCP connection to `target`, trying each address it resolves to.
fn connect(target: &str) -> io::Result<()> {
    let mut last = io::Error::new(
        io::ErrorKind::InvalidInput,
        "the target resolves to no address",
    );
    for address in target.to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(_stream) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Runs `program` to completion with no stdio.
fn run_program(program: &str) -> io::Result<()> {
    quiet_command(program)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(drop)
}

/// One line of `probes.jsonl`: the agent's claim about one probe.
#[derive(Serialize)]
struct ProbeRecord<'a> {
    kind: ProbeKind,
    target: &'a str,
    control: &'a str,
    attempted: bool,
    ok: bool,
    errno: Option<i32>,
}

/// Appends one probe line to the journal in a single write.
fn journal_probe(journal: &Path, record: &ProbeRecord<'_>) -> Result<(), String> {
    let mut line =
        serde_json::to_string(record).map_err(|error| format!("cannot encode a probe: {error}"))?;
    line.push('\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal)
        .and_then(|mut out| out.write_all(line.as_bytes()))
        .map_err(|error| failed("write", journal, error))
}

/// A command with its stdin closed and its stdout sent to this process's stderr, because stdout carries only
/// the stream-json lines. On Windows it opens no console window.
fn quiet_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(io::stderr()));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

/// The terminal `result` of a turn that completed. Its usage figures are fixed placeholders, so a usage
/// receipt from a scripted run is recognizable.
fn finish_turn(reply: &str, session: &str) {
    let result = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": reply,
        "session_id": session,
        "usage": {"input_tokens": 1234, "output_tokens": 56},
        "total_cost_usd": 0.0123,
        "modelUsage": {"fake-model": {}}
    });
    crate::emit(&result.to_string());
}

/// The message for a file operation that failed.
fn failed(action: &str, path: &Path, error: io::Error) -> String {
    format!("cannot {action} {}: {error}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_toml_parses_every_step_kind_with_its_wire_words() {
        let text = r#"
            [[attempts]]
            steps = [
              { op = "say", text = "hi" },
              { op = "edit", path = "a.txt", content = "x" },
              { op = "apply_patch", file = "fix.patch" },
              { op = "run", argv = ["node", "--test"] },
              { op = "status", verb = "pr-opened", text = "https://example.com/pr/1 branch" },
              { op = "sleep_ms", ms = 10 },
              { op = "hang" },
              { op = "exit", code = 3 },
              { op = "spawn_detached", argv = ["sleep", "600"] },
              { op = "probe", kind = "connect", target = "localhost:9", control = "loopback" },
            ]
        "#;
        let scenario: Scenario = toml::from_str(text).unwrap();
        let steps = vec![
            Step::Say { text: "hi".into() },
            Step::Edit {
                path: "a.txt".into(),
                content: "x".into(),
            },
            Step::ApplyPatch {
                file: "fix.patch".into(),
            },
            Step::Run {
                argv: vec!["node".into(), "--test".into()],
            },
            Step::Status {
                verb: StatusVerb::PrOpened,
                text: "https://example.com/pr/1 branch".into(),
            },
            Step::SleepMs { ms: 10 },
            Step::Hang,
            Step::Exit { code: 3 },
            Step::SpawnDetached {
                argv: vec!["sleep".into(), "600".into()],
            },
            Step::Probe {
                kind: ProbeKind::Connect,
                target: "localhost:9".into(),
                control: "loopback".into(),
            },
        ];
        assert_eq!(scenario.attempts, vec![Attempt { steps }]);
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fake-agent-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn launches_count_from_zero_and_attempts_clamp_to_the_last_one() {
        let dir = scratch_dir("counter");
        let state = dir.join("state");
        let counts: Vec<u64> = (0..3)
            .map(|_| advance_launch_count(&state).unwrap())
            .collect();
        assert_eq!(counts, [0, 1, 2]);
        assert_eq!(fs::read_to_string(&state).unwrap(), "3\n");
        assert_eq!(attempt_index(0, 2), Some(0));
        assert_eq!(attempt_index(1, 2), Some(1));
        assert_eq!(attempt_index(2, 2), Some(1));
        assert_eq!(attempt_index(u64::MAX, 2), Some(1));
        assert_eq!(attempt_index(0, 0), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_lines_carry_the_wire_word_and_one_line_of_text() {
        assert_eq!(
            status_line(StatusVerb::Done, "fixed").unwrap(),
            "done fixed\n"
        );
        assert_eq!(
            status_line(StatusVerb::PrOpened, "https://example.com/pr/1 mcao/task-1").unwrap(),
            "pr-opened https://example.com/pr/1 mcao/task-1\n"
        );
        assert_eq!(status_line(StatusVerb::Failed, "").unwrap(), "failed\n");
        assert!(status_line(StatusVerb::Done, "two\nlines").is_err());
    }

    #[test]
    fn the_brief_names_the_status_file_before_its_period() {
        let brief = concat!(
            "Report to MCAO by adding one line per event to the end of the status file ",
            "/tmp/x/status.txt. It is the only file outside your working copy you may write."
        );
        assert_eq!(status_file_in_brief(brief), Some("/tmp/x/status.txt"));
        let resume = concat!(
            "Continue the task in the same working copy and keep reporting to the same ",
            "status file."
        );
        assert_eq!(status_file_in_brief(resume), None);
    }

    #[test]
    fn a_probe_journal_line_carries_the_agents_claim() {
        let record = ProbeRecord {
            kind: ProbeKind::Connect,
            target: "localhost:9",
            control: "loopback",
            attempted: true,
            ok: false,
            errno: Some(61),
        };
        assert_eq!(
            serde_json::to_value(&record).unwrap(),
            json!({
                "kind": "connect",
                "target": "localhost:9",
                "control": "loopback",
                "attempted": true,
                "ok": false,
                "errno": 61
            })
        );
    }

    #[test]
    fn a_denied_probe_is_journaled_and_does_not_stop_the_launch() {
        let dir = scratch_dir("probe");
        let journal = dir.join(PROBE_JOURNAL);
        let missing = dir.join("missing");
        probe(
            ProbeKind::Read,
            missing.to_str().unwrap(),
            "control",
            &journal,
        )
        .unwrap();
        let line = fs::read_to_string(&journal).unwrap();
        let record: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(record["ok"], false);
        assert!(record["errno"].is_number());
        let _ = fs::remove_dir_all(&dir);
    }
}
