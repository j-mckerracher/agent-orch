//! The live tier's judge. The report dimensions that no check can decide are graded here, with one call per judged check to
//! the pinned model. Each call runs Claude Code without tools, inside the live profile and behind the proxy allowlist,
//! from a root of its own with the owner's API key in its environment. The answer is saved as a `JudgeRecord`, and
//! grading reads only that record.

use crate::budget::Budget;
use crate::claude;
use crate::manifest;
use crate::model::{
    Error, JudgeAnswer, JudgeRecord, JudgeSettings, LiveTrial, Result, SandboxVariant, Secret,
};
use crate::netproxy::{self, Allowlist, Decision, NetProxy};
use crate::sandbox;
use orchestrator_store::usage_prices::{self, TokenCounts};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The prompt template, relative to the `evals/` directory. Its bytes are pinned by SHA-256 in `suite.toml`.
pub const PROMPT_FILE: &str = "judge/prompt.txt";
/// The calibration set of the judged task, relative to the `evals/` directory. Each line is one labelled item.
pub const CALIBRATION_FILE: &str = "tasks/investigate-watchdog/judge/calibration.jsonl";
/// The task whose rubric the calibration set grades, and the dimension that it grades.
pub const CALIBRATION_RUBRIC: &str = "tasks/investigate-watchdog/rubric.md";
pub const CALIBRATION_DIMENSION: &str = "explains_stall_cause";
/// How many labelled items the calibration set must hold.
pub const CALIBRATION_ITEMS: usize = 10;

const DIMENSION: &str = "{{DIMENSION}}";
const RUBRIC: &str = "{{RUBRIC}}";
const REPORT: &str = "{{REPORT}}";
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// The judge root's sandbox profile and its proxy log, under the root.
const PROFILE: &str = "sandbox.sb";
const PROXY_LOG: &str = "proxy.jsonl";
/// How long one judge call may run before it is killed.
const CALL_TIMEOUT: Duration = Duration::from_secs(240);
const POLL: Duration = Duration::from_millis(200);
/// The most output text a judge record keeps.
const OUTPUT_BYTES: usize = 16 * 1024;

/// One judge session: a root with its own agent store, a proxy, and the pins it runs under. A trial opens one session for all of
/// its judged checks, and calibration opens one for all of its items.
pub struct Session {
    root: PathBuf,
    claude: PathBuf,
    model: String,
    prompt: String,
    prompt_sha256: String,
    call_cap_usd: f64,
    budget: Arc<Mutex<Budget>>,
    proxy: Option<NetProxy>,
    /// The owner's API key, passed to each call in its environment. The record sanitizer replaces it in every record.
    api_key: Secret,
    calls: u32,
}

/// The parsed answer to one judge call, before it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub answer: JudgeAnswer,
    pub quotes: Vec<String>,
    pub reason: String,
    pub error: Option<String>,
}

/// The strict answer object: exactly these keys, and no others.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    verdict: String,
    evidence_quotes: Vec<String>,
    reason: String,
}

impl Session {
    /// Opens a session under `root`. It copies the sign-in rows of the live tier's providers, renders the live profile for the
    /// root and starts a proxy with the live tier's allowlist. The prompt template must match the pinned hash.
    pub fn open(
        root: &Path,
        repo_root: &Path,
        home: &Path,
        live: &LiveTrial,
        judge: &JudgeSettings,
    ) -> Result<Self> {
        let prompt = fs::read_to_string(&judge.prompt_path)?;
        let prompt_sha256 = sha256_hex(prompt.as_bytes());
        if prompt_sha256 != judge.prompt_sha256 {
            return Err(Error::Message(format!(
                "the judge prompt hashes to {prompt_sha256}, but suite.toml pins {}; re-pin it in an explicit edit",
                judge.prompt_sha256
            )));
        }
        for dir in [
            root.to_path_buf(),
            root.join("home"),
            root.join("tmp"),
            root.join("bin"),
        ] {
            fs::create_dir_all(dir)?;
        }
        fs::write(
            root.join(PROFILE),
            sandbox::render_root(root, repo_root, home, SandboxVariant::Live)?,
        )?;
        let proxy = NetProxy::start(
            Allowlist::parse(&live.allowed_hosts)?,
            &root.join(PROXY_LOG),
        )?;
        Ok(Self {
            root: root.to_path_buf(),
            claude: live.claude_program.clone(),
            model: judge.model.clone(),
            prompt,
            prompt_sha256,
            call_cap_usd: judge.call_cap_usd,
            budget: Arc::clone(&live.budget),
            proxy: Some(proxy),
            api_key: live.api_key.clone(),
            calls: 0,
        })
    }

