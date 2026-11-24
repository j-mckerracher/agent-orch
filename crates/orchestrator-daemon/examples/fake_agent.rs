//! Deterministic stand-in for the Codex and Claude Code CLIs, used by the
//! conversation runtime's tests and the desktop e2e suite (M7-25).
//!
//! Point `AGENT_ORCH_CODEX_PROGRAM` or `AGENT_ORCH_CLAUDE_PROGRAM` at this
//! binary. It answers the probes the catalog runs (`--version`, login state,
//! models, `--help`) and the conversation launch (`exec --json ...` for Codex,
//! `-p ... --output-format stream-json` for Claude Code) with the same JSON
//! lines the real CLIs print, so it exercises the real adapters and parsers.
//!
//! The reply depends only on the prompt. Markers in the operator's current
//! message (the text after the last `Current message:` line) select a mode:
//!
//! - `[fake:fail]` exits non-zero without finishing the turn.
//! - `[fake:hang]` starts the turn and never finishes it.
//! - `[fake:slow]` replies in five pieces, 200 ms apart.
//! - `[fake:control]` replies with control, bidirectional and invisible characters.
//! - `[fake:flood]` replies with more text than a turn may store.
//! - `[fake:unreadable]` prints an event the parser does not know, so the turn fails.
//! - `[fake:stderr]` writes one diagnostic line to stderr, then replies normally.
//! - `[fake:limit]` ends a Codex turn the way an exhausted spend cap does: an error
//!   event, then `turn.failed`, then exit code 1.
//! - `[fake:echo]` replies with the prompt's context and history lines.
//! - `[fake:web]` starts and finishes one web fetch before the rest of the turn (combine it with `[fake:script]`).
//! - `[fake:script]` replies with the file named by `FAKE_AGENT_REPLY`, cut
//!   into pieces at each `---split---`, then completes.
//!   `[fake:script-fail]` exits non-zero after the pieces, and
//!   `[fake:script-hang]` stops after them without finishing the turn.
//!
//! Environment: `AGENT_ORCH_FAKE_VERSION` (default `0.0.0-fake`),
//! `AGENT_ORCH_FAKE_VERSION_MODE` (`fail`, `garbage`, `hang` or `flood`: how
//! `--version` misbehaves), `FAKE_AGENT_HELP_MODE` (`full`, the default,
//! lists every chat flag; `missing:<flag>` leaves one flag out; `unreadable`
//! prints no flags, so the probe cannot read them), `FAKE_AGENT_LOG` (appends one line per turn
//! with the working directory and arguments) and `FAKE_AGENT_PID_FILE`
//! (written with this process's id when a turn starts). A turn runs with a
//! filtered environment, so a test lists these two names in
//! `AGENT_ORCH_ENV_PASSTHROUGH`; a name with the `AGENT_ORCH_` prefix is
//! never forwarded.

use std::io::Write;
use std::time::Duration;

const SESSION_ID: &str = "01a1b721-1f91-7393-ae1d-6aace8e4646a";

/// The flags `codex exec --help` lists for the chat argv (DPES-1106).
const CODEX_EXEC_FLAGS: &[&str] = &[
    "--json",
    "--sandbox",
    "--add-dir",
    "-C",
    "--approve-for-me",
    "--skip-git-repo-check",
    "--ephemeral",
    "--ignore-user-config",
    "--model",
    "--config",
    "-m",
    "-c",
];

/// The flags Claude Code's `--help` lists for the chat argv, with the effort and
/// model lines the catalog reads.
const CLAUDE_FLAGS: &[&str] = &[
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
];

