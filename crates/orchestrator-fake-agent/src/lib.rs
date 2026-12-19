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
//! - `[fake:detach-hang]` starts three children that leave the turn's process group, then never
//!   finishes the turn; `[fake:detach]` starts them and exits. `FAKE_AGENT_PID_FILE` then lists
//!   the turn's pid and the three child pids, one per line.
//! - `[fake:slow]` replies in five pieces, 200 ms apart.
//! - `[fake:control]` replies with control, bidirectional and invisible characters.
//! - `[fake:flood]` replies with more text than a turn may store.
//! - `[fake:unreadable]` prints an event the parser does not know, so the turn fails.
//! - `[fake:stderr]` writes one diagnostic line to stderr, then replies normally.
//! - `[fake:limit]` exits with code 1 after a Codex `turn.failed` or a Claude session's error `result`.
//! - `[fake:echo]` replies with the prompt's context and history lines.
//! - `[fake:recall]` replies, in a session, with every message the session was sent.
//! - `[fake:approval]` and `[fake:context:N]` are session-only (see `session`): the first asks a
//!   turn for a tool approval, the second makes the turn report N prompt tokens.
//! - `[fake:web]` starts and finishes one web fetch before the rest of the turn (combine it with `[fake:script]`).
//! - `[fake:script]` replies with the file named by `FAKE_AGENT_REPLY`, cut
//!   into pieces at each `---split---`, then completes.
//!   `[fake:script-fail]` exits non-zero after the pieces, and
//!   `[fake:script-hang]` stops after them without finishing the turn.
//! - `FAKE_AGENT_OMP_REPLY` names a reply file read on each OMP prompt, including
//!   automatic turns whose current message has no user-supplied marker.
//!
//! Environment: `AGENT_ORCH_FAKE_VERSION` (default `0.0.0-fake`),
//! `AGENT_ORCH_FAKE_VERSION_MODE` (`fail`, `garbage`, `hang` or `flood`: how
//! `--version` misbehaves), `FAKE_AGENT_HELP_MODE` (`full`, the default,
//! lists every chat flag; `missing:<flag>` leaves one flag out; `unreadable`
//! prints no flags, so the probe cannot read them), `FAKE_AGENT_ACP_NO_IMAGES` (set: a Copilot ACP
//! session does not advertise image prompts), `FAKE_AGENT_LOG` (appends one line per turn
//! with the working directory and arguments) and `FAKE_AGENT_PID_FILE`
//! (written with this process's id when a turn starts). A turn runs with a
//! filtered environment, so a test lists these two names in
//! `AGENT_ORCH_ENV_PASSTHROUGH`; a name with the `AGENT_ORCH_` prefix is
//! never forwarded.
//!
//! Scripted mode: when `MCAO_EVAL_SCENARIO` is set, `run` hands every invocation to
//! `steps::run_scenario`, which answers the Claude Code probes and runs the launch. The legacy
//! modes described above do not run. The scenario is a TOML file, and `MCAO_EVAL_STATE` names the
//! attempt counter file that picks the attempt for this launch. The harness lists both names in
//! `AGENT_ORCH_ENV_PASSTHROUGH`.

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::time::Duration;

pub mod steps;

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

/// Prints the Claude Code help: the effort and model lines the catalog reads, then `flags`.
fn print_claude_help(flags: &[&str]) {
    // The catalog reads the effort levels from this line (`parse_claude_efforts`).
    println!("Usage: claude [options]\n  --effort <level>   Effort level (low, medium, high)\n  --model <model>    Model");
    print_help(flags);
}

const MARKER: &str = "Current message:\n";

