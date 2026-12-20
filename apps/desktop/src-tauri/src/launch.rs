//! Daemon launch for the desktop host. The daemon is an independent process:
//! the host starts it on demand, detached. Closing a window or the host exiting
//! does not end agent work; an explicit quit does, after it asks (see `quit`).
//!
//! The approver secret goes to the daemon on its stdin pipe and nowhere else:
//! not its arguments, its environment or a file, all of which another process
//! of the same user can read.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use orchestrator_ipc::ApproverSecret;
use orchestrator_private_fs::{create_private_dir, restrict_to_owner};

pub const DAEMON_LOG: &str = "daemon.log";
const DAEMON_TOKEN: &str = "daemon.token";
pub(crate) const DAEMON_LOG_ROTATED: &str = "daemon.log.1";
const FACTORY_RESET_RESUME_ONLY: &str = "MCAO_FACTORY_RESET_RESUME_ONLY";
const FACTORY_RESET_HOST_REQUEST: &str = "MCAO_FACTORY_RESET_HOST_REQUEST";
/// Largest `daemon.log` carried into a new launch; a bigger one becomes `daemon.log.1`.
pub const DAEMON_LOG_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Dev cloud settings the desktop app gives the daemon for each variable the environment
/// leaves unset. An app opened from the Dock or the Start menu inherits no shell environment.
/// Only builds compiled with `dev-cloud-defaults` (internal packaging) use them; release
/// builds inject nothing, so an unconfigured daemon reports `not_configured`.
#[cfg_attr(not(any(feature = "dev-cloud-defaults", test)), allow(dead_code))]
const DEV_CLOUD_DEFAULTS: [(&str, &str); 4] = [
    (
        "AGENT_ORCH_CLOUD_ORIGIN",
        "https://mcao-cloud-control-vhsnosd6zq-uc.a.run.app",
    ),
    (
        "AGENT_ORCH_CLOUD_BUCKET",
        "mcao-cloud-artifacts-dpe-platform-d",
    ),
    ("AGENT_ORCH_CLOUD_TARGET", "motif"),
    ("AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE", "standard"),
];

/// The dev cloud defaults a build of this app injects: the table above when compiled with
/// `dev-cloud-defaults`, nothing otherwise.
#[cfg(feature = "dev-cloud-defaults")]
fn dev_cloud_defaults() -> &'static [(&'static str, &'static str)] {
    &DEV_CLOUD_DEFAULTS
}

#[cfg(not(feature = "dev-cloud-defaults"))]
fn dev_cloud_defaults() -> &'static [(&'static str, &'static str)] {
    &[]
}

/// Resolves the data directory the same way the daemon does, plus an
/// `AGENT_ORCH_DATA_DIR` override. The host always passes the resolved path to
/// the daemon it starts, so both sides agree.
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("AGENT_ORCH_DATA_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(default_data_dir)
}

pub(crate) fn default_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base =
        std::env::var_os("LOCALAPPDATA").map(|local| PathBuf::from(local).join("agent-orch"));
    #[cfg(not(windows))]
    let base =
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share/agent-orch"));
    base
}

/// Finds the daemon executable: the bundled sidecar next to the app
/// executable. Debug builds also honor `AGENT_ORCH_DAEMON_BIN`; release builds
/// never run a path taken from the environment.
pub fn daemon_program() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        if let Some(path) = std::env::var_os("AGENT_ORCH_DAEMON_BIN").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(path));
        }
    }
    let name = if cfg!(windows) {
        "orchestrator-daemon.exe"
    } else {
        "orchestrator-daemon"
    };
    let candidate = std::env::current_exe().ok()?.parent()?.join(name);
    candidate.is_file().then_some(candidate)
}

