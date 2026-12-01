//! Dry readiness check for a task's verification commands before an unattended run (DPES-782).
//!
//! Each selected command must resolve on the PATH the verifier launches with, and its working
//! directory must exist. For a few known toolchain binaries named on that PATH, `--version` also
//! runs under the verifier's launch environment. A path such as `./tool` is resolved against the
//! project root and never run. The project's own checks never run here.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use orchestrator_diagnostics::{redact, truncate};
use orchestrator_git::env_policy::EnvPolicy;
use orchestrator_git::verification::TOOLCHAIN_ENV;

/// The diagnostics event an admission logs when a selected command is not ready.
pub(crate) const NOT_READY: &str = "verification_not_ready";

/// The longest one `--version` probe may run.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// The longest all probes of one admission may take together.
const PROBE_BUDGET: Duration = Duration::from_secs(5);
/// How long a ready result serves the same project and command set.
const CACHE_TTL: Duration = Duration::from_secs(30);
// shortcut: other tools are only resolved, so a script whose interpreter is missing passes; add its probe here when that bites.
const VERSION_PROBES: &[&str] = &["cargo", "rustc", "npm", "node", "git"];

/// The outcome of checking one run's commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Readiness {
    Ready,
    NotReady(Vec<CommandFailure>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandFailure {
    /// The command as the operator wrote it, redacted and bounded.
    pub(crate) command: String,
    pub(crate) reason: Failure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    ToolMissing,
    NotExecutable,
    WorkingDirectoryMissing,
    /// The probe's one-line, redacted reason.
    ProbeFailed(String),
    ProbeTimedOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProbeRun {
    Succeeded,
    Failed(String),
    TimedOut,
}

/// Runs a `--version` probe. Tests substitute a fake, so they never launch a process.
pub(crate) trait ProbeRunner {
    fn version(&self, program: &Path, cwd: &Path, timeout: Duration) -> ProbeRun;
}

/// Launches the probe with no shell, the verifier's launch environment, and closed stdio.
pub(crate) struct SystemProbe;

impl ProbeRunner for SystemProbe {
    fn version(&self, program: &Path, cwd: &Path, timeout: Duration) -> ProbeRun {
        let mut command = Command::new(program);
        command
            .arg("--version")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        EnvPolicy::for_launch(TOOLCHAIN_ENV).apply(&mut command);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return ProbeRun::Failed(sanitize(&error.to_string())),
        };
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return ProbeRun::Succeeded,
                Ok(Some(status)) => {
                    let mut stderr = String::new();
                    if let Some(mut pipe) = child.stderr.take() {
                        let _ = pipe.read_to_string(&mut stderr);
                    }
                    let line = stderr.lines().map(str::trim).find(|line| !line.is_empty());
                    let reason =
                        line.map_or_else(|| format!("exit status {status}"), str::to_owned);
                    return ProbeRun::Failed(sanitize(&reason));
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return ProbeRun::TimedOut;
                }
                Err(error) => return ProbeRun::Failed(sanitize(&error.to_string())),
            }
        }
    }
}

/// The PATH the verifier launches with, read the way its launch environment reads it.
pub(crate) fn launch_path() -> Option<OsString> {
    EnvPolicy::for_launch(TOOLCHAIN_ENV)
        .from_process_env()
        .into_iter()
        .find(|(name, _)| {
            name.to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("PATH"))
        })
        .map(|(_, value)| value)
}

/// Checks every command of one run against one shared probe budget.
pub(crate) fn check(
    commands: &[Vec<String>],
    cwd: &Path,
    search_path: Option<&OsStr>,
    probe: &dyn ProbeRunner,
) -> Readiness {
    let deadline = Instant::now() + PROBE_BUDGET;
    let failures: Vec<CommandFailure> = commands
        .iter()
        .filter_map(|argv| {
            check_command(argv, cwd, search_path, probe, deadline).map(|reason| CommandFailure {
                command: sanitize(&argv.join(" ")),
                reason,
            })
        })
        .collect();
    if failures.is_empty() {
        Readiness::Ready
    } else {
        Readiness::NotReady(failures)
    }
}