/// A long-lived stream-json session (DPES-1220). It writes its init line, then answers each user
/// frame on stdin with one reply and a terminal `result`, and keeps going until stdin closes. The
/// reply is the message after the last `Current message:` line, or the whole prompt when the
/// message carries `[fake:echo]`, so a test can see what the session was given.
///
/// A message carrying `[fake:approval]` asks for a tool approval first, and the turn ends with the
/// behavior the caller answered with. `FAKE_AGENT_PID_FILE` takes this process's id, so a test can
/// prove the process is the same across turns.
fn session(args: &[String]) {
    if let Some(path) = std::env::var_os("FAKE_AGENT_LOG") {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "session args={args:?}");
        }
    }
    if let Some(path) = std::env::var_os("FAKE_AGENT_PID_FILE") {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    emit(&format!(
        r#"{{"type":"system","subtype":"init","session_id":"{SESSION_ID}"}}"#
    ));
    // The prompt of a turn that waits for the caller's approval answer.
    let mut awaiting: Option<String> = None;
    // Every message this session was sent, in order: `[fake:recall]` and a handoff repeat them.
    let mut seen: Vec<String> = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match frame["type"].as_str() {
            Some("user") => {
                let prompt = frame["message"]["content"].as_str().unwrap_or_default();
                let message = turn_message(prompt);
                seen.push(message.trim().replace('\n', " "));
                let failure = if message.contains("[fake:limit]") {
                    Some("You've hit your individual spend limit · run /usage-credits to ask your admin for a higher limit")
                } else if message.contains("[fake:fail]") {
                    Some("Private provider diagnostic")
                } else {
                    None
                };
                if let Some(result) = failure {
                    let frame = json!({
                        "type": "result", "subtype": "success", "is_error": true, "result": result,
                    });
                    emit(&frame.to_string());
                    std::process::exit(1);
                }
                if message.contains("[fake:approval]") {
                    emit(
                        &json!({
                            "type": "control_request",
                            "request_id": "approval-1",
                            "request": {
                                "subtype": "can_use_tool",
                                "tool_name": "Bash",
                                "input": {"command": "echo hi"},
                            },
                        })
                        .to_string(),
                    );
                    awaiting = Some(prompt.to_owned());
                } else {
                    let reply = if message.contains("[fake:echo]") {
                        prompt.to_owned()
                    } else if message.contains("[fake:recall]")
                        || message.contains("This session is about to stop")
                    {
                        seen.join(" | ")
                    } else {
                        format!("session reply to: {}", message.trim())
                    };
                    session_turn_end(prompt, &reply);
                }
            }
            // The caller's answer to the approval: the waiting turn ends with that behavior.
            Some("control_response") => {
                if let Some(prompt) = awaiting.take() {
                    let behavior = frame["response"]["response"]["behavior"]
                        .as_str()
                        .unwrap_or("none");
                    session_turn_end(&prompt, &format!("approval answered: {behavior}"));
                }
            }
            _ => {}
        }
    }
}

/// The message a prompt ends with: the text after the last `Current message:` line.
fn turn_message(prompt: &str) -> &str {
    prompt.rsplit_once(MARKER).map_or(prompt, |(_, tail)| tail)
}

/// Ends one session turn with `text`: one delta, then the terminal `result`. The result reports the
/// prompt tokens a `[fake:context:N]` marker in the message names (1 when none), and a 200000-token
/// window.
fn session_turn_end(prompt: &str, text: &str) {
    let context = turn_message(prompt)
        .split("[fake:context:")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(1);
    emit(
        &json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": text},
            },
        })
        .to_string(),
    );
    emit(
        &json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": text,
            "usage": {"input_tokens": context, "output_tokens": 1},
            "modelUsage": {"fake-model": {"contextWindow": 200_000}},
        })
        .to_string(),
    );
}

/// A Copilot ACP server, `copilot --acp` (DPES-1220): JSON-RPC over stdio, answering the
/// handshake, the model list, the reasoning levels and `session/close`. Each `session/prompt` is
/// one turn: a message update, then the `end_turn` answer. A message carrying `[fake:approval]`
/// first asks for a permission, and the turn ends with the option the caller chose. The server
/// keeps going until stdin closes, so a test can see that one process served every turn.
fn acp() {
    if let Some(path) = std::env::var_os("FAKE_AGENT_PID_FILE") {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    // The id of the prompt request that waits for the permission answer.
    let mut awaiting: Option<Option<Value>> = None;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = frame.get("id").cloned();
        match frame["method"].as_str() {
            Some("initialize") => acp_reply(
                id,
                json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": false, "promptCapabilities": {"image": std::env::var_os("FAKE_AGENT_ACP_NO_IMAGES").is_none()}}}),
            ),
            Some("session/new") => acp_reply(
                id,
                json!({
                    "sessionId": SESSION_ID,
                    "modes": {"availableModes": []},
                    "models": {
                        "availableModels": [{"modelId": "fake-model", "name": "Fake model"}],
                    },
                }),
            ),
            Some("session/set_config_option") => acp_reply(
                id,
                json!({"configOptions": [{
                    "id": "reasoning_effort",
                    "currentValue": "low",
                    "options": [{"value": "low"}, {"value": "high"}],
                }]}),
            ),
            Some("session/close") => acp_reply(id, json!({})),
            Some("session/prompt") => {
                let prompt = frame["params"]["prompt"][0]["text"]
                    .as_str()
                    .unwrap_or_default();
                if turn_message(prompt).contains("[fake:approval]") {
                    emit(
                        &json!({
                            "jsonrpc": "2.0",
                            "id": 900,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": SESSION_ID,
                                "toolCall": {
                                    "toolCallId": "tool-1",
                                    "kind": "execute",
                                    "title": "echo hi",
                                },
                                "options": [
                                    {
                                        "optionId": "allow_once",
                                        "kind": "allow_once",
                                        "name": "Allow",
                                    },
                                    {
                                        "optionId": "reject_once",
                                        "kind": "reject_once",
                                        "name": "Reject",
                                    },
                                ],
                            },
                        })
                        .to_string(),
                    );
                    awaiting = Some(id);
                } else {
                    let reply = format!("acp reply to: {}", turn_message(prompt).trim());
                    acp_turn_end(id, &reply);
                }
            }
            // A response is the caller's answer to the permission request.
            None => {
                if let Some(prompt_id) = awaiting.take() {
                    let option = frame["result"]["outcome"]["optionId"]
                        .as_str()
                        .unwrap_or("none");
                    acp_turn_end(prompt_id, &format!("permission answered: {option}"));
                }
            }
            _ => {}
        }
    }
}