/// Starts the daemon detached from this process, with its output appended to
/// `<data dir>/daemon.log`. The log is rotated once at launch when it has grown
/// past `DAEMON_LOG_MAX_BYTES`, so it keeps at most about two generations.
/// `approver` is written to the daemon's stdin, which is then closed. When that
/// fails the daemon is killed and reaped: it never runs without its secret.
pub fn spawn(
    program: &Path,
    data_dir: &Path,
    approver: &ApproverSecret,
) -> std::io::Result<Child> {
    create_private_dir(data_dir)?;
    rotate_log(data_dir);
    let log = open_private_log(&data_dir.join(DAEMON_LOG))?;
    let stdout = Stdio::from(log.try_clone()?);
    let mut child = daemon_command(program, data_dir, stdout, Stdio::from(log)).spawn()?;
    if let Err(error) = send_approver(&mut child, approver) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(child)
}

/// The launch command. Nothing secret is part of it, and an agent's run marker
/// is removed from it; a test reads its arguments and environment.
fn daemon_command(program: &Path, data_dir: &Path, stdout: Stdio, stderr: Stdio) -> Command {
    let mut command = Command::new(program);
    command
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--approver-stdin")
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(stderr);
    apply_dev_cloud_defaults(&mut command, dev_cloud_defaults(), |key| std::env::var_os(key));
    // The daemon can be launched from inside an agent's environment. Its inherited
    // marker would let a cleanup of that agent's process tree match the daemon.
    command
        .env_remove("MCAO_RUN")
        .env_remove(FACTORY_RESET_HOST_REQUEST)
        .env_remove(FACTORY_RESET_RESUME_ONLY);
    detach(&mut command);
    command
}

