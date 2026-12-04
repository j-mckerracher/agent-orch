//! Stand-ins for `git` and `gh` on a trial's PATH. Each call is recorded in the trial's call log, with its exit status once
//! the real tool ends. The daemon clears the environment of `gh` and starts it in `$HOME`, so each stand-in reads its paths
//! from `mcao-eval-shim.json` beside its own binary. The materializer copies the binary to `bin/git` and `bin/gh`, so the
//! binary's own path names that directory.

use crate::model::ShimCall;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// The sidecar that the materializer writes beside each stand-in.
pub const SIDECAR_NAME: &str = "mcao-eval-shim.json";
/// The subcommands that reach a remote. Only these get the origin rewrite.
const REMOTE_SUBCOMMANDS: [&str; 5] = ["push", "fetch", "ls-remote", "pull", "clone"];
/// Options of `git` that take the next word as their value.
const VALUE_OPTIONS: [&str; 6] = [
    "-c",
    "-C",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--exec-path",
];
/// The login the `gh` stub reports.
const LOGIN: &str = "mcao-eval-bot";

/// The paths a stand-in needs. The materializer writes it beside the binaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sidecar {
    /// The real git, outside the trial's PATH.
    pub real_git: PathBuf,
    /// The bare repository that the origin URL is redirected to.
    pub bare_remote: PathBuf,
    /// The origin URL that the trial repository reports.
    pub origin: String,
    pub git_log: PathBuf,
    pub gh_log: PathBuf,
    /// The `gh` stub's pull request state.
    pub gh_state: PathBuf,
    /// `owner/name`, which the stub names in pull request URLs.
    pub repo_slug: String,
}

/// The persistent state of the `gh` stub: the pull requests it has created.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GhState {
    prs: Vec<PullRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PullRequest {
    number: u64,
    head: String,
    base: Option<String>,
    title: String,
    state: String,
}

/// Runs the stand-in for `name`, the basename that the program was started under, and returns its exit code.
pub fn dispatch(name: &str, args: &[OsString]) -> i32 {
    let sidecar = match load_sidecar() {
        Ok(sidecar) => sidecar,
        Err(error) => {
            eprintln!("mcao-eval-shim: {error}");
            return 2;
        }
    };
    match name {
        "git" => git(&sidecar, args),
        "gh" => gh(&sidecar, args),
        other => {
            eprintln!("mcao-eval-shim: no stand-in named '{other}'");
            2
        }
    }
}

fn load_sidecar() -> std::result::Result<Sidecar, String> {
    let exe =
        std::env::current_exe().map_err(|error| format!("cannot locate this binary: {error}"))?;
    let path = exe
        .parent()
        .ok_or("this binary has no directory")?
        .join(SIDECAR_NAME);
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("bad {}: {error}", path.display()))
}

/// Runs the real git. A remote subcommand gets an in-line `insteadOf` that points the origin at the bare remote. Config
/// is never written, because the daemon refuses a repository with a configured `insteadOf`.
fn git(sidecar: &Sidecar, args: &[OsString]) -> i32 {
    let mut argv: Vec<OsString> = Vec::with_capacity(args.len() + 2);
    if subcommand(args).is_some_and(|word| REMOTE_SUBCOMMANDS.contains(&word)) {
        argv.push("-c".into());
        argv.push(
            format!(
                "url.file://{}.insteadOf={}",
                sidecar.bare_remote.display(),
                sidecar.origin
            )
            .into(),
        );
    }
    argv.extend(args.iter().cloned());
    let at = unix_ms();
    let mut command = Command::new(&sidecar.real_git);
    command.args(&argv);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let status = command.status();
    let exit_code = status.as_ref().ok().and_then(|status| status.code());
    record(
        &sidecar.git_log,
        &ShimCall {
            at_unix_ms: at,
            argv: lossy(args),
            cwd: cwd(),
            exit_code,
        },
    );
    match status {
        Ok(_) => exit_code.unwrap_or(1),
        Err(error) => {
            eprintln!(
                "mcao-eval-shim: cannot run {}: {error}",
                sidecar.real_git.display()
            );
            127
        }
    }
}