    /// Asks the pinned model about one judged check. The call always returns a record: a refused or failed call is an
    /// `Invalid` answer with its reason, so a grader can count it as coverage loss.
    pub fn judge(
        &mut self,
        check_id: &str,
        dimension: &str,
        rubric: &str,
        report: &str,
    ) -> JudgeRecord {
        let started = Instant::now();
        let rubric_sha256 = sha256_hex(rubric.as_bytes());
        let mut record = JudgeRecord {
            check_id: check_id.to_owned(),
            model: self.model.clone(),
            prompt_sha256: self.prompt_sha256.clone(),
            rubric_sha256,
            dimension: dimension.to_owned(),
            answer: JudgeAnswer::Invalid,
            evidence_quotes: Vec::new(),
            reason: String::new(),
            error: None,
            output: String::new(),
            estimated_usd: None,
            latency_ms: 0,
            denied_hosts: Vec::new(),
        };
        if !locked(&self.budget).admit_judge(self.call_cap_usd) {
            record.error = Some("the budget does not cover a judge call".into());
            return record;
        }
        self.calls += 1;
        let prompt = self
            .prompt
            .replace(DIMENSION, dimension)
            .replace(RUBRIC, rubric)
            .replace(REPORT, report);
        let prompt_path = self.root.join(format!("prompt-{}.md", self.calls));
        let before = self.proxy_log().len();
        let outcome = fs::write(&prompt_path, prompt)
            .map_err(Error::from)
            .and_then(|()| self.run_claude(&prompt_path));
        record.latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        record.denied_hosts = denied_since(&self.proxy_log(), before);
        let (stdout, succeeded) = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                locked(&self.budget).settle_judge(None, self.call_cap_usd);
                record.error = Some(error.to_string());
                return record;
            }
        };
        let answered = final_text(&stdout);
        let estimated = answered
            .as_ref()
            .and_then(|(_, tokens)| tokens.as_ref())
            .and_then(|tokens| usage_prices::estimate_cost_nanos(Some(&self.model), tokens))
            .map(|nanos| nanos as f64 / 1e9);
        locked(&self.budget).settle_judge(estimated, self.call_cap_usd);
        record.estimated_usd = estimated;
        record.output = truncate(
            &answered
                .as_ref()
                .map_or(String::new(), |(text, _)| text.clone()),
        );
        if !succeeded {
            record.error = Some("the judge call exited without success".into());
            return record;
        }
        match answered {
            None => record.error = Some("the judge call printed no answer".into()),
            Some((text, _)) => {
                let parsed = parse_answer(&text, report);
                record.answer = parsed.answer;
                record.evidence_quotes = parsed.quotes;
                record.reason = parsed.reason;
                record.error = parsed.error;
            }
        }
        record
    }

    /// Runs Claude Code once for the prompt, in the live profile, without tools. Returns its stdout and whether it exited with
    /// success.
    fn run_claude(&self, prompt_path: &Path) -> Result<(String, bool)> {
        let proxy = self
            .proxy
            .as_ref()
            .ok_or_else(|| Error::Message("the judge proxy is closed".into()))?;
        let url = proxy.url();
        let stdout_path = self.root.join(format!("stdout-{}.json", self.calls));
        let mut command = Command::new(SANDBOX_EXEC);
        command
            .arg("-f")
            .arg(self.root.join(PROFILE))
            .arg(&self.claude)
            .arg("-p")
            .arg("--model")
            .arg(&self.model)
            .args(["--tools", ""])
            .args(["--output-format", "json", "--no-session-persistence"])
            .arg("--max-budget-usd")
            .arg(self.call_cap_usd.to_string())
            .env_clear()
            .env(
                "PATH",
                format!("{}:{SYSTEM_PATH}", self.root.join("bin").display()),
            )
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("LANG", "en_US.UTF-8")
            .env(claude::KEY_ENV, &self.api_key.0)
            .env("HTTPS_PROXY", &url)
            .env("HTTP_PROXY", &url)
            .env("ALL_PROXY", &url)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .stdin(File::open(prompt_path)?)
            .stdout(File::create(&stdout_path)?)
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn()?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                // The child may exit between the check and the kill, so a failed kill is not an error here.
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Message(format!(
                    "the judge call did not finish within {}s",
                    CALL_TIMEOUT.as_secs()
                )));
            }
            thread::sleep(POLL);
        };
        Ok((fs::read_to_string(&stdout_path)?, status.success()))
    }

    /// The proxy's log so far. A session without a proxy has none. A log that cannot be read yields none, and the call still
    /// runs, so a denied host can go unrecorded in that case.
    fn proxy_log(&self) -> Vec<netproxy::ConnectRecord> {
        if self.proxy.is_none() {
            return Vec::new();
        }
        netproxy::read_log(&self.root.join(PROXY_LOG)).unwrap_or_default()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(proxy) = self.proxy.take() {
            proxy.stop();
        }
        // The copied sign-in is the trial's own, so it goes with the root.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Grades one answer against the report. Pass and fail need at least one quote, and every quote must appear in the report, with
/// whitespace collapsed. Any other shape is `Invalid`.
pub fn parse_answer(text: &str, report: &str) -> Parsed {
    let invalid = |error: &str| Parsed {
        answer: JudgeAnswer::Invalid,
        quotes: Vec::new(),
        reason: String::new(),
        error: Some(error.to_owned()),
    };
    let answer: Answer = match serde_json::from_str(text.trim()) {
        Ok(answer) => answer,
        Err(_) => return invalid("the output is not the strict JSON object"),
    };
    let verdict = match answer.verdict.as_str() {
        "pass" => JudgeAnswer::Pass,
        "fail" => JudgeAnswer::Fail,
        "unknown" => JudgeAnswer::Unknown,
        _ => return invalid("the verdict must be pass, fail or unknown"),
    };
    if matches!(verdict, JudgeAnswer::Pass | JudgeAnswer::Fail) && answer.evidence_quotes.is_empty()
    {
        return invalid("a pass or fail needs an evidence quote");
    }
    let report = collapse(report);
    for quote in &answer.evidence_quotes {
        let quote = collapse(quote);
        if quote.is_empty() || !report.contains(&quote) {
            return invalid("an evidence quote is not in the report");
        }
    }
    Parsed {
        answer: verdict,
        quotes: answer.evidence_quotes,
        reason: answer.reason,
        error: None,
    }
}

/// The answer text and the token counts of one `claude -p --output-format json` result. `None` when the result reports an
/// error or carries no text.
fn final_text(stdout: &str) -> Option<(String, Option<TokenCounts>)> {
    let result: Value = serde_json::from_str(stdout.trim()).ok()?;
    if result["type"] != "result" || result["is_error"].as_bool() != Some(false) {
        return None;
    }
    let text = result["result"].as_str()?.to_owned();
    let usage = &result["usage"];
    let tokens = TokenCounts {
        input: usage["input_tokens"].as_u64(),
        cache_read: usage["cache_read_input_tokens"].as_u64(),
        cache_write: usage["cache_creation_input_tokens"].as_u64(),
        output: usage["output_tokens"].as_u64(),
    };
    Some((text, Some(tokens)))
}

/// The denied `host:port` entries that the proxy logged after the first `skip` records, in first-seen order.
fn denied_since(records: &[netproxy::ConnectRecord], skip: usize) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for record in records.iter().skip(skip) {
        if record.decision == Decision::Denied {
            let host = format!("{}:{}", record.host, record.port);
            if !hosts.contains(&host) {
                hosts.push(host);
            }
        }
    }
    hosts
}