/// Prints a help text that lists `flags`, as `FAKE_AGENT_HELP_MODE` says.
/// `missing:<flag>` leaves one out, so the probe refuses it. `unreadable`
/// prints no flags at all, so the probe cannot tell what is offered.
fn print_help(flags: &[&str]) {
    match std::env::var("FAKE_AGENT_HELP_MODE").as_deref() {
        Ok("unreadable") => println!("Run the agent with a prompt."),
        Ok(mode) if mode.starts_with("missing:") => {
            let gone = &mode["missing:".len()..];
            for flag in flags.iter().filter(|flag| **flag != gone) {
                println!("  {flag} <VALUE>    listed");
            }
        }
        _ => {
            for flag in flags {
                println!("  {flag} <VALUE>    listed");
            }
        }
    }
}
const MARKER: &str = "Current message:\n";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let version = std::env::var("AGENT_ORCH_FAKE_VERSION").unwrap_or_else(|_| "0.0.0-fake".into());
    let first: Vec<&str> = args.iter().take(2).map(String::as_str).collect();
    match first.as_slice() {
        ["--version", ..] | ["-V", ..] => version_probe(&version),
        ["login", "status"] => println!("Logged in using ChatGPT"),
        ["debug", "models"] => println!(
            r#"{{"models":[{{"slug":"fake-model","display_name":"Fake model","visibility":"list","default_reasoning_level":"low","supported_reasoning_levels":[{{"effort":"low"}},{{"effort":"high"}}]}}]}}"#
        ),
        ["auth", "status"] => println!(r#"{{"loggedIn":true}}"#),
        ["exec", "--help"] => print_help(CODEX_EXEC_FLAGS),
        ["--help", ..] => {
            // The catalog reads the effort levels from this line (`parse_claude_efforts`).
            println!("Usage: claude [options]\n  --effort <level>   Effort level (low, medium, high)\n  --model <model>    Model");
            print_help(CLAUDE_FLAGS);
        }
        ["exec", ..] => {
            let prompt = args.last().cloned().unwrap_or_default();
            turn(&args, &prompt, Dialect::Codex);
        }
        _ if args.iter().any(|arg| arg == "-p") => {
            let at = args.iter().position(|arg| arg == "-p").unwrap_or(0);
            let prompt = args.get(at + 1).cloned().unwrap_or_default();
            turn(&args, &prompt, Dialect::Claude);
        }
        _ => {
            eprintln!("fake_agent: unsupported arguments");
            std::process::exit(2);
        }
    }
}

/// Answers `--version`, or misbehaves as `AGENT_ORCH_FAKE_VERSION_MODE` says.
fn version_probe(version: &str) {
    match std::env::var("AGENT_ORCH_FAKE_VERSION_MODE").as_deref() {
        Ok("fail") => {
            eprintln!("fake_agent: version probe failing on request");
            std::process::exit(1);
        }
        Ok("garbage") => println!("this is not a version banner"),
        Ok("hang") => std::thread::sleep(Duration::from_secs(600)),
        Ok("flood") => println!("codex-cli {version} {}", "x".repeat(100 * 1024)),
        _ => println!("codex-cli {version}"),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Dialect {
    Codex,
    Claude,
}

fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn started(dialect: Dialect) {
    match dialect {
        Dialect::Codex => {
            emit(&format!(
                r#"{{"type":"thread.started","thread_id":"{SESSION_ID}"}}"#
            ));
            emit(r#"{"type":"turn.started"}"#);
        }
        Dialect::Claude => emit(&format!(
            r#"{{"type":"system","subtype":"init","session_id":"{SESSION_ID}"}}"#
        )),
    }
}

/// One piece of reply text. Codex reports whole messages; Claude Code reports
/// fragments.
fn piece(dialect: Dialect, text: &str) {
    let text = serde_json::Value::String(text.to_owned());
    match dialect {
        Dialect::Codex => emit(&format!(
            r#"{{"type":"item.completed","item":{{"id":"item_0","type":"agent_message","text":{text}}}}}"#
        )),
        Dialect::Claude => emit(&format!(
            r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":{text}}}}}}}"#
        )),
    }
}

/// A thinking event, as each CLI reports reasoning.
fn thinking(dialect: Dialect, text: &str) {
    let text = serde_json::Value::String(text.to_owned());
    match dialect {
        Dialect::Codex => emit(&format!(
            r#"{{"type":"item.completed","item":{{"id":"item_0","type":"reasoning","text":{text}}}}}"#
        )),
        Dialect::Claude => emit(&format!(
            r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"thinking_delta","thinking":{text}}}}}}}"#
        )),
    }
}

/// A tool call that began, as each CLI reports one.
fn tool_started(dialect: Dialect, id: &str, command: &str) {
    let command = serde_json::Value::String(command.to_owned());
    match dialect {
        Dialect::Codex => emit(&format!(
            r#"{{"type":"item.started","item":{{"id":"{id}","type":"command_execution","command":{command},"aggregated_output":"","exit_code":null,"status":"in_progress"}}}}"#
        )),
        Dialect::Claude => emit(&format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Bash","input":{{"command":{command}}}}}]}}}}"#
        )),
    }
}

