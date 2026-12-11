//! Scripted stand-in for `copilot --acp`, used by copilot_acp_adapter and interactive contract tests.
//!
//! Runs in the test's working directory. It records its argv to `argv.txt`, then logs each stdin
//! line to `stdin.log` and exits with the status in `exit_code` (default 0) once stdin closes.
//!
//! `script.txt` is split into blocks at lines that read `---`, as in the Claude fake: block 0 prints
//! at startup and each later stdin line prints the next block. An empty script exits at once, which
//! models a child that dies before answering the handshake.

use std::io::{self, BufRead, Write};

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // One argument per line, each terminated, so an empty argument survives `lines()`.
    let recorded: String = argv.iter().map(|arg| format!("{arg}\n")).collect();
    std::fs::write("argv.txt", recorded).expect("record argv");
    let script = std::fs::read_to_string("script.txt").expect("script.txt");
    if script.is_empty() {
        return;
    }
    let mut replies = blocks(&script).into_iter();
    let mut log = std::fs::File::create("stdin.log").expect("stdin.log");
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    print_block(&mut stdout, &mut stderr, replies.next());
    for line in io::stdin().lock().lines() {
        writeln!(log, "{}", line.expect("stdin line")).expect("log line");
        log.flush().expect("flush log");
        print_block(&mut stdout, &mut stderr, replies.next());
    }
    std::process::exit(exit_code());
}

/// The script's blocks in order. Block 0 is everything before the first separator.
fn blocks(script: &str) -> Vec<Vec<&str>> {
    let mut blocks: Vec<Vec<&str>> = vec![Vec::new()];
    for line in script.lines() {
        match line {
            "---" => blocks.push(Vec::new()),
            _ => blocks.last_mut().expect("at least one block").push(line),
        }
    }
    blocks
}

fn print_block(out: &mut impl Write, err: &mut impl Write, block: Option<Vec<&str>>) {
    for line in block.unwrap_or_default() {
        if line == "exit!" {
            out.flush().expect("flush");
            err.flush().expect("flush");
            std::process::exit(exit_code());
        }
        if let Some(text) = line.strip_prefix("stderr:") {
            writeln!(err, "{text}").expect("stderr line");
            err.flush().expect("flush");
        } else {
            writeln!(out, "{line}").expect("stdout line");
        }
    }
    out.flush().expect("flush");
}

fn exit_code() -> i32 {
    std::fs::read_to_string("exit_code")
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}
