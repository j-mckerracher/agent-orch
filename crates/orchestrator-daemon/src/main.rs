//! On-demand daemon entry point for authenticated local task APIs. Updated: 2026-11-08T17:34:31+00:00.
//! It accepts `--data-dir`. Its default is `$HOME/.local/share/agent-orch` on
//! Unix and `%LOCALAPPDATA%/agent-orch` on Windows. If the platform variable is
//! unset, it uses `<current-dir>/.agent-orch`. Acquire the data lock before
//! creating IPC token or socket.
//!
//! It also accepts `--approver-stdin`: the desktop host that started it writes
//! the approver secret to its stdin and closes the pipe. The daemon reads it
//! before it creates anything, so a missing or malformed secret ends the start.
//! Without the flag the daemon never reads stdin and no session can approve.
//!
//! SIGTERM, SIGINT and SIGHUP stop it cleanly (see `stop_signals`). On Windows the
//! daemon is spawned detached with no console, so console control events never
//! reach it; a stop there is the IPC `shutdown` call or a process termination.
mod activity;
mod api;
mod base_resolver;
mod battery;
mod executor;
mod factory_reset;
mod github_context;
mod health_audit;
mod idempotency;
mod jira_cli;
// Nothing starts a turn server until the turn wiring lands, so it is dead code until then.
#[allow(dead_code)]
mod mcp_relay;
#[allow(dead_code)]
mod mcp_server;
mod provider_limits;
mod retention;
mod role_choices;
mod skill_install;
mod skill_inventory;
mod skill_validate;
mod steer;
mod stop_signals;
mod suggested_checks;
mod task_view;
mod tool_audit;
mod turn_command;
mod verification_readiness;

use api::{admission::AdmissionConfig, DaemonApi};
use executor::{CloudCaps, ExecutorConfig};
use orchestrator_diagnostics::{install_panic_hook, Diagnostics};
use orchestrator_ipc::{ApproverSecret, Server, ServerConfig};
use orchestrator_private_fs::{
    ensure_desktop_reset_complete, DataDirectoryLock, DESKTOP_FACTORY_RESET_PENDING,
};
use orchestrator_store::SqliteStore;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const USAGE: &str = "usage: orchestrator-daemon [--data-dir PATH] [--approver-stdin]";
/// Fixed on purpose: whatever was on stdin must never come back in a log line.
const APPROVER_REJECTED: &str = "approver secret on stdin is missing or malformed";