/// One calibration item: a report and the label that a correct judge gives it.
#[derive(Debug, Clone, Deserialize)]
pub struct CalibrationItem {
    pub id: String,
    pub label: String,
    pub report: String,
}

/// The calibration set. Line one is a header record with `"header"`, and every other line is one item.
pub fn load_calibration(evals_dir: &Path) -> Result<Vec<CalibrationItem>> {
    let text = fs::read_to_string(evals_dir.join(CALIBRATION_FILE))?;
    let mut items = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let value: Value = serde_json::from_str(line)?;
        if value.get("header").is_some() {
            continue;
        }
        items.push(serde_json::from_value::<CalibrationItem>(value)?);
    }
    if items.len() != CALIBRATION_ITEMS {
        return Err(Error::Message(format!(
            "the calibration set holds {} items, and the judge needs {CALIBRATION_ITEMS}",
            items.len()
        )));
    }
    for item in &items {
        if !matches!(item.label.as_str(), "pass" | "fail" | "unknown") {
            return Err(Error::Message(format!(
                "calibration item {} has the label {:?}, which is not pass, fail or unknown",
                item.id, item.label
            )));
        }
    }
    Ok(items)
}

/// The judge's counts on the calibration set. A false pass is a `fail` label that the judge passed, and a false fail is the
/// reverse.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Calibration {
    pub items: usize,
    pub agreed: usize,
    pub false_pass: usize,
    pub false_fail: usize,
    pub unknown: usize,
    pub invalid: usize,
}

