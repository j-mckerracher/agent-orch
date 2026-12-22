//! Opens a folder inside the pinned Firstmate WSL home in Windows Explorer.
//!
//! The Linux path is checked lexically against the pinned home, translated by
//! `wsl.exe --distribution <pinned> --exec wslpath -w`, and passed to `explorer.exe`
//! as one argument. No shell runs, and the default WSL distro is never used.
//! `--exec` is required: the `--` form runs the command through the distro's shell,
//! which expands `$VAR` and runs `$(cmd)` found in the path.

use serde::Deserialize;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const PIN_FILE_NAME: &str = "wsl-distro.json";
// Measured in docs/verification/wsl-open-folder/evidence.md: a cold `wslpath` stayed under 6 s in every sample on one
// Windows 11 host. 30 s leaves about 5x headroom. Raise it if a slower host times out before its distro is up.
const COLD_START_TIMEOUT: Duration = Duration::from_secs(30);
const STDOUT_CAP: usize = 8 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
// Only these variables reach child processes, so no secret or cloud credential does.
const ENV_ALLOWLIST: &[&str] = &[
    "SYSTEMROOT",
    "WINDIR",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERNAME",
    "COMPUTERNAME",
    "LOCALAPPDATA",
    "APPDATA",
    "TEMP",
    "TMP",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenPathError {
    DistroNotPinned,
    PinInvalid,
    InvalidHome,
    OutsideHome,
    WslUnavailable,
    TimedOut,
    TranslationFailed,
    ExplorerUnavailable,
}

impl OpenPathError {
    pub fn code(self) -> &'static str {
        match self {
            Self::DistroNotPinned => "wsl_distro_not_pinned",
            Self::PinInvalid => "wsl_distro_pin_invalid",
            Self::InvalidHome => "wsl_home_invalid",
            Self::OutsideHome => "wsl_path_outside_home",
            Self::WslUnavailable => "wsl_unavailable",
            Self::TimedOut => "wsl_timed_out",
            Self::TranslationFailed => "wsl_translation_failed",
            Self::ExplorerUnavailable => "explorer_unavailable",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WslPin {
    distro: String,
    home: String,
}

#[tauri::command]
pub async fn open_wsl_folder(target: Option<String>) -> Result<(), String> {
    open_wsl_folder_at(target.as_deref())
        .await
        .map_err(|error| error.code().to_owned())
}

/// `None` opens the pinned home itself.
async fn open_wsl_folder_at(target: Option<&str>) -> Result<(), OpenPathError> {
    let pin = load_pin(&pin_file_path()?)?;
    let linux_path = validate_wsl_subpath(&pin.home, target.unwrap_or(&pin.home))?;
    let system_root = windows_system_root()?;
    let wsl_exe = resolve_wsl_exe(&system_root);
    let unc = to_windows_path(&wsl_exe, &pin.distro, &linux_path, COLD_START_TIMEOUT).await?;
    spawn_explorer(&system_root, &unc)
}

fn pin_file_path() -> Result<PathBuf, OpenPathError> {
    // Without LOCALAPPDATA there is no pin file, so the open is refused rather than guessed.
    let local_app_data = std::env::var_os("LOCALAPPDATA").ok_or(OpenPathError::DistroNotPinned)?;
    Ok(Path::new(&local_app_data)
        .join("agent-orch")
        .join(PIN_FILE_NAME))
}

fn load_pin(path: &Path) -> Result<WslPin, OpenPathError> {
    let text = std::fs::read_to_string(path).map_err(|_| OpenPathError::DistroNotPinned)?;
    let pin: WslPin = serde_json::from_str(&text).map_err(|_| OpenPathError::PinInvalid)?;
    if pin.distro.is_empty()
        || pin.distro.starts_with('-')
        || pin.distro.chars().any(char::is_control)
    {
        return Err(OpenPathError::PinInvalid);
    }
    Ok(pin)
}

/// Returns the normalized Linux path when `target` is the pinned home or inside it.
pub fn validate_wsl_subpath(pinned_home: &str, target: &str) -> Result<String, OpenPathError> {
    let home = validate_home(pinned_home)?;
    if !is_absolute_plain(target) || has_dot_dot(target) {
        return Err(OpenPathError::OutsideHome);
    }
    let target = target.trim_end_matches('/');
    let inside = target
        .strip_prefix(home.as_str())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    if !inside {
        return Err(OpenPathError::OutsideHome);
    }
    Ok(if target.is_empty() {
        "/".to_owned()
    } else {
        target.to_owned()
    })
}

fn validate_home(home: &str) -> Result<String, OpenPathError> {
    if !is_absolute_plain(home) || has_dot_dot(home) {
        return Err(OpenPathError::InvalidHome);
    }
    Ok(home.trim_end_matches('/').to_owned())
}

fn is_absolute_plain(path: &str) -> bool {
    path.starts_with('/') && !path.chars().any(char::is_control)
}

fn has_dot_dot(path: &str) -> bool {
    path.split('/').any(|segment| segment == "..")
}

fn windows_system_root() -> Result<OsString, OpenPathError> {
    std::env::var_os("SystemRoot").ok_or(OpenPathError::WslUnavailable)
}

fn resolve_wsl_exe(system_root: &OsStr) -> PathBuf {
    Path::new(system_root).join("System32").join("wsl.exe")
}

fn wslpath_command(wsl_exe: &Path, distro: &str, linux_path: &str) -> Command {
    let mut cmd = Command::new(wsl_exe);
    cmd.args([
        "--distribution",
        distro,
        "--exec",
        "wslpath",
        "-w",
        linux_path,
    ]);
    cmd
}

async fn to_windows_path(
    wsl_exe: &Path,
    distro: &str,
    linux_path: &str,
    timeout: Duration,
) -> Result<String, OpenPathError> {
    let mut cmd = wslpath_command(wsl_exe, distro, linux_path);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let stdout = run_bounded(&mut cmd, timeout).await?;
    parse_wslpath_output(&stdout)
}

fn parse_wslpath_output(stdout: &[u8]) -> Result<String, OpenPathError> {
    let text = std::str::from_utf8(stdout).map_err(|_| OpenPathError::TranslationFailed)?;
    let line = text.trim_end_matches(['\r', '\n']);
    let lower = line.to_ascii_lowercase();
    let is_wsl_unc = lower.starts_with(r"\\wsl.localhost\") || lower.starts_with(r"\\wsl$\");
    if !is_wsl_unc || line.chars().any(char::is_control) {
        return Err(OpenPathError::TranslationFailed);
    }
    Ok(line.to_owned())
}

/// Runs `cmd` with a scrubbed environment and returns at most `STDOUT_CAP` bytes of stdout.
async fn run_bounded(cmd: &mut Command, timeout: Duration) -> Result<Vec<u8>, OpenPathError> {
    cmd.env_clear()
        .envs(scrubbed_env(std::env::vars_os()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|_| OpenPathError::WslUnavailable)?;
    let stdout = child.stdout.take().ok_or(OpenPathError::WslUnavailable)?;
    let run = async {
        let mut bytes = Vec::new();
        // One byte past the cap, so an oversized reply is refused instead of cut short.
        stdout
            .take(STDOUT_CAP as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| OpenPathError::TranslationFailed)?;
        if bytes.len() > STDOUT_CAP {
            return Err(OpenPathError::TranslationFailed);
        }
        let status = child
            .wait()
            .await
            .map_err(|_| OpenPathError::WslUnavailable)?;
        if status.success() {
            Ok(bytes)
        } else {
            Err(OpenPathError::TranslationFailed)
        }
    };
    tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| OpenPathError::TimedOut)?
}

fn scrubbed_env(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> impl Iterator<Item = (OsString, OsString)> {
    vars.into_iter().filter(|(key, _)| {
        key.to_str().is_some_and(|key| {
            ENV_ALLOWLIST
                .iter()
                .any(|allowed| key.eq_ignore_ascii_case(allowed))
        })
    })
}

fn explorer_command(system_root: &OsStr, unc: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(Path::new(system_root).join("explorer.exe"));
    cmd.arg(unc);
    cmd
}

fn spawn_explorer(system_root: &OsStr, unc: &str) -> Result<(), OpenPathError> {
    let mut cmd = explorer_command(system_root, unc);
    cmd.env_clear()
        .envs(scrubbed_env(std::env::vars_os()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Not waited on: Explorer can stay open, and its exit code does not show whether a window opened.
    cmd.spawn()
        .map(drop)
        .map_err(|_| OpenPathError::ExplorerUnavailable)
}

#[cfg(test)]
#[path = "open_path_tests.rs"]
mod tests;