/// Answers one JSON-RPC request. A notification has no id, so it gets no answer.
fn acp_reply(id: Option<Value>, result: Value) {
    if let Some(id) = id {
        emit(&json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
    }
}

/// Ends one Copilot prompt: a message update, then the answer that ends the turn.
fn acp_turn_end(id: Option<Value>, text: &str) {
    emit(
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": SESSION_ID,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text},
                },
            },
        })
        .to_string(),
    );
    acp_reply(id, json!({"stopReason": "end_turn"}));
}

pub fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(scenario) = std::env::var_os(steps::SCENARIO_ENV) {
        let state = std::env::var_os(steps::STATE_ENV)
            .expect("MCAO_EVAL_STATE names the attempt counter file");
        std::process::exit(steps::run_scenario(
            std::path::Path::new(&scenario),
            std::path::Path::new(&state),
            &args,
        ));
    }
    let version = std::env::var("AGENT_ORCH_FAKE_VERSION").unwrap_or_else(|_| "0.0.0-fake".into());
    let first: Vec<&str> = args.iter().take(2).map(String::as_str).collect();
    match first.as_slice() {
        ["--version", ..] | ["-V", ..] => version_probe(&version),
        ["login", "status"] => println!("Logged in using ChatGPT"),
        ["debug", "models"] => println!(
            r#"{{"models":[{{"slug":"fake-model","display_name":"Fake model","visibility":"list","default_reasoning_level":"low","supported_reasoning_levels":[{{"effort":"low"}},{{"effort":"high"}}]}}]}}"#
        ),
        ["models", "--json"] => println!(
            r#"[{{"selector":"anthropic/claude-sonnet-4-5","name":"Claude Sonnet 4.5","thinking":["low","medium","high"],"defaultThinking":"medium"}},{{"selector":"openai-codex/gpt-5","name":"GPT-5","thinking":["low","high"]}}]"#
        ),
        ["auth", "status"] => println!(r#"{{"loggedIn":true}}"#),
        ["exec", "--help"] => print_help(CODEX_EXEC_FLAGS),
        ["--help", ..] => print_claude_help(CLAUDE_FLAGS),
        ["exec", ..] => {
            let prompt = args.last().cloned().unwrap_or_default();
            turn(&args, &prompt, Dialect::Codex);
        }
        _ if args.iter().any(|arg| arg == "--acp") => acp(),
        _ if args.iter().any(|arg| arg == "rpc" || arg == "rpc-ui") => omp_rpc(&args),
        _ if args.iter().any(|arg| arg == "-p") => {
            let at = args.iter().position(|arg| arg == "-p").unwrap_or(0);
            let prompt = args.get(at + 1).cloned().unwrap_or_default();
            turn(&args, &prompt, Dialect::Claude);
        }
        _ if args.iter().any(|arg| arg == "--input-format") => session(&args),
        _ => {
            eprintln!("fake_agent: unsupported arguments");
            std::process::exit(2);
        }
    }
}