fn main() {
    let mut command = std::env::args_os().skip(1);
    if command.next().is_some_and(|arg| arg == factory_reset::FLAG) {
        match factory_reset::run(command) {
            Ok(Some(archive)) => println!("{}", archive.display()),
            Ok(None) => println!("Factory reset complete."),
            Err(error) => {
                eprintln!("Factory reset refused or incomplete: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    // The MCP relay runs before diagnostics, the data lock, the approver stdin and the IPC
    // server: it never reads or locks the data directory and never starts a daemon.
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg == mcp_relay::RELAY_FLAG)
    {
        std::process::exit(mcp_relay::run(std::env::args_os().skip(1)));
    }
    // A daemon started from inside an agent inherits that agent's run marker. Dropping it here,
    // before any thread exists, keeps the marker out of this daemon's own children.
    orchestrator_runtime::process_tree::remove_inherited_run_marker();
    // A Finder-launched app hands the daemon launchd's minimal PATH, and every agent and
    // shell it starts inherits it, so Homebrew CLIs such as `gh` were "not found".
    if let Some(path) =
        orchestrator_agents::path_with_install_dirs(std::env::var_os("PATH").as_deref())
    {
        std::env::set_var("PATH", path);
    }
    // Self-update is off for every OMP launch (docs/design/omp-backend.md section 1). Set before any thread
    // starts, so the OMP adapters forward it to their children whatever the user's environment says.
    std::env::set_var("OMP_NO_UPDATE_CHECK", "1");
    let diagnostics = Diagnostics::stderr();
    install_panic_hook(diagnostics.clone(), "daemon");
    diagnostics.info(
        "daemon",
        "daemon_start",
        &[
            ("version", env!("CARGO_PKG_VERSION")),
            ("pid", &std::process::id().to_string()),
        ],
    );
    let stopping = Arc::new(AtomicBool::new(false));
    if let Err(error) = stop_signals::install(stopping.clone(), diagnostics.clone()) {
        diagnostics.error(
            "daemon",
            "stop_signals_unavailable",
            &[
                ("error", &error.to_string()),
                (
                    "recovery",
                    "a signal ends the daemon without a clean stop; the next start stops its orphaned agents",
                ),
            ],
        );
    }
    if let Err(error) = run(stopping) {
        diagnostics.error("daemon", "daemon_failed", &[("error", &error)]);
        std::process::exit(1);
    }
    diagnostics.info(
        "daemon",
        "daemon_stop",
        &[("reason", "idle, shutdown or signal")],
    );
}

fn run(stopping: Arc<AtomicBool>) -> Result<(), String> {
    let (configured, approver_stdin) = parse_args(std::env::args_os().skip(1))?;
    // Validated before anything is read or created: a bad limit ends the start.
    let admission = AdmissionConfig::from_env()?;
    let cloud_caps = CloudCaps::from_env()?;
    // Read before the lock, the token or the socket exist: a missing or malformed
    // secret ends the start with nothing left behind.
    let approver = if approver_stdin {
        let secret = read_approver(&mut std::io::stdin().lock())?;
        orchestrator_diagnostics::register_secret(&secret.to_wire());
        Some(secret)
    } else {
        None
    };
    let data_dir = configured.unwrap_or_else(default_data_dir);
    // Checked before anything is created or started, so an unusable socket path opens no store
    // and starts no worker.
    orchestrator_ipc::check_socket_endpoint(&data_dir)
        .map_err(|error| format!("daemon IPC failed: {error}"))?;
    // The IPC server writes the token after this point; the redactor reads the
    // file lazily, so it masks the token by value as soon as it exists.
    orchestrator_diagnostics::watch_secret_file(data_dir.join("daemon.token"));
    let _lock = acquire_lock(&data_dir)?;
    ensure_desktop_reset_complete(&data_dir).map_err(|error| error.to_string())?;
    factory_reset::resume_if_pending(&data_dir)
        .map_err(|error| format!("cannot finish the pending factory reset: {error}"))?;
    // A start that creates the store seeds the first-run dispatch defaults before the daemon
    // opens it. The daemon's own open in `with_executor` seeds nothing.
    SqliteStore::open_with_first_run_defaults(&data_dir.join("store.sqlite"))
        .map_err(|error| format!("cannot open daemon store: {error}"))?;
    let export_store = std::sync::Arc::new(
        SqliteStore::new(&data_dir.join("store.sqlite"))
            .map_err(|error| format!("cannot open SIEM export store: {error}"))?,
    );
    let exported =
        orchestrator_store::siem_export::start(export_store, &data_dir, Diagnostics::stderr())
            .map_err(|error| error.to_string())?;
    let mut config = ExecutorConfig::for_data_dir(&data_dir);
    config.admission = admission;
    config.cloud_caps = cloud_caps;
    // The identity the exporter validated at start. Every delivery names it, so the body matches the exporter.
    config.export_user_id = exported.user_id;
    let handler = Arc::new(DaemonApi::with_executor(&data_dir, config)?);
    handler.start_grant_matcher();
    handler.start_landing();
    let mut server =
        ServerConfig::new(data_dir, env!("CARGO_PKG_VERSION")).with_stop_flag(stopping);
    if let Some(secret) = approver {
        handler.warm_catalog();
        server = server.with_approver(secret);
    }
    let served = Server::serve_with_handler(server, handler.clone())
        .map_err(|error| format!("daemon IPC failed: {error}"));
    handler.shutdown();
    served
}

fn validate_desktop_reset_request(data_dir: &std::path::Path) -> Result<(), String> {
    let request = std::env::var_os("MCAO_FACTORY_RESET_HOST_REQUEST");
    verify_desktop_reset_request(data_dir, request.as_deref())
}

fn verify_desktop_reset_request(
    data_dir: &std::path::Path,
    request: Option<&OsStr>,
) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct DesktopIntent<'a> {
        request_id: &'a str,
    }

    let file = match std::fs::File::open(data_dir.join(DESKTOP_FACTORY_RESET_PENDING)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && request.is_none() => {
            return Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(
                "the desktop reset request was cancelled before the daemon could start".into(),
            );
        }
        Err(error) => return Err(format!("cannot read the desktop reset request: {error}")),
    };
    let mut bytes = Vec::new();
    file.take(1025)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read the desktop reset request: {error}"))?;
    let intent = serde_json::from_slice::<DesktopIntent<'_>>(&bytes)
        .ok()
        .filter(|_| bytes.len() <= 1024)
        .filter(|intent| {
            intent.request_id.len() == 64
                && intent
                    .request_id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        });
    if intent.is_some_and(|intent| Some(OsStr::new(intent.request_id)) == request) {
        Ok(())
    } else {
        Err("the desktop reset request has changed; reopen MCAO to finish the correct reset".into())
    }
}

fn acquire_lock(data_dir: &std::path::Path) -> Result<DataDirectoryLock, String> {
    DataDirectoryLock::acquire(data_dir)
        .map_err(|error| format!("cannot acquire data-directory lock: {error}"))
}

/// The data directory the command line named, if any, and whether the approver
/// secret arrives on stdin. Each flag may appear once.
fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<(Option<PathBuf>, bool), String> {
    let mut configured = None;
    let mut approver_stdin = false;
    while let Some(arg) = args.next() {
        if arg == "--data-dir" {
            if configured.is_some() {
                return Err("--data-dir may be provided only once".into());
            }
            configured = Some(PathBuf::from(
                args.next().ok_or("--data-dir requires a path")?,
            ));
        } else if arg == "--approver-stdin" {
            if approver_stdin {
                return Err("--approver-stdin may be provided only once".into());
            }
            approver_stdin = true;
        } else {
            return Err(USAGE.into());
        }
    }
    Ok((configured, approver_stdin))
}

/// Every failure is the same fixed text, so nothing read from stdin is echoed.
fn read_approver(input: &mut impl Read) -> Result<ApproverSecret, String> {
    ApproverSecret::read_from(input).map_err(|_| APPROVER_REJECTED.to_owned())
}

fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("agent-orch");
    }
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/share/agent-orch");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".agent-orch")
}

