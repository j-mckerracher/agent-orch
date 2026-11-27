//! Scripted stand-in for `claude` in stream-json mode, used by claude_code_stream_adapter tests.
//!
//! Runs with its working directory set to the test's temp directory. It records its argv to
//! `argv.txt`, then logs each stdin line to `stdin.log` and exits with the status in `exit_code`
//! (default 0) once stdin closes.
//!
//! `script.jsonl` is split into blocks at lines that read `---`. Block 0 prints at startup. Each
//! stdin line after that prints the next block, so a block is the reply to one frame the adapter
//! wrote. A script with no separator prints everything at startup.

use std::io::{self, BufRead, Write};

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // One argument per line, each terminated, so an empty argument survives `lines()`.
    let recorded: String = argv.iter().map(|arg| format!("{arg}\n")).collect();
    std::fs::write("argv.txt", recorded).expect("record argv");
    let script = std::fs::read_to_string("script.jsonl").expect("read script");
    let mut replies = blocks(&script).into_iter();
    let mut log = std::fs::File::create("stdin.log").expect("create stdin log");
    let mut stdout = io::stdout();
    print_block(&mut stdout, replies.next());
    for line in io::stdin().lock().lines() {
        let line = line.expect("read stdin");
        writeln!(log, "{line}").expect("log stdin line");
        log.flush().expect("flush stdin log");
        print_block(&mut stdout, replies.next());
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

fn print_block(out: &mut impl Write, block: Option<Vec<&str>>) {
    for line in block.unwrap_or_default() {
        writeln!(out, "{line}").expect("print script line");
    }
    out.flush().expect("flush script");
}

fn exit_code() -> i32 {
    std::fs::read_to_string("exit_code")
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}