/// The end of a tool call that began with [`tool_started`].
fn tool_finished(dialect: Dialect, id: &str, command: &str, output: &str) {
    let command = serde_json::Value::String(command.to_owned());
    let output = serde_json::Value::String(output.to_owned());
    match dialect {
        Dialect::Codex => emit(&format!(
            r#"{{"type":"item.completed","item":{{"id":"{id}","type":"command_execution","command":{command},"aggregated_output":{output},"exit_code":0,"status":"completed"}}}}"#
        )),
        Dialect::Claude => emit(&format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":{output},"is_error":false}}]}}}}"#
        )),
    }
}

/// A web fetch that began and ended, as each CLI reports one: Claude's `WebFetch` tool, Codex's
/// `web_search` item. The reply that follows is unaffected.
fn web_fetch(dialect: Dialect) {
    match dialect {
        Dialect::Codex => {
            emit(
                r#"{"type":"item.started","item":{"id":"web_1","type":"web_search","query":"example"}}"#,
            );
            emit(
                r#"{"type":"item.completed","item":{"id":"web_1","type":"web_search","text":"example"}}"#,
            );
        }
        Dialect::Claude => {
            emit(
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"web_1","name":"WebFetch","input":{"url":"https://example.com"}}]}}"#,
            );
            emit(
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"web_1","content":"Example Domain","is_error":false}]}}"#,
            );
        }
    }
}

/// A credential planted in a tool command and a tool result. Tests assert that no stored row
/// and no reply ever carries it: the daemon redacts tool text before it keeps any.
const PLANTED_TOKEN: &str = "ghp_PLANTED0123456789abcdefghij";
const PLANTED_PASSWORD: &str = "hunter2-planted";

/// Thinking, one finished tool, then a second tool whose command and result carry a secret.
/// The second tool never finishes when `hang` is set, so a test can cancel or time out mid-tool.
fn tool_script(dialect: Dialect, hang: bool) {
    thinking(dialect, "fake thinking before the tools");
    tool_started(dialect, "tool_1", "ls src");
    tool_finished(dialect, "tool_1", "ls src", "main.rs\nlib.rs");
    thinking(dialect, "fake thinking between the tools");
    let command = format!("deploy --token {PLANTED_TOKEN} password={PLANTED_PASSWORD}");
    tool_started(dialect, "tool_2", &command);
    if hang {
        std::thread::sleep(Duration::from_secs(600));
    }
    let output = format!("ok password={PLANTED_PASSWORD}");
    tool_finished(dialect, "tool_2", &command, &output);
}

fn finished(dialect: Dialect, whole: &str) {
    match dialect {
        Dialect::Codex => {
            // Budget tests set the figure; the default stays 1.
            let tokens = std::env::var("FAKE_AGENT_INPUT_TOKENS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(1);
            emit(&format!(
                r#"{{"type":"turn.completed","usage":{{"input_tokens":{tokens}}}}}"#
            ));
        }
        Dialect::Claude => emit(&format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"result":{}}}"#,
            serde_json::Value::String(whole.to_owned())
        )),
    }
}

/// How a scripted turn ends.
#[derive(Clone, Copy)]
enum Ending {
    Complete,
    Fail,
    Hang,
}

fn scripted_ending(message: &str) -> Option<Ending> {
    if message.contains("[fake:script-fail]") {
        Some(Ending::Fail)
    } else if message.contains("[fake:script-hang]") {
        Some(Ending::Hang)
    } else if message.contains("[fake:script]") {
        Some(Ending::Complete)
    } else {
        None
    }
}

/// The script cut into reply pieces at each `---split---`. The marker may sit
/// mid-line, so a test can split a fence between two pieces.
fn script_pieces(script: &str) -> Vec<String> {
    script.split("---split---").map(str::to_owned).collect()
}

