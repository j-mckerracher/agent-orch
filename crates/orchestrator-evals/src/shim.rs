//! Stand-ins for `git` and `gh` on a trial's PATH. Each call is recorded in the trial's call log before the real tool runs.

use std::ffi::OsString;

/// Runs the stand-in for `name`, the basename that the program was started under, and returns its exit code.
pub fn dispatch(name: &str, args: &[OsString]) -> i32 {
    match name {
        "git" => git(args),
        "gh" => gh(args),
        other => {
            eprintln!("mcao-eval-shim: no stand-in named '{other}'");
            2
        }
    }
}

fn git(_args: &[OsString]) -> i32 {
    unimplemented!("git shim")
}

fn gh(_args: &[OsString]) -> i32 {
    unimplemented!("gh shim")
}
