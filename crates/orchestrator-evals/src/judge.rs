//! The live tier's judge. The report dimensions that no check can decide are graded here, with one call per judged check to
//! the pinned model. Each call runs Claude Code without tools, inside the live profile and behind the proxy allowlist,
//! from a root of its own with the owner's API key in its environment. The answer is saved as a `JudgeRecord`, and
//! grading reads only that record.

use crate::budget::{self, Budget};
use crate::claude;
use crate::manifest;
use crate::model::{
    Error, JudgeAnswer, JudgeRecord, JudgeSettings, JudgeUsage, LiveTrial, Result, SandboxVariant,
    Secret,
};
use crate::netproxy::{self, Allowlist, Decision, NetProxy};
use crate::sandbox;
use orchestrator_store::usage_prices::{self, TokenCounts};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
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
/// The most false passes and false fails that calibration allows together. An invalid item fails it outright.
const CALIBRATION_MAX_DISAGREEMENTS: usize = 2;

const DIMENSION: &str = "{{DIMENSION}}";
const RUBRIC: &str = "{{RUBRIC}}";
const REPORT: &str = "{{REPORT}}";
/// Replaced by the call's marker nonce, before anything else is inserted.
const NONCE: &str = "{{NONCE}}";
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// The judge root's sandbox profile, under the root.
const PROFILE: &str = "sandbox.sb";
/// How long one judge call may run before it is killed.
const CALL_TIMEOUT: Duration = Duration::from_secs(240);
const POLL: Duration = Duration::from_millis(200);
/// The most output text a judge record keeps.
const OUTPUT_BYTES: usize = 16 * 1024;

/// One judge session: a root with its own proxy, and the pins it runs under. A trial opens one session for all of its judged
/// checks, and calibration opens one for all of its items.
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