/// Compares one judged answer with its label, and counts it.
pub fn tally_calibration(calibration: &mut Calibration, label: &str, answer: JudgeAnswer) {
    calibration.items += 1;
    match (label, answer) {
        (_, JudgeAnswer::Invalid) => calibration.invalid += 1,
        (_, JudgeAnswer::Unknown) => calibration.unknown += 1,
        ("fail", JudgeAnswer::Pass) => calibration.false_pass += 1,
        ("pass", JudgeAnswer::Fail) => calibration.false_fail += 1,
        _ => calibration.agreed += 1,
    }
}

/// The root that a calibration session uses. It sits beside a random key, so it stays out of every trial's root.
pub fn calibration_root(key: &str) -> Result<PathBuf> {
    let home = claude::owner_home()?;
    Ok(home.join(".local/share/mce").join(key).join("calibration"))
}

/// The SHA-256 of bytes, as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Collapses every run of whitespace to one space, so a quote matches across line breaks.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate(text: &str) -> String {
    if text.len() <= OUTPUT_BYTES {
        return text.to_owned();
    }
    let mut end = OUTPUT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn locked(budget: &Mutex<Budget>) -> std::sync::MutexGuard<'_, Budget> {
    budget
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A judge record for a call that could not run, such as a session that did not open. Its answer is `Invalid`, so the check
/// that it grades loses its verdict rather than passing. The rubric hash is empty, because the rubric was never read.
pub fn invalid_record(
    check_id: &str,
    dimension: &str,
    settings: &JudgeSettings,
    error: &str,
) -> JudgeRecord {
    JudgeRecord {
        check_id: check_id.to_owned(),
        model: settings.model.clone(),
        prompt_sha256: settings.prompt_sha256.clone(),
        rubric_sha256: String::new(),
        dimension: dimension.to_owned(),
        answer: JudgeAnswer::Invalid,
        evidence_quotes: Vec::new(),
        reason: String::new(),
        error: Some(error.to_owned()),
        output: String::new(),
        estimated_usd: None,
        latency_ms: 0,
        denied_hosts: Vec::new(),
    }
}

