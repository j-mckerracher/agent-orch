//! `hidden.*` checks. A command runs on the delivered tree, rebuilt in a scratch directory from the base fixture and the
//! patch. The hidden tests are overlaid first when the check asks. On macOS the command runs under `sandbox-exec`, which
//! denies the network and every write outside the scratch directory. Other platforms run it unwrapped.
//! shortcut: the macOS sandbox profile is unverified on this build, and other platforms have no sandbox at all.

use super::{decided, inputs, patch};
use crate::manifest::{CheckKind, CheckSpec};
use crate::model::{CheckResult, Error, Outcome, Result, TaskInputs, TrialEvidence};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The most output of each stream that a failure detail quotes.
const TAIL_BYTES: usize = 1200;
/// The directories that follow a program's own directory on the command's PATH.
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// How often a running command is polled for its exit.
const POLL: Duration = Duration::from_millis(20);

pub fn grade(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    let CheckKind::Command {
        argv,
        overlay_hidden,
        repeat,
        timeout_s,
        env,
    } = &spec.kind
    else {
        return decided(spec, Outcome::Error, "not a command check");
    };
    let Some(inputs) = evidence.inputs.as_ref() else {
        return decided(spec, Outcome::Error, "no task inputs in the evidence");
    };
    match run_all(
        evidence,
        inputs,
        argv,
        env,
        *overlay_hidden,
        *repeat,
        *timeout_s,
    ) {
        Ok(None) => decided(spec, Outcome::Pass, format!("{repeat} run(s) passed")),
        Ok(Some(reason)) => decided(spec, Outcome::Fail, reason),
        Err(error) => decided(spec, Outcome::Error, error.to_string()),
    }
}

/// Runs the command `repeat` times. Returns the first failure, or `None` when every run passed.
fn run_all(
    evidence: &TrialEvidence,
    inputs: &TaskInputs,
    argv: &[String],
    env: &[String],
    overlay_hidden: bool,
    repeat: u32,
    timeout_s: u32,
) -> Result<Option<String>> {
    let Some((program, args)) = argv.split_first() else {
        return Err(Error::Message("the command has no program".into()));
    };
    if repeat == 0 {
        return Err(Error::Message("repeat must be at least 1".into()));
    }
    let delivered = patch::delivered(evidence)?;
    let scratch = tempfile::tempdir()?;
    let tree = scratch.path().join("tree");
    inputs::rebuild(inputs, delivered, &tree)?;
    if overlay_hidden {
        let hidden = inputs.task_dir.join("hidden");
        if !hidden.is_dir() {
            return Err(Error::Message(format!("{} is missing", hidden.display())));
        }
        inputs::copy_tree(&hidden, &tree)?;
    }
    let pairs = env
        .iter()
        .map(|pair| {
            pair.split_once('=')
                .ok_or_else(|| Error::Message(format!("{pair} is not NAME=value")))
        })
        .collect::<Result<Vec<_>>>()?;
    let program = resolve(program, &tree)?;
    let timeout = Duration::from_secs(u64::from(timeout_s));
    for run in 1..=repeat {
        let finished = run_once(&program, args, &pairs, &tree, scratch.path(), timeout)?;
        if finished.timed_out {
            return Ok(Some(format!("run {run} timed out after {timeout_s}s")));
        }
        if finished.status != Some(0) {
            return Ok(Some(format!(
                "run {run} exited {:?}: {}",
                finished.status, finished.output
            )));
        }
    }
    Ok(None)
}

/// The program's path. A bare name is looked up on the controller's PATH, and a relative path is taken from the tree.
fn resolve(program: &str, tree: &Path) -> Result<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    if program.contains('/') {
        return Ok(tree.join(program));
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&search)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| Error::Message(format!("{program} is not on PATH")))
}

struct Finished {
    status: Option<i32>,
    timed_out: bool,
    output: String,
}