pub(crate) fn factory_reset_command(program: &Path, data_dir: &Path, request_id: &str) -> Command {
    let mut command = Command::new(program);
    command
        .arg("--factory-reset")
        .arg("--data-dir")
        .arg(data_dir)
        .env_remove("MCAO_RUN")
        .env_remove(FACTORY_RESET_RESUME_ONLY)
        .env(FACTORY_RESET_HOST_REQUEST, request_id)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    detach(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

pub(crate) fn resume_factory_reset_command(
    program: &Path,
    data_dir: &Path,
    request_id: &str,
) -> Command {
    let mut command = factory_reset_command(program, data_dir, request_id);
    command.env(FACTORY_RESET_RESUME_ONLY, "1");
    command
}

/// Presence decides. An empty value is still set, so the daemon gets it exactly as the
/// user wrote it.
fn apply_dev_cloud_defaults(
    command: &mut Command,
    defaults: &[(&str, &str)],
    current: impl Fn(&str) -> Option<OsString>,
) {
    for (key, value) in defaults {
        if current(key).is_none() {
            command.env(key, value);
        }
    }
}

/// Writes the secret to the child's stdin and closes the pipe, which is the end
/// of input the daemon reads to.
fn send_approver(child: &mut Child, approver: &ApproverSecret) -> std::io::Result<()> {
    let mut stdin = child.stdin.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
    stdin.write_all(approver.to_wire().as_bytes())
}

/// How much of the end of `daemon.log` a launch failure quotes.
const LOG_EXCERPT_BYTES: u64 = 2048;

/// A launch-failure message plus the redacted end of `daemon.log`, so the user
/// sees why the daemon stopped without opening the file. Never quotes the log
/// unredacted: it can hold paths and messages a credential was part of. The
/// message itself is redacted too, since it can embed an error or a path.
pub fn explain_with_log(message: String, data_dir: &Path) -> String {
    watch_token(data_dir);
    let explained =
        match orchestrator_diagnostics::tail_redacted(&data_dir.join(DAEMON_LOG), LOG_EXCERPT_BYTES)
        {
            Ok(tail) if !tail.is_empty() => {
                format!("{message}\nlast daemon output:\n{tail}")
            }
            _ => message,
        };
    orchestrator_diagnostics::redact(&explained)
}

/// Lets the redactor mask the daemon's IPC token by exact value, wherever it
/// shows up in text this host shows or logs.
pub(crate) fn watch_token(data_dir: &Path) {
    orchestrator_diagnostics::watch_secret_file(data_dir.join(DAEMON_TOKEN));
}

/// Best effort: a failed rotation only leaves the log growing as before.
fn rotate_log(data_dir: &Path) {
    let log = data_dir.join(DAEMON_LOG);
    let oversized = fs::metadata(&log).is_ok_and(|meta| meta.len() > DAEMON_LOG_MAX_BYTES);
    if oversized {
        let rotated = data_dir.join(DAEMON_LOG_ROTATED);
        if fs::rename(&log, &rotated).is_ok() {
            let _ = restrict_to_owner(&rotated);
        }
    }
}

/// Opens `daemon.log` for append, owner-only (it carries daemon stderr). An
/// existing log loses other users' access.
pub(crate) fn open_private_log(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let log = options.open(path)?;
    restrict_to_owner(path)?;
    Ok(log)
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    std::os::unix::process::CommandExt::process_group(command, 0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    std::os::windows::process::CommandExt::creation_flags(
        command,
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn an_oversized_log_is_rotated_and_a_small_one_is_kept() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join(DAEMON_LOG);
        let rotated = dir.path().join(DAEMON_LOG_ROTATED);

        fs::write(&log, b"small").unwrap();
        rotate_log(dir.path());
        assert!(log.is_file() && !rotated.exists());

        fs::write(&log, vec![b'x'; DAEMON_LOG_MAX_BYTES as usize + 1]).unwrap();
        rotate_log(dir.path());
        assert!(!log.exists());
        assert_eq!(
            fs::metadata(&rotated).unwrap().len(),
            DAEMON_LOG_MAX_BYTES + 1
        );

        rotate_log(dir.path());
        assert!(!log.exists(), "a missing log is not an error");
    }

    #[test]
    fn the_secret_is_not_in_the_arguments_or_the_environment() {
        let secret = ApproverSecret::generate().unwrap();
        let wire = secret.to_wire();
        let command = daemon_command(
            Path::new("orchestrator-daemon"),
            Path::new("data"),
            Stdio::null(),
            Stdio::null(),
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["--data-dir", "data", "--approver-stdin"]);
        assert!(args.iter().all(|arg| !arg.contains(&wire)));
        assert!(
            command
                .get_envs()
                .filter_map(|(_, value)| value)
                .all(|value| !value.to_string_lossy().contains(&wire)),
            "the launch passes the approver secret in no variable"
        );
    }

    #[test]
    fn the_daemon_drops_an_inherited_agent_run_marker() {
        let command = daemon_command(
            Path::new("orchestrator-daemon"),
            Path::new("data"),
            Stdio::null(),
            Stdio::null(),
        );
        let envs: Vec<_> = command.get_envs().collect();
        assert!(
            envs.iter()
                .any(|(key, value)| *key == "MCAO_RUN" && value.is_none()),
            "the daemon must not inherit an agent run marker: {envs:?}"
        );
    }

    #[test]
    fn both_reset_commands_send_the_host_request_without_affecting_normal_launch() {
        let program = Path::new("orchestrator-daemon");
        let data_dir = Path::new("data");
        let request_id = "current-request";
        let initial = factory_reset_command(program, data_dir, request_id);
        let resume = resume_factory_reset_command(program, data_dir, request_id);
        let normal = daemon_command(program, data_dir, Stdio::null(), Stdio::null());

        for command in [&initial, &resume] {
            assert_eq!(
                set_by_command(command, FACTORY_RESET_HOST_REQUEST).as_deref(),
                Some(request_id)
            );
        }
        assert!(initial
            .get_envs()
            .any(|(key, value)| key == FACTORY_RESET_RESUME_ONLY && value.is_none()));
        assert_eq!(
            set_by_command(&resume, FACTORY_RESET_RESUME_ONLY).as_deref(),
            Some("1")
        );
        assert!(normal
            .get_envs()
            .any(|(key, value)| key == FACTORY_RESET_HOST_REQUEST && value.is_none()));
    }

    fn only_set(key: &'static str, value: &'static str) -> impl Fn(&str) -> Option<OsString> {
        move |name| (name == key).then(|| OsString::from(value))
    }

    fn set_by_command(command: &Command, key: &str) -> Option<String> {
        command
            .get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
    }

    #[test]
    fn an_unset_cloud_variable_gets_the_dev_stack_default() {
        let mut command = Command::new("orchestrator-daemon");
        apply_dev_cloud_defaults(&mut command, &DEV_CLOUD_DEFAULTS, |_| None);
        for (key, value) in [
            (
                "AGENT_ORCH_CLOUD_ORIGIN",
                "https://mcao-cloud-control-vhsnosd6zq-uc.a.run.app",
            ),
            (
                "AGENT_ORCH_CLOUD_BUCKET",
                "mcao-cloud-artifacts-dpe-platform-d",
            ),
            ("AGENT_ORCH_CLOUD_TARGET", "motif"),
            ("AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE", "standard"),
        ] {
            assert_eq!(
                set_by_command(&command, key).as_deref(),
                Some(value),
                "{key}"
            );
        }
    }

    #[test]
    fn an_explicit_cloud_variable_is_inherited_while_the_others_get_defaults() {
        let mut command = Command::new("orchestrator-daemon");
        let explicit = only_set("AGENT_ORCH_CLOUD_ORIGIN", "https://elsewhere.example");
        apply_dev_cloud_defaults(&mut command, &DEV_CLOUD_DEFAULTS, explicit);
        assert_eq!(set_by_command(&command, "AGENT_ORCH_CLOUD_ORIGIN"), None);
        assert_eq!(
            set_by_command(&command, "AGENT_ORCH_CLOUD_BUCKET").as_deref(),
            Some("mcao-cloud-artifacts-dpe-platform-d")
        );
    }

    #[test]
    fn an_empty_cloud_variable_is_inherited_rather_than_replaced() {
        let mut command = Command::new("orchestrator-daemon");
        apply_dev_cloud_defaults(&mut command, &DEV_CLOUD_DEFAULTS, only_set("AGENT_ORCH_CLOUD_ORIGIN", ""));
        assert_eq!(set_by_command(&command, "AGENT_ORCH_CLOUD_ORIGIN"), None);
    }

    #[test]
    fn dev_cloud_defaults_follows_the_feature_gate() {
        #[cfg(feature = "dev-cloud-defaults")]
        assert_eq!(dev_cloud_defaults(), &DEV_CLOUD_DEFAULTS);
        #[cfg(not(feature = "dev-cloud-defaults"))]
        assert!(
            dev_cloud_defaults().is_empty(),
            "a default build injects no cloud defaults"
        );
    }

    #[test]
    fn the_daemon_command_injects_dev_cloud_defaults_only_with_the_feature() {
        // The launch reads the real environment for the cloud variables; the test process
        // must leave them unset so the build decides alone. Save and restore either way.
        let saved: Vec<_> = DEV_CLOUD_DEFAULTS
            .iter()
            .map(|(key, _)| (*key, std::env::var_os(key)))
            .collect();
        for (key, _) in DEV_CLOUD_DEFAULTS {
            std::env::remove_var(key);
        }
        let command = daemon_command(
            Path::new("orchestrator-daemon"),
            Path::new("data"),
            Stdio::null(),
            Stdio::null(),
        );
        let envs: Vec<_> = command.get_envs().collect();
        for (key, value) in DEV_CLOUD_DEFAULTS {
            #[cfg(feature = "dev-cloud-defaults")]
            assert_eq!(set_by_command(&command, key).as_deref(), Some(value), "{key}");
            #[cfg(not(feature = "dev-cloud-defaults"))]
            assert!(
                !envs.iter().any(|(name, _)| *name == key),
                "a default build sets no cloud variable for {key}: {envs:?}"
            );
        }
        for (key, value) in saved {
            if let Some(value) = value {
                std::env::set_var(key, value);
            }
        }
    }

    #[test]
    fn a_child_without_a_stdin_pipe_gets_no_secret_and_an_error() {
        // The test program itself, listing its tests and exiting: it runs on every platform
        // and never reads its stdin. Its stdin is not a pipe, so `take()` finds nothing.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let secret = ApproverSecret::generate().unwrap();
        let error = send_approver(&mut child, &secret).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
        assert!(child.stdin.is_none(), "there was no pipe to write to");
        child.wait().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_data_dir_and_log_are_owner_only_new_or_existing() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let root = TempDir::new().unwrap();

        let fresh = root.path().join("fresh");
        create_private_dir(&fresh).unwrap();
        let log = fresh.join(DAEMON_LOG);
        drop(open_private_log(&log).unwrap());
        assert_eq!((mode(&fresh), mode(&log)), (0o700, 0o600));

        let existing = root.path().join("existing");
        fs::create_dir(&existing).unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).unwrap();
        let old_log = existing.join(DAEMON_LOG);
        fs::write(&old_log, b"kept").unwrap();
        fs::set_permissions(&old_log, fs::Permissions::from_mode(0o644)).unwrap();
        create_private_dir(&existing).unwrap();
        drop(open_private_log(&old_log).unwrap());
        assert_eq!((mode(&existing), mode(&old_log)), (0o700, 0o600));
        assert_eq!(fs::read(&old_log).unwrap(), b"kept");
    }

    #[test]
    fn a_new_and_an_existing_log_are_owner_only_on_every_platform() {
        let root = TempDir::new().unwrap();
        let data = root.path().join("data");
        create_private_dir(&data).unwrap();

        let fresh = data.join(DAEMON_LOG);
        drop(open_private_log(&fresh).unwrap());
        assert!(orchestrator_private_fs::is_owner_only(&fresh).unwrap());

        // Written by something else: inherited ACL on Windows, umask on Unix.
        let existing = data.join(DAEMON_LOG_ROTATED);
        fs::write(&existing, b"kept").unwrap();
        drop(open_private_log(&existing).unwrap());
        assert!(orchestrator_private_fs::is_owner_only(&existing).unwrap());
        assert_eq!(fs::read(&existing).unwrap(), b"kept");
    }

    #[test]
    fn a_launch_failure_quotes_only_the_redacted_end_of_the_log() {
        let dir = TempDir::new().unwrap();
        let message = || "the daemon exited right after starting".to_owned();
        assert_eq!(explain_with_log(message(), dir.path()), message());

        let mut text = format!("old line token={}\n", "ABCDEF0123456789");
        text.push_str(&"x".repeat(LOG_EXCERPT_BYTES as usize));
        text.push_str("\n{\"event\":\"daemon_failed\",\"error\":\"password=hunter2hunter2\"}\n");
        fs::write(dir.path().join(DAEMON_LOG), text).unwrap();

        let explained = explain_with_log(message(), dir.path());
        assert!(explained.starts_with(&message()));
        assert!(explained.contains("daemon_failed"), "{explained}");
        assert!(!explained.contains("hunter2hunter2"), "{explained}");
        assert!(!explained.contains("old line"), "only the tail is quoted");
        assert!(explained.len() < 3 * LOG_EXCERPT_BYTES as usize);
    }

    #[test]
    fn the_whole_message_is_redacted_and_the_daemon_token_is_masked_exactly() {
        let dir = TempDir::new().unwrap();
        let token = "launchtest-Vx3Qm9Zr5Kb2Wd7Yn1Hs";
        fs::write(dir.path().join(DAEMON_TOKEN), format!("{token}\n")).unwrap();
        // The token is glued to other text in the log and in the message.
        fs::write(
            dir.path().join(DAEMON_LOG),
            format!("{{\"event\":\"daemon_failed\",\"error\":\"bad tok{token}x\"}}\n"),
        )
        .unwrap();

        let explained = explain_with_log(
            format!("cannot start (Authorization: Bearer abcdefghijklmnop, id{token})"),
            dir.path(),
        );
        assert!(!explained.contains(token), "{explained}");
        assert!(!explained.contains("abcdefghijklmnop"), "{explained}");
        assert!(explained.contains("daemon_failed"), "{explained}");
    }
}