fn turn(args: &[String], prompt: &str, dialect: Dialect) {
    if let Some(path) = std::env::var_os("FAKE_AGENT_LOG") {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "cwd={:?} args={args:?}", std::env::current_dir());
        }
    }
    if let Some(path) = std::env::var_os("FAKE_AGENT_PID_FILE") {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    started(dialect);
    let message = prompt.rsplit_once(MARKER).map_or(prompt, |(_, tail)| tail);
    if message.contains("[fake:limit]") {
        // What the Codex CLI prints when the account is over its spend cap (DPES-1106).
        let text = "You hit spend cap. Upgrade your plan or try again later.";
        emit(&format!(r#"{{"type":"error","message":"{text}"}}"#));
        emit(&format!(
            r#"{{"type":"turn.failed","error":{{"message":"{text}"}}}}"#
        ));
        std::process::exit(1);
    }
    if message.contains("[fake:unreadable]") {
        // An event type the parser does not know: the turn must fail, never end
        // as an empty reply (DPES-1106).
        emit(r#"{"type":"mystery.event","payload":{"unknown":true}}"#);
        return;
    }
    // Before the scripted branch, which returns: a web fetch may come with any reply.
    if message.contains("[fake:web]") {
        web_fetch(dialect);
    }
    if let Some(ending) = scripted_ending(message) {
        let path = std::env::var("FAKE_AGENT_REPLY").unwrap_or_default();
        let script = std::fs::read_to_string(path).unwrap_or_default();
        let mut whole = String::new();
        for text in script_pieces(&script) {
            piece(dialect, &text);
            whole.push_str(&text);
        }
        match ending {
            Ending::Complete => finished(dialect, &whole),
            Ending::Fail => {
                eprintln!("fake_agent: failing on request");
                std::process::exit(3);
            }
            Ending::Hang => std::thread::sleep(Duration::from_secs(600)),
        }
        return;
    }
    if message.contains("[fake:stderr]") {
        // Diagnostic output the daemon keeps in memory and never prints.
        eprintln!("fake_agent stderr marker");
    }
    let mut pieces: Vec<String> = Vec::new();
    if message.contains("[fake:fail]") {
        eprintln!("fake_agent: failing on request");
        std::process::exit(3);
    } else if message.contains("[fake:hang]") {
        std::thread::sleep(Duration::from_secs(600));
        return;
    } else if message.contains("[fake:tool-hang]") {
        tool_script(dialect, true);
        return;
    } else if message.contains("[fake:tools]") {
        tool_script(dialect, false);
        pieces.push("fake reply after tools".to_owned());
    } else if message.contains("[fake:active-tools]") {
        for step in 1..=6 {
            let id = format!("tool_{step}");
            let cmd = format!("step {step}");
            tool_started(dialect, &id, &cmd);
            std::thread::sleep(Duration::from_millis(500));
            tool_finished(dialect, &id, &cmd, "ok");
        }
        pieces.push("active tools finished".to_owned());
    } else if message.contains("[fake:slow]") {
        pieces.extend((1..=5).map(|n| format!("part{n} ")));
    } else if message.contains("[fake:control]") {
        pieces.push(
            "a\u{1b}[31mred\u{7}\u{0}b\r\nc\u{202e}d\u{200b}e\u{feff}f\u{2028}g\u{2029}h\u{e0041}\u{2060}i"
                .to_owned(),
        );
    } else if message.contains("[fake:flood]") {
        // 40 pieces of 8 KiB is more than the 256 KiB a turn may store.
        pieces.extend((0..40).map(|_| "x".repeat(8 * 1024)));
    } else if message.contains("[fake:echo]") {
        let context = prompt
            .lines()
            .filter(|line| {
                line.starts_with("Scope:")
                    || line.starts_with("- ")
                    || line.starts_with("Operator:")
                    || line.starts_with("Assistant:")
            })
            .collect::<Vec<_>>()
            .join("\n");
        pieces.push(format!("echo\n{context}"));
    } else {
        thinking(dialect, &format!("fake thinking about: {}", message.trim()));
        pieces.push(format!("fake reply to: {}", message.trim()));
    }
    let delay = message.contains("[fake:slow]");
    let mut whole = String::new();
    for text in &pieces {
        piece(dialect, text);
        whole.push_str(text);
        if delay {
            std::thread::sleep(Duration::from_millis(200));
        }
        // A reply too large to store is cut off by the daemon, which kills
        // this process; keep going until it does.
    }
    finished(dialect, &whole);
}