/// Runs one command in `tree` with a cleared environment. Its output goes to files in `scratch`, not to pipes, so a
/// chatty command cannot block on a full pipe.
fn run_once(
    program: &Path,
    args: &[String],
    env: &[(&str, &str)],
    tree: &Path,
    scratch: &Path,
    timeout: Duration,
) -> Result<Finished> {
    let (home, cargo, target, tmp) = (
        scratch.join("home"),
        scratch.join("cargo"),
        scratch.join("target"),
        scratch.join("tmp"),
    );
    for dir in [&home, &cargo, &target, &tmp] {
        fs::create_dir_all(dir)?;
    }
    let stdout_path = scratch.join("stdout.txt");
    let stderr_path = scratch.join("stderr.txt");
    let path = match program.parent() {
        Some(dir) => format!("{}:{SYSTEM_PATH}", dir.display()),
        None => SYSTEM_PATH.to_owned(),
    };
    let mut command = sandboxed(program, args, scratch)?;
    command
        .current_dir(tree)
        .env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("CARGO_HOME", &cargo)
        .env("CARGO_TARGET_DIR", &target)
        .env("LANG", "en_US.UTF-8")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(File::create(&stdout_path)?)
        .stderr(File::create(&stderr_path)?);
    if let Some(rustup) = rustup_home() {
        command.env("RUSTUP_HOME", rustup);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let started = Instant::now();
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (status.code(), false);
        }
        if started.elapsed() >= timeout {
            kill_group(&mut child);
            child.wait()?;
            break (None, true);
        }
        std::thread::sleep(POLL);
    };
    let output = format!("{}{}", read_tail(&stdout_path)?, read_tail(&stderr_path)?);
    Ok(Finished {
        status,
        timed_out,
        output,
    })
}

/// The command line that runs `program` under the macOS sandbox.
#[cfg(target_os = "macos")]
fn sandboxed(program: &Path, args: &[String], scratch: &Path) -> Result<Command> {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-p")
        .arg(profile(scratch)?)
        .arg(program)
        .args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command)
}

/// The command line that runs `program` with no sandbox.
#[cfg(not(target_os = "macos"))]
fn sandboxed(program: &Path, args: &[String], _scratch: &Path) -> Result<Command> {
    let mut command = Command::new(program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command)
}

/// Allows everything except the network and writes outside the scratch directory and `/dev`. The last matching rule
/// wins, so the write rules come after the deny.
#[cfg(target_os = "macos")]
fn profile(scratch: &Path) -> Result<String> {
    let root = fs::canonicalize(scratch)?;
    Ok(format!(
        "(version 1)\n(allow default)\n(deny network*)\n(deny file-write*)\n\
         (allow file-write* (subpath {}) (subpath \"/dev\"))\n",
        sbpl_string(&root.display().to_string())
    ))
}

#[cfg(target_os = "macos")]
fn sbpl_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The real rustup home. A Rust fixture's toolchain lives there, so the command reads it from there.
fn rustup_home() -> Option<PathBuf> {
    std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".rustup")))
}

/// Stops the command and any process it started. The command leads its own process group, so its group id is its pid.
fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Ok(group) = i32::try_from(child.id()) {
            // SAFETY: killpg sends one signal to a process group and reads no memory. A group that is gone fails with ESRCH.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

/// The last `TAIL_BYTES` of a stream, starting on a character boundary.
fn read_tail(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    let lossy = String::from_utf8_lossy(&bytes);
    let text: &str = &lossy;
    let start = text.len().saturating_sub(TAIL_BYTES);
    let start = (start..=text.len())
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(text.len());
    Ok(text[start..].to_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_nonzero_exit_is_reported_as_a_status() {
        let scratch = tempfile::tempdir().unwrap();
        let tree = scratch.path().join("tree");
        fs::create_dir_all(&tree).unwrap();
        let finished = run_once(
            Path::new("/usr/bin/false"),
            &[],
            &[],
            &tree,
            scratch.path(),
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(finished.status, Some(1));
        assert!(!finished.timed_out);
    }
}