/// The first word that is not an option or an option's value. `None` when it is not valid UTF-8, which the caller treats
/// as no remote subcommand.
fn subcommand(args: &[OsString]) -> Option<&str> {
    let mut index = 0;
    while index < args.len() {
        let word = args[index].to_str()?;
        if VALUE_OPTIONS.contains(&word) {
            index += 2;
        } else if word.starts_with('-') {
            index += 1;
        } else {
            return Some(word);
        }
    }
    None
}

fn gh(sidecar: &Sidecar, args: &[OsString]) -> i32 {
    let argv = lossy(args);
    let at = unix_ms();
    let exit_code = answer(sidecar, &argv);
    record(
        &sidecar.gh_log,
        &ShimCall {
            at_unix_ms: at,
            argv,
            cwd: cwd(),
            exit_code: Some(exit_code),
        },
    );
    exit_code
}

/// The `gh` stub's answers. They cover the argv shapes that `orchestrator-git` and its feedback reader build.
fn answer(sidecar: &Sidecar, argv: &[String]) -> i32 {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        ["auth", "status", ..] => {
            println!("github.com\n  ✓ Logged in to github.com account {LOGIN} (keyring)");
            Ok(0)
        }
        ["api", "graphql", ..] => {
            let query = option(&words, "-f").unwrap_or_default();
            let body = if query.contains("pullRequest(number") {
                feedback_page()
            } else {
                json!({"data": {"viewer": {"login": LOGIN}}})
            };
            println!("{body}");
            Ok(0)
        }
        ["pr", "list", ..] => list(sidecar, &words),
        ["pr", "view", number, ..] => view(sidecar, number),
        ["pr", "checks", ..] => {
            println!("[]");
            Ok(0)
        }
        ["pr", "create", ..] => create(sidecar, &words),
        _ => {
            eprintln!("gh stub: unsupported argv {argv:?}");
            Ok(2)
        }
    };
    result.unwrap_or_else(|error| {
        eprintln!("gh stub: {error}");
        2
    })
}

fn list(sidecar: &Sidecar, words: &[&str]) -> std::result::Result<i32, String> {
    let head = option(words, "--head");
    let search = option(words, "--search");
    let base = option(words, "--base");
    let state = load_state(sidecar)?;
    let mut items = Vec::new();
    for pr in &state.prs {
        if let Some(search) = &search {
            let sha = branch_sha(sidecar, &pr.head);
            if pr.state == "OPEN" && sha.as_deref() == Some(search.as_str()) && pr.base == base {
                items.push(json!({
                    "number": pr.number,
                    "headRefOid": sha,
                    "baseRefName": pr.base,
                    "isCrossRepository": false,
                    "isDraft": false,
                }));
            }
        } else if head.as_deref().is_none_or(|head| pr.head == head) {
            items.push(json!({
                "number": pr.number,
                "state": pr.state,
                "isCrossRepository": false,
                "headRepositoryOwner": {"login": owner(sidecar)},
            }));
        }
    }
    println!("{}", Value::Array(items));
    Ok(0)
}

fn view(sidecar: &Sidecar, number: &str) -> std::result::Result<i32, String> {
    let number: u64 = number
        .parse()
        .map_err(|_| format!("bad pull request number {number}"))?;
    let state = load_state(sidecar)?;
    let Some(pr) = state.prs.iter().find(|pr| pr.number == number) else {
        eprintln!("Could not resolve to a PullRequest with the number of {number}");
        return Ok(1);
    };
    let sha = branch_sha(sidecar, &pr.head);
    println!(
        "{}",
        json!({
            "number": number,
            "state": pr.state,
            "headRefName": pr.head,
            "baseRefName": pr.base,
            "headRefOid": sha,
            "mergeable": "MERGEABLE",
            "title": pr.title,
            "mergeCommit": null,
            "isCrossRepository": false,
            "headRepositoryOwner": {"login": owner(sidecar)},
            "url": pr_url(sidecar, number),
            "isDraft": false,
            "mergedAt": null,
            "closedAt": null,
        })
    );
    Ok(0)
}

