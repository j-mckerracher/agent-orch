//! Scripted fake OMP child for interactive_contract_suite.rs.
//!
//! Emits `ready`, answers `negotiate_protocol` and `get_state` automatically,
//! logs every stdin line to `stdin.log`, and plays `turns.txt` blocks on each
//! `prompt` command. When `silent` file exists, exits immediately before `ready`.
//! `login` answers like OMP 19.4: an `open_url` request, a "paste the code" `input` prompt, then
//! a successful response.

use std::io::{self, BufRead, Write};

const SESSION_ID: &str = "01950000-0000-7000-8000-0000000000aa";

/// The string value of a top-level `key` in a one-line JSON object. Nested objects and arrays are
/// skipped, so an `images` entry's own `type` cannot shadow the frame's `type`.
fn top_level_str<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let bytes = line.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end] != b'"' {
                    end += if bytes[end] == b'\\' { 2 } else { 1 };
                }
                i = end + 1;
                let is_top_level_key = depth == 1
                    && line.get(start..end) == Some(key)
                    && bytes.get(i) == Some(&b':')
                    && bytes.get(i + 1) == Some(&b'"');
                if is_top_level_key {
                    let value = &line[i + 2..];
                    return Some(&value[..value.find('"')?]);
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn main() {
    if std::path::Path::new("silent").exists() {
        std::process::exit(0);
    }

    let script = std::fs::read_to_string("script.jsonl").unwrap_or_default();
    let mut turn_blocks: Vec<Vec<String>> = vec![Vec::new()];
    for line in script.lines() {
        if line == "---" {
            turn_blocks.push(Vec::new());
        } else if !line.is_empty() {
            turn_blocks.last_mut().unwrap().push(line.to_owned());
        }
    }
    let mut turns = turn_blocks.into_iter();
    let mut log = std::fs::File::create("stdin.log").expect("stdin.log");
    let mut stdout = io::stdout();

    writeln!(
        stdout,
        r#"{{"type":"ready","protocolVersion":1,"supportedProtocolVersions":[1,2],"maxFrameBytes":1048576}}"#
    )
    .unwrap();
    stdout.flush().unwrap();

    for line in io::stdin().lock().lines() {
        let line = line.expect("read stdin");
        writeln!(log, "{line}").unwrap();
        log.flush().unwrap();

        let msg_type = top_level_str(&line, "type").unwrap_or("");
        let req_id = top_level_str(&line, "id").unwrap_or("");

        match msg_type {
            "negotiate_protocol" => {
                writeln!(
                    stdout,
                    r#"{{"type":"response","id":"{req_id}","command":"negotiate_protocol","success":true,"data":{{"protocolVersion":2}}}}"#
                )
                .unwrap();
                stdout.flush().unwrap();
            }
            "get_state" => {
                writeln!(
                    stdout,
                    r#"{{"type":"response","id":"{req_id}","command":"get_state","success":true,"data":{{"sessionId":"{SESSION_ID}","model":"anthropic/claude-sonnet-4-5","thinkingLevels":["low","medium","high"],"isStreaming":false}}}}"#
                )
                .unwrap();
                stdout.flush().unwrap();
            }
            "prompt" => {
                if let Some(block) = turns.next() {
                    for frame in block {
                        writeln!(stdout, "{frame}").unwrap();
                    }
                    stdout.flush().unwrap();
                }
            }
            "steer" => {
                writeln!(
                    stdout,
                    r#"{{"type":"response","id":"{req_id}","command":"steer","success":true,"data":{{"disposition":"handled"}}}}"#
                )
                .unwrap();
                stdout.flush().unwrap();
            }
            "login" => {
                // OMP's frames for an OAuth login: the page to open, a manual-code prompt that races
                // the browser callback, then the answer once the browser step ends.
                writeln!(
                    stdout,
                    r#"{{"type":"extension_ui_request","id":"ui-login-url","method":"open_url","url":"https://auth.example.test/authorize","launchUrl":"http://localhost:1455/launch","instructions":"Finish sign-in in your browser."}}"#
                )
                .unwrap();
                writeln!(
                    stdout,
                    r#"{{"type":"extension_ui_request","id":"ui-login-code","method":"input","title":"Paste the authorization code (or full redirect URL):"}}"#
                )
                .unwrap();
                writeln!(
                    stdout,
                    r#"{{"type":"response","id":"{req_id}","command":"login","success":true,"data":{{"providerId":"anthropic"}}}}"#
                )
                .unwrap();
                stdout.flush().unwrap();
            }
            "extension_ui_response" => {}
            _ => {}
        }
    }

    let code = std::fs::read_to_string("exit_code")
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    std::process::exit(code);
}