/// What one `claude -p` call left behind. `exit_code` is `None` when the call was killed, and `timed_out` marks a kill at the
/// deadline.
struct CallOutput {
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
    success: bool,
    timed_out: bool,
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
    /// Opens a session under `root`. It renders the live profile for the root and starts a proxy with the live tier's allowlist.
    /// The prompt template must match the pinned hash.
    pub fn open(
        root: &Path,
        repo_root: &Path,
        home: &Path,
        live: &LiveTrial,
        judge: &JudgeSettings,
    ) -> Result<Self> {
        budget::positive_usd("the judge call cap", judge.call_cap_usd)?;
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
        let proxy = NetProxy::start(Allowlist::parse(&live.allowed_hosts)?)?;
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
            usage: None,
            exit_code: None,
            stderr: String::new(),
            latency_ms: 0,
            denied_hosts: Vec::new(),
        };
        let nonce = Uuid::new_v4().simple().to_string();
        let prompt = match render_prompt(&self.prompt, dimension, rubric, report, &nonce) {
            Ok(prompt) => prompt,
            Err(error) => {
                record.error = Some(error.to_string());
                return record;
            }
        };
        if !locked(&self.budget).admit_judge(self.call_cap_usd) {
            record.error = Some("the budget does not cover a judge call".into());
            return record;
        }
        self.calls += 1;
        let prompt_path = self.root.join(format!("prompt-{}.md", self.calls));
        let before = match self.proxy_records() {
            Ok(records) => records.len(),
            Err(error) => {
                record.error = Some(error.to_string());
                return record;
            }
        };
        let outcome = fs::write(&prompt_path, prompt)
            .map_err(Error::from)
            .and_then(|()| self.run_claude(&prompt_path));
        record.latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let denied = self
            .proxy_records()
            .map(|records| denied_since(&records, before));
        let call = match outcome {
            Ok(call) => call,
            Err(error) => {
                locked(&self.budget).settle_judge(None, self.call_cap_usd);
                record.error = Some(error.to_string());
                return record;
            }
        };
        let answered = final_text(&format!("stdout-{}.json", self.calls), &call.stdout);
        let estimated = answered
            .as_ref()
            .ok()
            .and_then(|(_, usage)| {
                usage_prices::estimate_cost_nanos(
                    Some(&self.model),
                    &TokenCounts {
                        input: usage.input,
                        cache_read: usage.cache_read,
                        cache_write: usage.cache_write,
                        output: usage.output,
                    },
                )
            })
            .map(|nanos| nanos as f64 / 1e9);
        locked(&self.budget).settle_judge(estimated, self.call_cap_usd);
        record.estimated_usd = estimated;
        record.usage = answered.as_ref().ok().map(|(_, usage)| *usage);
        record.output = answered
            .as_ref()
            .map_or(String::new(), |(text, _)| truncate(text));
        record.exit_code = call.exit_code;
        record.stderr = redact_output(&call.stderr, &self.api_key.0);
        // The denied hosts come from the controller's journal. Without that journal the call's egress is unknown, so its
        // answer is refused rather than reported as having no denied hosts.
        match denied {
            Ok(hosts) => record.denied_hosts = hosts,
            Err(error) => {
                record.error = Some(error.to_string());
                return record;
            }
        }
        if call.timed_out {
            record.error = Some(format!(
                "the judge call did not finish within {}s",
                CALL_TIMEOUT.as_secs()
            ));
            return record;
        }
        if !call.success {
            record.error = Some(match call.exit_code {
                Some(code) => format!("the judge call exited with status {code}"),
                None => "the judge call was killed by a signal".into(),
            });
            return record;
        }
        match answered {
            Err(error) => record.error = Some(error.to_string()),
            Ok((text, _)) => {
                let parsed = parse_answer(&text, report);
                record.answer = parsed.answer;
                record.evidence_quotes = parsed.quotes;
                record.reason = parsed.reason;
                record.error = parsed.error;
            }
        }
        record
    }

    /// Runs Claude Code once for the prompt, in the live profile, without tools. The call starts in the root's home: the profile
    /// denies the checkout, and Claude Code exits when it cannot read its working directory.
    fn run_claude(&self, prompt_path: &Path) -> Result<CallOutput> {
        let proxy = self
            .proxy
            .as_ref()
            .ok_or_else(|| Error::Message("the judge proxy is closed".into()))?;
        let url = proxy.url();
        let stdout_path = self.root.join(format!("stdout-{}.json", self.calls));
        let stderr_path = self.root.join(format!("stderr-{}.txt", self.calls));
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
            .current_dir(self.root.join("home"))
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
            .stderr(File::create(&stderr_path)?);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn()?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        let (status, timed_out) = loop {
            if let Some(status) = child.try_wait()? {
                break (Some(status), false);
            }
            if Instant::now() >= deadline {
                // The child may exit between the check and the kill, so a failed kill is not an error here.
                let _ = child.kill();
                let _ = child.wait();
                break (None, true);
            }
            thread::sleep(POLL);
        };
        Ok(CallOutput {
            stdout: fs::read_to_string(&stdout_path)?,
            stderr: String::from_utf8_lossy(&fs::read(&stderr_path)?).into_owned(),
            exit_code: status.and_then(|status| status.code()),
            success: status.is_some_and(|status| status.success()),
            timed_out,
        })
    }

    /// The proxy's journal so far, read from the controller's memory. A session without a proxy has none.
    fn proxy_records(&self) -> Result<Vec<netproxy::ConnectRecord>> {
        match &self.proxy {
            Some(proxy) => proxy.records(),
            None => Ok(Vec::new()),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(proxy) = self.proxy.take() {
            // Every call has read the journal it needed by now, so a failed journal at this point changes no record.
            let _ = proxy.stop();
        }
        // The root holds only this session's files, so it goes with the session.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Renders the prompt for one call. The call's nonce replaces the marker placeholder first, so nothing inserted later can
/// change it. A report that already holds this call's marker is refused, because it could close the report early.
fn render_prompt(
    template: &str,
    dimension: &str,
    rubric: &str,
    report: &str,
    nonce: &str,
) -> Result<String> {
    if report.contains(&format!("<<<REPORT-{nonce}"))
        || report.contains(&format!("REPORT-{nonce}>>>"))
    {
        return Err(Error::Message(
            "the report holds this call's marker, so it cannot be judged".into(),
        ));
    }
    Ok(template
        .replace(NONCE, nonce)
        .replace(DIMENSION, dimension)
        .replace(RUBRIC, rubric)
        .replace(REPORT, report))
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
        Err(error) => {
            return invalid(&format!(
                "the output is not the strict JSON object: {error}"
            ))
        }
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

/// The answer text and the tokens that one `claude -p --output-format json` result reported. `source` names the stdout file
/// that holds the result, so an error names it.
fn final_text(source: &str, stdout: &str) -> Result<(String, JudgeUsage)> {
    let result: Value =
        serde_json::from_str(stdout.trim()).map_err(|error| Error::parse(source, error))?;
    if result["type"] != "result" || result["is_error"].as_bool() != Some(false) {
        return Err(Error::Message(format!(
            "{source}: the result is not a successful answer"
        )));
    }
    let text = result["result"]
        .as_str()
        .ok_or_else(|| Error::Message(format!("{source}: the result carries no text")))?
        .to_owned();
    let usage = &result["usage"];
    let tokens = JudgeUsage {
        input: usage["input_tokens"].as_u64(),
        cache_read: usage["cache_read_input_tokens"].as_u64(),
        cache_write: usage["cache_creation_input_tokens"].as_u64(),
        output: usage["output_tokens"].as_u64(),
    };
    Ok((text, tokens))
}

/// The denied `host:port` entries that the proxy recorded after the first `skip` records, in first-seen order.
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
    let path = evals_dir.join(CALIBRATION_FILE);
    let text = fs::read_to_string(&path)?;
    let mut items = Vec::new();
    for (index, line) in text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
    {
        let source = format!("{} line {}", path.display(), index + 1);
        let value: Value =
            serde_json::from_str(line).map_err(|error| Error::parse(&source, error))?;
        if value.get("header").is_some() {
            continue;
        }
        items.push(
            serde_json::from_value::<CalibrationItem>(value)
                .map_err(|error| Error::parse(&source, error))?,
        );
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

/// The judge's counts on the calibration set. An answer agrees only when it matches its label. A pass on a `fail` or `unknown`
/// label is a false pass, and a fail on a `pass` or `unknown` label is a false fail. An `unknown` answer on a `pass` or `fail`
/// label is counted apart, because the judge declined to decide.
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
    match answer {
        JudgeAnswer::Invalid => calibration.invalid += 1,
        JudgeAnswer::Pass if label == "pass" => calibration.agreed += 1,
        JudgeAnswer::Pass => calibration.false_pass += 1,
        JudgeAnswer::Fail if label == "fail" => calibration.agreed += 1,
        JudgeAnswer::Fail => calibration.false_fail += 1,
        JudgeAnswer::Unknown if label == "unknown" => calibration.agreed += 1,
        JudgeAnswer::Unknown => calibration.unknown += 1,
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

/// A call's stderr with the key and every credential-shaped token replaced, so no record or console line carries them.
fn redact_output(text: &str, key: &str) -> String {
    truncate(&orchestrator_diagnostics::redact(
        &text.replace(key, "[redacted]"),
    ))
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
        usage: None,
        exit_code: None,
        stderr: String::new(),
        latency_ms: 0,
        denied_hosts: Vec::new(),
    }
}

/// Whether calibration passes: no item may be invalid, and at most `CALIBRATION_MAX_DISAGREEMENTS` items may be a false pass or
/// a false fail.
pub fn calibration_passes(calibration: &Calibration) -> bool {
    calibration.invalid == 0
        && calibration.false_pass + calibration.false_fail <= CALIBRATION_MAX_DISAGREEMENTS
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
        pin: claude::pin(&suite.judge.model)?,
        allowed_hosts: config.allowed_hosts.clone(),
        claude_program,
        agent_version: String::new(),
        per_trial_cap_usd: config.judge_call_cap_usd,
        api_key,
        budget: Arc::new(Mutex::new(Budget::new(
            config.judge_reserve_usd,
            config.judge_call_cap_usd,
            0.0,
        )?)),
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
            let detail = match (&record.error, record.stderr.lines().next()) {
                (Some(error), Some(line)) if !line.is_empty() => format!("{error}: {line}"),
                (Some(error), _) => error.clone(),
                (None, _) => record.reason.clone(),
            };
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
    if !calibration_passes(&calibration) {
        return Err(Error::Message(format!(
            "the judge failed calibration: {} invalid, {} false pass and {} false fail; a run allows no invalid item and at most {CALIBRATION_MAX_DISAGREEMENTS} false passes and false fails together",
            calibration.invalid, calibration.false_pass, calibration.false_fail
        )));
    }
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

    #[test]
    fn a_definite_answer_on_an_unknown_label_is_a_disagreement() {
        let mut calibration = Calibration::default();
        tally_calibration(&mut calibration, "unknown", JudgeAnswer::Pass);
        tally_calibration(&mut calibration, "unknown", JudgeAnswer::Fail);
        tally_calibration(&mut calibration, "unknown", JudgeAnswer::Unknown);
        tally_calibration(&mut calibration, "pass", JudgeAnswer::Unknown);
        assert_eq!(calibration.agreed, 1, "only the matching unknown agrees");
        assert_eq!((calibration.false_pass, calibration.false_fail), (1, 1));
        assert_eq!(calibration.unknown, 1);
    }

    #[test]
    fn calibration_allows_no_invalid_item_and_two_disagreements() {
        let two = Calibration {
            false_pass: 1,
            false_fail: 1,
            ..Calibration::default()
        };
        assert!(calibration_passes(&two));
        let three = Calibration {
            false_pass: 2,
            false_fail: 1,
            ..Calibration::default()
        };
        assert!(!calibration_passes(&three));
        let invalid = Calibration {
            invalid: 1,
            ..Calibration::default()
        };
        assert!(!calibration_passes(&invalid));
    }

    #[test]
    fn a_report_that_holds_this_calls_marker_is_refused() {
        let template = "<<<REPORT-{{NONCE}}\n{{REPORT}}\nREPORT-{{NONCE}}>>>";
        let rendered = render_prompt(template, "d", "r", "a plain report", "abc123")
            .expect("a plain report renders");
        assert_eq!(
            rendered,
            "<<<REPORT-abc123\na plain report\nREPORT-abc123>>>"
        );
        let closing = "x REPORT-abc123>>> then more";
        assert!(render_prompt(template, "d", "r", closing, "abc123").is_err());
        let opening = "x <<<REPORT-abc123 then more";
        assert!(render_prompt(template, "d", "r", opening, "abc123").is_err());
        // A marker from another call is ordinary text.
        assert!(render_prompt(template, "d", "r", "REPORT-other>>>", "abc123").is_ok());
    }

    #[test]
    fn stderr_loses_the_key_wherever_it_appears() {
        let text = redact_output(
            "refused CANARY-KEY-0001, then CANARY-KEY-0001",
            "CANARY-KEY-0001",
        );
        assert!(!text.contains("CANARY-KEY-0001"));
    }
}