/// One clause per failing command, each with the fix an operator can make.
pub(crate) fn describe(failures: &[CommandFailure]) -> String {
    failures
        .iter()
        .map(|failure| {
            let fix = match &failure.reason {
                Failure::ToolMissing => {
                    "not found on the verifier's PATH; install it or fix PATH".to_owned()
                }
                Failure::NotExecutable => "found but not executable; fix its file mode".to_owned(),
                Failure::WorkingDirectoryMissing => {
                    "the project root does not exist; re-register the project".to_owned()
                }
                Failure::ProbeFailed(reason) => format!("`--version` failed: {reason}"),
                Failure::ProbeTimedOut => format!("no answer within {}s", PROBE_TIMEOUT.as_secs()),
            };
            format!("`{}`: {fix}", failure.command)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Recent results per project. An entry serves only the command set it was checked for.
#[derive(Default)]
pub(crate) struct ReadinessCache {
    entries: HashMap<String, CachedCheck>,
}

struct CachedCheck {
    commands: Vec<Vec<String>>,
    checked_at: Instant,
    readiness: Readiness,
}

impl ReadinessCache {
    pub(crate) fn fresh(
        &self,
        project: &str,
        commands: &[Vec<String>],
        now: Instant,
    ) -> Option<Readiness> {
        self.entries
            .get(project)
            .filter(|entry| {
                entry.commands == commands
                    && now.saturating_duration_since(entry.checked_at) < CACHE_TTL
            })
            .map(|entry| entry.readiness.clone())
    }

    pub(crate) fn store(
        &mut self,
        project: &str,
        commands: &[Vec<String>],
        now: Instant,
        readiness: Readiness,
    ) {
        // A refusal is never reused, so a fixed tool passes on the next submit.
        if matches!(readiness, Readiness::NotReady(_)) {
            self.entries.remove(project);
            return;
        }
        let entry = CachedCheck {
            commands: commands.to_vec(),
            checked_at: now,
            readiness,
        };
        self.entries.insert(project.to_owned(), entry);
    }
}

/// Why one command cannot run, or `None` when it looks ready. `deadline` bounds its probe.
fn check_command(
    argv: &[String],
    cwd: &Path,
    search_path: Option<&OsStr>,
    probe: &dyn ProbeRunner,
    deadline: Instant,
) -> Option<Failure> {
    if !cwd.is_dir() {
        return Some(Failure::WorkingDirectoryMissing);
    }
    let Some(program) = argv.first() else {
        return Some(Failure::ToolMissing);
    };
    let path = match lookup(program, cwd, search_path) {
        Lookup::Found(path) => path,
        Lookup::NotExecutable => return Some(Failure::NotExecutable),
        Lookup::Missing => return Some(Failure::ToolMissing),
    };
    if !is_bare(program) || !is_version_probe(program) {
        return None;
    }
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Some(Failure::ProbeTimedOut);
    }
    match probe.version(&path, cwd, PROBE_TIMEOUT.min(left)) {
        ProbeRun::Succeeded => None,
        ProbeRun::Failed(reason) => Some(Failure::ProbeFailed(reason)),
        ProbeRun::TimedOut => Some(Failure::ProbeTimedOut),
    }
}

enum Lookup {
    Found(PathBuf),
    NotExecutable,
    Missing,
}

/// A bare name is searched on the launch PATH; a name with a directory part is a path.
fn is_bare(program: &str) -> bool {
    Path::new(program).components().count() == 1
}

/// Mirrors what the launch would try, in order. A name with a directory part resolves against
/// the working directory; a bare name searches the launch PATH.
fn lookup(program: &str, cwd: &Path, search_path: Option<&OsStr>) -> Lookup {
    let dirs: Vec<PathBuf> = if is_bare(program) {
        search_path
            .into_iter()
            .flat_map(|path| std::env::split_paths(path))
            .map(|dir| cwd.join(dir))
            .collect()
    } else {
        vec![cwd.to_path_buf()]
    };
    let mut found_unexecutable = false;
    for dir in dirs {
        for candidate in candidates(program, &dir) {
            if candidate.is_file() {
                if is_executable(&candidate) {
                    return Lookup::Found(candidate);
                }
                found_unexecutable = true;
            }
        }
    }
    if found_unexecutable {
        Lookup::NotExecutable
    } else {
        Lookup::Missing
    }
}

/// The file names one directory may hold for `program`. Windows also tries `.exe`, as
/// CreateProcess does for a bare name.
fn candidates(program: &str, dir: &Path) -> Vec<PathBuf> {
    let mut names = vec![dir.join(program)];
    if cfg!(windows) && Path::new(program).extension().is_none() {
        names.push(dir.join(format!("{program}.exe")));
    }
    names
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

/// Windows decides runnability by file name, so the `is_file` check is the whole test there.
#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

fn is_version_probe(program: &str) -> bool {
    Path::new(program)
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|stem| VERSION_PROBES.contains(&stem))
}

/// Keeps a probe message or command to one redacted line of bounded length.
fn sanitize(text: &str) -> String {
    redact(&truncate(text, 160))
}

#[cfg(test)]
#[path = "verification_readiness_tests.rs"]
mod tests;
