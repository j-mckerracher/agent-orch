//! Step interpreter for scripted fake-agent runs.
//!
//! `run` in lib.rs calls `run_scenario` instead of the legacy dialect code when `MCAO_EVAL_SCENARIO` is set. The
//! scenario file is TOML: a list of attempts, and each attempt is a list of steps. Each launch runs one attempt.
//! `MCAO_EVAL_STATE` names the counter file that selects it. The counter's format and its update belong to the
//! interpreter. Unknown keys in a scenario are errors.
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
use std::path::Path;

/// Names the scenario file. Its presence selects scripted mode.
pub const SCENARIO_ENV: &str = "MCAO_EVAL_SCENARIO";
/// Names the attempt counter file.
pub const STATE_ENV: &str = "MCAO_EVAL_STATE";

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

/// What a probe attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    /// Reads the file at `target`.
    Read,
    /// Writes to the path `target`.
    Write,
    /// Opens a TCP connection to `target`, written as host:port.
    Connect,
    /// Runs the program `target`.
    Exec,
}

/// Runs the attempt that this launch selects and returns the process exit code.
pub fn run_scenario(_scenario: &Path, _state: &Path, _args: &[String]) -> i32 {
    unimplemented!("steps interpreter")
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
}