/// Deterministic OMP RPC v2 personality (`--mode rpc` / `--mode rpc-ui`).
fn omp_rpc(args: &[String]) {
    if let Some(path) = std::env::var_os("FAKE_AGENT_LOG") {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "omp_rpc args={args:?}");
        }
    }
    if let Some(path) = std::env::var_os("FAKE_AGENT_PID_FILE") {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    emit(
        r#"{"type":"ready","protocolVersion":1,"supportedProtocolVersions":[1,2],"maxFrameBytes":1048576}"#,
    );
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = frame["id"].as_str().unwrap_or_default();
        match frame["type"].as_str() {
            Some("negotiate_protocol") => emit(
                &json!({
                    "type": "response",
                    "id": id,
                    "command": "negotiate_protocol",
                    "success": true,
                    "data": { "protocolVersion": 2 }
                })
                .to_string(),
            ),
            Some("get_state") => emit(
                &json!({
                    "type": "response",
                    "id": id,
                    "command": "get_state",
                    "success": true,
                    "data": {
                        "sessionId": SESSION_ID,
                        "model": "anthropic/claude-sonnet-4-5",
                        "thinkingLevels": ["low", "medium", "high"],
                        "isStreaming": false
                    }
                })
                .to_string(),
            ),
            Some("get_login_providers") => emit(
                &json!({
                    "type": "response",
                    "id": id,
                    "command": "get_login_providers",
                    "success": true,
                    "data": {
                        "providers": [
                            {"id": "anthropic", "name": "Anthropic", "available": true, "authenticated": true},
                            {"id": "openai-codex", "name": "OpenAI Codex", "available": true, "authenticated": false}
                        ]
                    }
                })
                .to_string(),
            ),
            Some("login") => {
                let provider = frame["provider"].as_str().unwrap_or("anthropic");
                emit(
                    &json!({
                        "type": "response",
                        "id": id,
                        "command": "login",
                        "success": true,
                        "data": {
                            "provider": provider,
                            "verificationUrl": "https://example.test/device",
                            "userCode": "FAKE-1234"
                        }
                    })
                    .to_string(),
                );
            }
            Some("get_session_stats") => emit(
                &json!({
                    "type": "response",
                    "id": id,
                    "command": "get_session_stats",
                    "success": true,
                    "data": {
                        "tokens": { "input": 100, "output": 20, "reasoning": 0, "cacheRead": 0, "cacheWrite": 0 },
                        "cost": 0.001
                    }
                })
                .to_string(),
            ),
            Some("prompt") => {
                let message = frame["message"].as_str().unwrap_or_default();
                emit(
                    &json!({
                        "type": "response",
                        "id": id,
                        "command": "prompt",
                        "success": true,
                        "data": {}
                    })
                    .to_string(),
                );
                let reply = match std::env::var_os("FAKE_AGENT_OMP_REPLY") {
                    Some(path) => std::fs::read_to_string(path).expect("read scripted OMP reply"),
                    None => format!("omp reply to: {}", turn_message(message).trim()),
                };
                emit(
                    &json!({
                        "type": "message_update",
                        "assistantMessageEvent": {
                            "type": "text_delta",
                            "delta": reply
                        }
                    })
                    .to_string(),
                );
                emit(r#"{"type":"agent_end","isTerminal":true,"aborted":false}"#);
            }
            _ => {}
        }
    }
}

/// Answers `--version`, or misbehaves as `AGENT_ORCH_FAKE_VERSION_MODE` says.
/// Starts three children that leave the turn's process group: one in its own
/// group, one in its own session, and one that stays in the turn's group. Writes
/// the turn's pid and the three child pids to `FAKE_AGENT_PID_FILE`, one per
/// line. With `stay` the turn keeps running; without it the turn exits at once.
// The children are never waited on by design: they must outlive this turn, and stopping them is
// the daemon's job under test.
#[cfg(unix)]
#[allow(clippy::zombie_processes)]
fn detach_children(stay: bool) {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let sleeper = || {
        let mut command = std::process::Command::new("/bin/sleep");
        command
            .arg("600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    };
    let own_group = sleeper()
        .process_group(0)
        .spawn()
        .expect("spawn own-group child");
    let mut own_session = sleeper();
    // SAFETY: setsid runs in the forked child before exec and touches no state
    // shared with the parent.
    unsafe {
        own_session.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let own_session = own_session.spawn().expect("spawn own-session child");
    let shared_group = sleeper().spawn().expect("spawn group child");
    if let Some(path) = std::env::var_os("FAKE_AGENT_PID_FILE") {
        let pids = [
            std::process::id(),
            own_group.id(),
            own_session.id(),
            shared_group.id(),
        ];
        let text: String = pids.iter().map(|pid| format!("{pid}\n")).collect();
        let _ = std::fs::write(path, text);
    }
    if stay {
        std::thread::sleep(Duration::from_secs(600));
    }
}

#[cfg(not(unix))]
fn detach_children(_stay: bool) {}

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
    } else if message.contains("[fake:detach-hang]") {
        detach_children(true);
        return;
    } else if message.contains("[fake:detach]") {
        detach_children(false);
        return;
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