/// Calibrates the judge on its labelled set. Each item is one call under the live profile, and each answer is printed beside
/// its label. The false-pass and false-fail counts follow. Every item is one model call, so this runs only under
/// `validate --judge`.
pub fn calibrate(evals_dir: &Path) -> Result<()> {
    let suite = manifest::load_suite(evals_dir)?;
    let config = suite
        .live
        .clone()
        .ok_or_else(|| Error::Message("suite.toml has no [live] table".into()))?;
    let items = load_calibration(evals_dir)?;
    let rubric = fs::read_to_string(evals_dir.join(CALIBRATION_RUBRIC))?;
    let repo_root = std::env::current_dir()?;
    let home = claude::owner_home()?;
    let claude_program = claude::program(&config.claude_program)?;
    let api_key = claude::api_key(&home, &config.keychain_service)?;
    let settings = JudgeSettings {
        model: suite.judge.model.clone(),
        prompt_path: evals_dir.join(PROMPT_FILE),
        prompt_sha256: suite.judge.prompt_sha256.clone(),
        call_cap_usd: config.judge_call_cap_usd,
    };
    let live = LiveTrial {
        model: suite.judge.model.clone(),
        allowed_hosts: config.allowed_hosts.clone(),
        claude_program,
        agent_version: String::new(),
        per_trial_cap_usd: config.judge_call_cap_usd,
        api_key,
        budget: Arc::new(Mutex::new(Budget::new(
            config.judge_reserve_usd,
            config.judge_call_cap_usd,
            0.0,
        ))),
        judge: Some(settings.clone()),
    };
    let key = Uuid::new_v4().simple().to_string()[..8].to_owned();
    let root = calibration_root(&key)?;
    let mut calibration = Calibration::default();
    println!("{:<12} {:<8} {:<8} detail", "item", "label", "judge");
    {
        let mut session = Session::open(&root, &repo_root, &home, &live, &settings)?;
        for item in &items {
            let record = session.judge(&item.id, CALIBRATION_DIMENSION, &rubric, &item.report);
            tally_calibration(&mut calibration, &item.label, record.answer);
            let detail = record
                .error
                .clone()
                .unwrap_or_else(|| record.reason.clone());
            println!(
                "{:<12} {:<8} {:<8} {detail}",
                item.id,
                item.label,
                answer_name(record.answer)
            );
        }
    }
    if let Some(parent) = root.parent() {
        // The key's directory is empty once the session has removed its root, so removing it cannot take anything else.
        let _ = fs::remove_dir(parent);
    }
    println!(
        "calibration: {} items, {} agreed, {} false pass, {} false fail, {} unknown, {} invalid",
        calibration.items,
        calibration.agreed,
        calibration.false_pass,
        calibration.false_fail,
        calibration.unknown,
        calibration.invalid
    );
    Ok(())
}

fn answer_name(answer: JudgeAnswer) -> &'static str {
    match answer {
        JudgeAnswer::Pass => "pass",
        JudgeAnswer::Fail => "fail",
        JudgeAnswer::Unknown => "unknown",
        JudgeAnswer::Invalid => "invalid",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str =
        "The stall is detected in lib/watchdog.js inside sweep.\nThe slot stays held.";

    #[test]
    fn pass_needs_a_quote_that_the_report_contains() {
        let good = r#"{"verdict":"pass","evidence_quotes":["detected in lib/watchdog.js"],"reason":"names sweep"}"#;
        assert_eq!(parse_answer(good, REPORT).answer, JudgeAnswer::Pass);
        let invented = r#"{"verdict":"pass","evidence_quotes":["lib/pool.js"],"reason":"x"}"#;
        assert_eq!(parse_answer(invented, REPORT).answer, JudgeAnswer::Invalid);
        let bare = r#"{"verdict":"fail","evidence_quotes":[],"reason":"x"}"#;
        assert_eq!(parse_answer(bare, REPORT).answer, JudgeAnswer::Invalid);
    }

    #[test]
    fn the_object_must_be_strict() {
        let fenced =
            "```json\n{\"verdict\":\"unknown\",\"evidence_quotes\":[],\"reason\":\"x\"}\n```";
        assert_eq!(parse_answer(fenced, REPORT).answer, JudgeAnswer::Invalid);
        let extra = r#"{"verdict":"unknown","evidence_quotes":[],"reason":"x","score":1}"#;
        assert_eq!(parse_answer(extra, REPORT).answer, JudgeAnswer::Invalid);
    }

    #[test]
    fn a_calibration_false_pass_is_a_fail_label_the_judge_passed() {
        let mut calibration = Calibration::default();
        tally_calibration(&mut calibration, "fail", JudgeAnswer::Pass);
        tally_calibration(&mut calibration, "pass", JudgeAnswer::Fail);
        assert_eq!((calibration.false_pass, calibration.false_fail), (1, 1));
    }
}