#[cfg(test)]
mod tests {
    use super::{
        acquire_lock, parse_args, read_approver, verify_desktop_reset_request, APPROVER_REJECTED,
        DESKTOP_FACTORY_RESET_PENDING, USAGE,
    };
    use orchestrator_private_fs::{DataDirectoryLock, DataDirectoryLockError};
    use std::ffi::{OsStr, OsString};
    use std::path::PathBuf;

    #[test]
    fn a_late_reset_sidecar_cannot_use_cancelled_or_replaced_desktop_intent() {
        let dir = tempfile::tempdir().unwrap();
        let original = "a2".repeat(32);
        let replacement = "b3".repeat(32);
        let nonce = OsStr::new(&original);
        let path = dir.path().join(DESKTOP_FACTORY_RESET_PENDING);
        let publish = |id: &str| {
            std::fs::write(&path, format!(r#"{{"previous":null,"request_id":"{id}"}}"#)).unwrap();
        };

        publish(&original);
        assert_eq!(
            verify_desktop_reset_request(dir.path(), Some(nonce)),
            Ok(())
        );
        assert!(verify_desktop_reset_request(dir.path(), None).is_err());
        publish(&replacement);
        assert!(verify_desktop_reset_request(dir.path(), Some(nonce)).is_err());
        std::fs::remove_file(path).unwrap();
        assert!(verify_desktop_reset_request(dir.path(), Some(nonce)).is_err());
        assert_eq!(verify_desktop_reset_request(dir.path(), None), Ok(()));
    }

    #[test]
    fn lock_conflict_reports_live_holder_pid() {
        let dir = tempfile::tempdir().unwrap();
        let _owner = DataDirectoryLock::acquire(dir.path()).unwrap();
        let error = match acquire_lock(dir.path()) {
            Err(error) => error,
            Ok(lock) => {
                drop(lock);
                panic!("second daemon unexpectedly acquired data lock");
            }
        };
        let holder_pid = std::process::id();
        assert!(error.contains(&holder_pid.to_string()));
        assert!(matches!(
            DataDirectoryLock::acquire(dir.path()),
            Err(DataDirectoryLockError::AlreadyHeld { holder_pid: pid }) if pid == holder_pid
        ));
    }

    #[test]
    fn the_approver_flag_reads_a_secret_and_rejects_bad_input() {
        let valid = "0123456789abcdef".repeat(4);
        let secret = read_approver(&mut valid.as_bytes()).unwrap();
        assert_eq!(secret.to_wire(), valid);
        let with_newline = format!("{valid}\n");
        let secret = read_approver(&mut with_newline.as_bytes()).unwrap();
        assert_eq!(secret.to_wire(), valid);

        for bad in [
            String::new(),
            valid[..63].to_owned(),
            format!("{valid}0"),
            format!("{valid}\n\n"),
            "g".repeat(64),
            valid.to_uppercase(),
            "x".repeat(4096),
        ] {
            let error = read_approver(&mut bad.as_bytes()).expect_err("rejected");
            assert_eq!(error, APPROVER_REJECTED);
            assert!(
                bad.is_empty() || !error.contains(&bad),
                "the input was echoed"
            );
        }
    }

    fn parsed(args: &[&str]) -> Result<(Option<PathBuf>, bool), String> {
        parse_args(args.iter().map(|arg| OsString::from(*arg)))
    }

    #[test]
    fn the_arguments_accept_each_flag_once_and_refuse_anything_else() {
        assert_eq!(parsed(&[]), Ok((None, false)));
        assert_eq!(
            parsed(&["--data-dir", "/d"]),
            Ok((Some(PathBuf::from("/d")), false))
        );
        assert_eq!(parsed(&["--approver-stdin"]), Ok((None, true)));
        assert_eq!(
            parsed(&["--approver-stdin", "--data-dir", "/d"]),
            Ok((Some(PathBuf::from("/d")), true))
        );
        assert_eq!(
            parsed(&["--data-dir", "/d", "--data-dir", "/e"]),
            Err("--data-dir may be provided only once".to_owned())
        );
        assert_eq!(
            parsed(&["--approver-stdin", "--approver-stdin"]),
            Err("--approver-stdin may be provided only once".to_owned())
        );
        assert_eq!(
            parsed(&["--data-dir"]),
            Err("--data-dir requires a path".to_owned())
        );

        assert_eq!(
            USAGE,
            "usage: orchestrator-daemon [--data-dir PATH] [--approver-stdin]"
        );
        let refused: [&[&str]; 4] = [
            &["--approver"],
            &["--approver-stdin=1"],
            &["--secret", "x"],
            &["/d"],
        ];
        for args in refused {
            assert_eq!(parsed(args), Err(USAGE.to_owned()), "{args:?}");
        }
    }
}