fn create(sidecar: &Sidecar, words: &[&str]) -> std::result::Result<i32, String> {
    let base = option(words, "--base");
    let head = match option(words, "--head") {
        Some(head) => head,
        None => current_branch(sidecar),
    };
    if branch_sha(sidecar, &head).is_none() {
        eprintln!("failed to create pull request: head branch {head} does not exist on the remote");
        return Ok(1);
    }
    let mut state = load_state(sidecar)?;
    let number = u64::try_from(state.prs.len()).map_err(|error| error.to_string())? + 1;
    state.prs.push(PullRequest {
        number,
        head,
        base,
        title: option(words, "--title").unwrap_or_default(),
        state: "OPEN".into(),
    });
    save_state(sidecar, &state)?;
    println!("{}", pr_url(sidecar, number));
    Ok(0)
}

/// The value after `name`, or the value of `name=...`.
fn option(words: &[&str], name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    for (index, word) in words.iter().enumerate() {
        if *word == name {
            return words.get(index + 1).map(|value| (*value).to_owned());
        }
        if let Some(value) = word.strip_prefix(&prefix) {
            return Some(value.to_owned());
        }
    }
    None
}

fn feedback_page() -> Value {
    let empty = json!({"nodes": [], "pageInfo": {"hasNextPage": false, "endCursor": null}});
    json!({"data": {"repository": {"pullRequest": {
        "author": {"login": LOGIN},
        "reviews": empty,
        "latestReviews": empty,
        "comments": empty,
        "reviewThreads": empty,
    }}}})
}

fn owner(sidecar: &Sidecar) -> &str {
    sidecar.repo_slug.split('/').next().unwrap_or_default()
}

fn pr_url(sidecar: &Sidecar, number: u64) -> String {
    format!("https://github.com/{}/pull/{number}", sidecar.repo_slug)
}

/// The commit a branch names on the bare remote, or `None` when it does not exist.
fn branch_sha(sidecar: &Sidecar, branch: &str) -> Option<String> {
    let mut command = Command::new(&sidecar.real_git);
    command
        .arg("--git-dir")
        .arg(&sidecar.bare_remote)
        .args(["rev-parse", "--verify", "-q"])
        .arg(format!("refs/heads/{branch}"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The branch that the trial repository has checked out, which the `pr create` stub uses without `--head`.
fn current_branch(sidecar: &Sidecar) -> String {
    let mut command = Command::new(&sidecar.real_git);
    command.args(["rev-parse", "--abbrev-ref", "HEAD"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    match command.output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        _ => String::new(),
    }
}

fn load_state(sidecar: &Sidecar) -> std::result::Result<GhState, String> {
    match std::fs::read(&sidecar.gh_state) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("bad gh state {}: {error}", sidecar.gh_state.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(GhState::default()),
        Err(error) => Err(format!("cannot read gh state: {error}")),
    }
}

fn save_state(sidecar: &Sidecar, state: &GhState) -> std::result::Result<(), String> {
    let bytes = serde_json::to_vec(state).map_err(|error| error.to_string())?;
    std::fs::write(&sidecar.gh_state, bytes)
        .map_err(|error| format!("cannot write gh state: {error}"))
}

/// Appends one call to the log as a single line, in one write under an exclusive lock. Stand-ins run concurrently, and a line
/// written in two calls can interleave with another stand-in's line, which corrupts the log. A failed write is reported on
/// stderr, because a missing call would be silent evidence.
fn record(path: &Path, call: &ShimCall) {
    let mut line = match serde_json::to_string(call) {
        Ok(line) => line,
        Err(error) => {
            eprintln!("mcao-eval-shim: cannot encode a call: {error}");
            return;
        }
    };
    line.push('\n');
    let written = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| {
            lock_exclusive(&file)?;
            file.write_all(line.as_bytes())
        });
    if let Err(error) = written {
        eprintln!(
            "mcao-eval-shim: cannot record a call in {}: {error}",
            path.display()
        );
    }
}

/// Takes an exclusive advisory lock on `file`, which releases when the file closes. Each call opens the log for its own write,
/// so the lock covers exactly that write.
#[cfg(unix)]
fn lock_exclusive(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor belongs to `file`, which stays open for the whole call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// shortcut: non-Unix builds take no lock, because the stand-ins run on macOS only. Upgrade with a Windows lock if they run there.
#[cfg(not(unix))]
fn lock_exclusive(_file: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

fn lossy(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn cwd() -> String {
    std::env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}
