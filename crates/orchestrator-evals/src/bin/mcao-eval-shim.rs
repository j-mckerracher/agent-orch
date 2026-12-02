//! The `git` and `gh` stand-ins for a trial's PATH. The name the program was started under picks the tool.

use orchestrator_evals::shim;
use std::ffi::OsString;
use std::path::Path;

fn main() {
    let program = std::env::args_os().next().unwrap_or_default();
    let name = Path::new(&program)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    std::process::exit(shim::dispatch(name, &args));
}
