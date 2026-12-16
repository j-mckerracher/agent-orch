//! Coordinates the offline daemon reset and the desktop's own settings reset.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use orchestrator_ipc::ApproverSecret;
use orchestrator_private_fs::{
    create_private_file, is_owner_only, DataDirectoryLock, FactoryResetAccess,
    DESKTOP_FACTORY_RESET_PENDING as HOST_PENDING, FACTORY_RESET_PENDING as DAEMON_PENDING,
};
use serde::{Deserialize, Serialize};
use tauri::webview::{PageLoadEvent, PageLoadPayload};
use tauri::{AppHandle, Manager, Webview, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_window_state::AppHandleExt;

use crate::bridge::Bridge;
use crate::updates::{self, Operation, UpdateError};
use crate::{launch, notifications, quit, DESKTOP_IDENTIFIER};

#[path = "reset_platform.rs"]
mod platform;

#[cfg(any(target_os = "macos", windows))]
const CONFIRM_TITLE: &str = "Reset MCAO to factory defaults?";
#[cfg(any(target_os = "macos", windows))]
const CONFIRM_MESSAGE: &str = "This clears MCAO's local projects, tasks, history and settings. Only audit records are saved in a separate archive. MCAO removes only worktrees it owns that are idle, clean and merged. If even one owned worktree cannot be safely returned, MCAO refuses the reset.\n\nExternal repositories, remote changes, accounts and sign-ins, manual Treehouse pools, cloud data and operating system permissions are unchanged. MCAO will restart after the reset.";
#[cfg(any(target_os = "macos", windows))]
const RESET_LABEL: &str = "Reset MCAO";
const BLANK_PAGE: &str = "about:blank";
const DEFAULT_PROFILE_REQUIRED: &str = "Desktop factory reset requires MCAO's default data directory and desktop profile. Quit and reopen the installed app without a custom AGENT_ORCH_DATA_DIR before trying again.";
const DAEMON_COMPLETE: &str = ".factory-reset-completed";
const EMPTY_STORE: &str = "Factory reset complete.";
const WEBVIEW_WAIT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct ResetState {
    active: AtomicBool,
    blank_page: Mutex<Option<mpsc::Sender<()>>>,
}

struct ActiveReset<'a>(&'a AtomicBool);

impl Drop for ActiveReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl ResetState {
    fn begin(&self) -> Result<ActiveReset<'_>, String> {
        if self.active.swap(true, Ordering::AcqRel) {
            return Err("A factory reset is already in progress.".into());
        }
        Ok(ActiveReset(&self.active))
    }
}

pub(crate) fn active(app: &AppHandle) -> bool {
    app.state::<ResetState>().active.load(Ordering::Acquire)
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub(crate) enum FactoryResetError {
    Failed(String),
    /// The request did not commit and the bridge reopens before the UI receives this.
    Uncommitted(String),
}

impl From<String> for FactoryResetError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[tauri::command]
pub(crate) async fn desktop_factory_reset(window: WebviewWindow) -> Result<(), FactoryResetError> {
    let app = window.app_handle().clone();
    let data_dir = desktop_data_dir(&app).ok_or_else(|| DEFAULT_PROFILE_REQUIRED.to_owned())?;
    let operation = app.state::<Operation>();
    let _operation = operation.0.try_lock().map_err(|_| {
        "MCAO is checking for or installing an update. Wait for it to finish, then try again."
            .to_owned()
    })?;
    tauri::async_runtime::spawn_blocking(move || reset(window, data_dir))
        .await
        .map_err(|_| {
            "The reset was interrupted. Quit and reopen MCAO before trying again.".to_owned()
        })?
}

fn reset(window: WebviewWindow, data_dir: PathBuf) -> Result<(), FactoryResetError> {
    let app = window.app_handle();
    require_platform_default(app, &data_dir)?;
    checked_data_dir(&data_dir)?;
    let state = app.state::<ResetState>();
    let _active = state.begin()?;
    if !platform::confirm(&window)? {
        return Ok(());
    }
    let program = daemon_program()?;
    let guard = app.state::<Bridge>().begin_install().map_err(|_| {
        "MCAO is already closing or in maintenance. Reopen MCAO before trying another reset."
            .to_owned()
    })?;
    let lock = lock_for_reset(&data_dir, &program)?;
    platform::ensure_cloud_work_settled(&window, WEBVIEW_WAIT)?;
    let access = FactoryResetAccess::for_reset(&data_dir).map_err(recovery_error)?;
    let previous = read_stamp(&data_dir.join(DAEMON_COMPLETE)).map_err(recovery_error)?;
    let pending = PendingReset::new(previous).map_err(recovery_error)?;
    if let Err(error) = publish_pending(&data_dir, &pending) {
        if present(&data_dir.join(HOST_PENDING)).unwrap_or(true) {
            guard.keep_closed();
            quit::allow_exit(app);
        }
        return Err(recovery_error(error).into());
    }

    // The offline daemon must take both locks before claiming this request.
    drop((access, lock));
    let mut command = launch::factory_reset_command(&program, &data_dir, &pending.request_id);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let message = format!("MCAO could not start the reset daemon: {error}");
            if discard_unstarted(&data_dir, &pending).unwrap_or(false) {
                return Err(FactoryResetError::Uncommitted(message));
            }
            guard.keep_closed();
            quit::allow_exit(app);
            return Err(format!("{message}\nQuit and reopen MCAO before retrying.").into());
        }
    };

    // No deadline can safely terminate the daemon after it starts removing data.
    let result = child.wait_with_output();
    if let Ok(output) = &result {
        if !output.status.success() && discard_unstarted(&data_dir, &pending).unwrap_or(false) {
            return reset_summary(output)
                .map(|_| ())
                .map_err(FactoryResetError::Uncommitted);
        }
    }
    guard.keep_closed();
    let (summary, lock) = (|| {
        let output =
            result.map_err(|error| format!("MCAO could not read the reset result: {error}"))?;
        let summary = reset_summary(&output)?;
        let lock = lock_for_reset(&data_dir, &program)?;
        require_completed(&data_dir, &pending)?;
        Ok((summary, lock))
    })()
    .map_err(|error: String| {
        quit::allow_exit(app);
        format!("{error}\nQuit and reopen MCAO before retrying.")
    })?;

    let finished = leave_application(&window, &state)
        .and_then(|()| clear_desktop(&window, &data_dir, &lock));
    drop(lock);
    finish(app, finished, &summary).map_err(FactoryResetError::from)
}

fn desktop_data_dir(app: &AppHandle) -> Option<PathBuf> {
    select_desktop_data_dir(
        &app.config().identifier,
        launch::data_dir()?,
        &launch::default_data_dir()?,
    )
}

fn select_desktop_data_dir(identifier: &str, resolved: PathBuf, default: &Path) -> Option<PathBuf> {
    (identifier == DESKTOP_IDENTIFIER && resolved.as_path() == default)
        .then(|| resolved.components().collect())
}

fn require_platform_default(app: &AppHandle, data_dir: &Path) -> Result<(), String> {
    if platform_default_data_dir(app).as_deref() != Some(data_dir) {
        return Err(DEFAULT_PROFILE_REQUIRED.into());
    }
    Ok(())
}

fn platform_default_data_dir(_app: &AppHandle) -> Option<PathBuf> {
    #[cfg(windows)]
    return _app
        .path()
        .local_data_dir()
        .ok()
        .map(|base| base.join("agent-orch"));
    #[cfg(target_os = "macos")]
    return account_home().map(|home| home.join(".local/share/agent-orch"));
    #[cfg(not(any(target_os = "macos", windows)))]
    None
}

#[cfg(target_os = "macos")]
fn account_home() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    use std::ptr;

    let mut entry = MaybeUninit::<libc::passwd>::uninit();
    let mut result = ptr::null_mut();
    let mut buffer = [0; 16_384];
    // SAFETY: The buffers are live and correctly sized, and getpwuid_r writes `result`.
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    // SAFETY: A successful lookup returned an initialized entry.
    let home = unsafe { (*result).pw_dir };
    if home.is_null() {
        return None;
    }
    // SAFETY: The non-null home is NUL-terminated and stored in the live lookup buffer.
    let home = unsafe { CStr::from_ptr(home) };
    Some(PathBuf::from(OsStr::from_bytes(home.to_bytes())))
}

fn checked_data_dir(path: &Path) -> Result<(), String> {
    let error = || {
        "MCAO could not confirm its data directory is a private, ordinary directory. Start MCAO with its default local profile and check its directory before retrying.".to_owned()
    };
    if !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || path
            .to_str()
            .is_none_or(|text| text.chars().any(char::is_control))
    {
        return Err(error());
    }
    validate_private_directory(path).map_err(|cause| format!("{} {cause}", error()))?;
    if present(&path.join(".git")).map_err(recovery_error)? {
        return Err(error());
    }
    Ok(())
}

fn validate_private_directory(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        let meta = fs::symlink_metadata(ancestor)?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an ordinary directory",
            ));
        }
        #[cfg(target_os = "macos")]
        if ancestor == path {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid takes no arguments and returns the effective user ID.
            if meta.uid() != unsafe { libc::geteuid() } {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "directory belongs to another user",
                ));
            }
        }
    }
    if !is_owner_only(path)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory is not owner-only",
        ));
    }
    Ok(())
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn lock_for_reset(data_dir: &Path, program: &Path) -> Result<DataDirectoryLock, String> {
    checked_data_dir(data_dir)?;
    launch::watch_token(data_dir);
    updates::acquire_reset_daemon_lock(data_dir, program).map_err(|error| {
        match error {
            UpdateError::DaemonBusy => "MCAO is still running work. Wait for local and cloud work to finish, then try again.",
            _ => "MCAO could not verify the daemon owner or confirm it stopped. Close other MCAO instances, then try again.",
        }.to_owned()
    })
}

fn daemon_program() -> Result<PathBuf, String> {
    launch::daemon_program()
        .and_then(|path| fs::canonicalize(path).ok())
        .ok_or_else(|| "MCAO could not find the bundled daemon. Reinstall MCAO, then try again.".into())
}

fn reset_summary(output: &Output) -> Result<String, String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(if message.is_empty() {
            "The daemon stopped without confirming whether the reset finished.".into()
        } else {
            orchestrator_diagnostics::redact(message)
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let summary = stdout.trim_end_matches(['\n', '\r']);
    if summary == EMPTY_STORE {
        Ok(summary.into())
    } else if Path::new(summary).is_absolute() && !summary.contains(['\n', '\r']) {
        Ok(format!(
            "MCAO has been reset. The audit archive is at:\n{}",
            orchestrator_diagnostics::redact(summary),
        ))
    } else {
        Err("The daemon did not report a usable audit archive location.".into())
    }
}

fn finish(app: &AppHandle, result: Result<(), String>, summary: &str) -> Result<(), String> {
    let (message, title, kind) = match &result {
        Ok(()) => (summary.to_owned(), "Factory reset complete", MessageDialogKind::Info),
        Err(error) => (
            format!("{summary}\n\nDesktop settings could not be cleared: {error}\nQuit and reopen MCAO to finish the reset."),
            "Desktop reset incomplete",
            MessageDialogKind::Error,
        ),
    };
    app.dialog()
        .message(message)
        .title(title)
        .kind(kind)
        .blocking_show();
    quit::allow_exit(app);
    if result.is_ok() {
        app.request_restart();
    }
    result
}

pub(crate) fn on_page_load(webview: &Webview, payload: &PageLoadPayload<'_>) {
    if webview.label() == "main"
        && payload.event() == PageLoadEvent::Finished
        && payload.url().as_str() == BLANK_PAGE
    {
        if let Ok(mut waiting) = webview.app_handle().state::<ResetState>().blank_page.lock() {
            if let Some(sender) = waiting.take() {
                let _ = sender.send(());
            }
        }
    }
}

fn leave_application(window: &WebviewWindow, state: &ResetState) -> Result<(), String> {
    let (send, receive) = mpsc::channel();
    *state.blank_page.lock().map_err(|error| error.to_string())? = Some(send);
    window
        .navigate(BLANK_PAGE.parse().expect("about:blank is a URL"))
        .map_err(|error| error.to_string())?;
    // The old page can save settings until navigation has actually completed.
    receive
        .recv_timeout(WEBVIEW_WAIT)
        .map_err(|_| "The application page did not close in time.".into())
}

fn clear_desktop(
    window: &WebviewWindow,
    data_dir: &Path,
    _lock: &DataDirectoryLock,
) -> Result<(), String> {
    let app = window.app_handle();
    let config = app
        .path()
        .app_config_dir()
        .map_err(|error| error.to_string())?;
    if present(&config).map_err(|error| error.to_string())? {
        validate_private_directory(&config).map_err(|error| {
            format!("MCAO could not verify its private settings directory: {error}")
        })?;
    }
    platform::clear_browsing_data(window, WEBVIEW_WAIT)?;
    notifications::reset_settings(app, &config)?;
    let geometry = config.join(app.filename());
    // Tauri dispatches Exit to plugins before the app's event callback. Unregister
    // the writer so it cannot recreate the geometry on exit or on a later retry.
    app.remove_plugin("window-state");
    remove_if_present(&geometry).map_err(|error| error.to_string())?;
    // The caller holds the daemon lock so a new reset cannot publish a pending marker here.
    remove_pending(data_dir).map_err(recovery_error)
}

pub(crate) fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn read_reset_record(path: &Path, max_len: u64) -> io::Result<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !meta.is_file() || is_link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular reset record",
        ));
    }
    let mut record = String::new();
    File::open(path)?
        .take(max_len + 1)
        .read_to_string(&mut record)?;
    if record.len() as u64 > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "factory reset record is too large",
        ));
    }
    Ok(Some(record))
}

fn read_stamp(path: &Path) -> io::Result<Option<String>> {
    let Some(stamp) = read_reset_record(path, 37)? else {
        return Ok(None);
    };
    let stamp = stamp.strip_suffix('\n').unwrap_or(&stamp);
    if is_reset_receipt(stamp) {
        return Ok(Some(stamp.to_owned()));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid factory reset receipt",
    ))
}

fn is_reset_receipt(stamp: &str) -> bool {
    stamp == "-"
        || (stamp.len() == 36
            && stamp.bytes().enumerate().all(|(i, byte)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            }))
}

fn completed_since(data_dir: &Path, previous: Option<&str>) -> io::Result<bool> {
    if present(&data_dir.join(DAEMON_PENDING))? {
        return Ok(false);
    }
    let current = read_stamp(&data_dir.join(DAEMON_COMPLETE))?;
    Ok(current
        .as_deref()
        .is_some_and(|stamp| stamp != "-" && Some(stamp) != previous))
}

fn require_completed(data_dir: &Path, pending: &PendingReset) -> Result<(), String> {
    if read_pending(data_dir).map_err(recovery_error)?.as_ref() == Some(pending)
        && completed_since(data_dir, pending.previous.as_deref()).map_err(recovery_error)?
    {
        Ok(())
    } else {
        Err("The daemon did not confirm that its reset finished.".into())
    }
}

fn discard_unstarted(data_dir: &Path, pending: &PendingReset) -> io::Result<bool> {
    checked_data_dir(data_dir).map_err(io::Error::other)?;
    let _access = FactoryResetAccess::for_reset(data_dir)?;
    let current = read_pending(data_dir)?;
    if current.as_ref().is_some_and(|current| current != pending)
        || present(&data_dir.join(DAEMON_PENDING))?
        || completed_since(data_dir, pending.previous.as_deref())?
    {
        return Ok(false);
    }
    remove_pending(data_dir)?;
    Ok(true)
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
struct PendingReset {
    previous: Option<String>,
    request_id: String,
}

impl PendingReset {
    fn new(previous: Option<String>) -> io::Result<Self> {
        // This fresh value is a request nonce, never the bridge's approver secret.
        let request_id = ApproverSecret::generate()
            .map_err(io::Error::other)?
            .to_wire();
        Ok(Self {
            previous,
            request_id,
        })
    }
}

fn read_pending(data_dir: &Path) -> io::Result<Option<PendingReset>> {
    let Some(record) = read_reset_record(&data_dir.join(HOST_PENDING), 512)? else {
        return Ok(None);
    };
    let pending: PendingReset = serde_json::from_str(&record)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if pending.request_id.len() != 64
        || !pending
            .request_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        || pending
            .previous
            .as_deref()
            .is_some_and(|stamp| !is_reset_receipt(stamp))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid desktop reset request",
        ));
    }
    Ok(Some(pending))
}

fn remove_pending(data_dir: &Path) -> io::Result<()> {
    remove_if_present(&data_dir.join(HOST_PENDING))?;
    sync_data_dir(data_dir)
}

fn sync_data_dir(_data_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_data_dir)?.sync_all()?;
    Ok(())
}

fn publish_pending(data_dir: &Path, pending: &PendingReset) -> io::Result<()> {
    let path = data_dir.join(HOST_PENDING);
    if present(&path)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "a desktop reset request is already pending",
        ));
    }
    let staged = data_dir.join(format!("{HOST_PENDING}.{}.tmp", pending.request_id));
    create_private_file(&staged)?;
    let result = (|| {
        let file = OpenOptions::new().write(true).open(&staged)?;
        serde_json::to_writer(&file, pending).map_err(io::Error::other)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staged, path)?;
        sync_data_dir(data_dir)
    })();
    if result.is_err() {
        let _ = remove_if_present(&staged);
    }
    result
}

fn recovery_error(error: io::Error) -> String {
    format!("MCAO could not access the local reset record: {error}. Quit and reopen MCAO before retrying.")
}

pub(crate) struct Recovery {
    data_dir: PathBuf,
    pending: PendingReset,
}

pub(crate) fn recovery_at_boot(app: &AppHandle) -> Result<Option<Recovery>, String> {
    if app.config().identifier != DESKTOP_IDENTIFIER {
        return Ok(None);
    }
    // An override changes the daemon directory but not the installed desktop's settings.
    match platform_default_data_dir(app) {
        Some(data_dir) => recovery_for_dir(data_dir),
        None if cfg!(any(target_os = "macos", windows)) => Err(DEFAULT_PROFILE_REQUIRED.into()),
        None => Ok(None),
    }
}

fn recovery_for_dir(data_dir: PathBuf) -> Result<Option<Recovery>, String> {
    if !present(&data_dir.join(HOST_PENDING)).map_err(recovery_error)? {
        return Ok(None);
    }
    checked_data_dir(&data_dir)?;
    // The reset child cannot validate its request while this guard is held. An
    // ordinary running daemon holds only the data-directory lock.
    let _access = FactoryResetAccess::for_reset(&data_dir).map_err(recovery_error)?;
    let Some(pending) = read_pending(&data_dir).map_err(recovery_error)? else {
        return Ok(None);
    };
    if !present(&data_dir.join(DAEMON_PENDING)).map_err(recovery_error)?
        && !completed_since(&data_dir, pending.previous.as_deref()).map_err(recovery_error)?
    {
        remove_pending(&data_dir).map_err(recovery_error)?;
        return Ok(None);
    }
    Ok(Some(Recovery { data_dir, pending }))
}

pub(crate) fn start_recovery(
    app: &AppHandle,
    recovery: Result<Recovery, String>,
) -> tauri::Result<()> {
    app.state::<ResetState>().active.store(true, Ordering::Release);
    let app = app.clone();
    let window = if recovery.is_ok() {
        let mut config = app.config().app.windows[0].clone();
        config.visible = false;
        config.url = tauri::WebviewUrl::External(BLANK_PAGE.parse().expect("about:blank is a URL"));
        Some(tauri::WebviewWindowBuilder::from_config(&app, &config)?.build()?)
    } else {
        None
    };
    tauri::async_runtime::spawn_blocking(move || {
        let result = recovery.and_then(|recovery| {
            let window = window.ok_or("MCAO could not open the WebView to finish the reset.")?;
            let program = daemon_program()?;
            let summary = recovery.finish_daemon(&app, &program)?;
            let lock = lock_for_reset(&recovery.data_dir, &program)?;
            require_completed(&recovery.data_dir, &recovery.pending)?;
            clear_desktop(&window, &recovery.data_dir, &lock)?;
            Ok(summary)
        });
        match result {
            Ok(summary) => {
                let _ = finish(&app, Ok(()), &summary);
            }
            Err(error) => {
                app.dialog()
                    .message(format!(
                        "MCAO could not finish the interrupted reset. {error}\n\
                         Reopen MCAO to retry."
                    ))
                    .title("Factory reset incomplete")
                    .kind(MessageDialogKind::Error)
                    .blocking_show();
                quit::allow_exit(&app);
                app.state::<ResetState>().active.store(false, Ordering::Release);
                app.exit(0);
            }
        }
    });
    Ok(())
}

impl Recovery {
    fn finish_daemon(&self, app: &AppHandle, program: &Path) -> Result<String, String> {
        if completed_since(&self.data_dir, self.pending.previous.as_deref()).map_err(recovery_error)? {
            return Ok(
                "MCAO finished the interrupted factory reset. It will now reopen.\n\
                 If MCAO had a local store, its audit archive is beside the data directory \
                 in a folder named mcao-audit-reset-*."
                    .into(),
            );
        }
        app.state::<Bridge>()
            .begin_install()
            .map_err(|_| "MCAO could not close the daemon bridge to recover the reset.")?
            .keep_closed();
        checked_data_dir(&self.data_dir)?;
        launch::watch_token(&self.data_dir);
        let output =
            launch::resume_factory_reset_command(program, &self.data_dir, &self.pending.request_id)
                .output()
                .map_err(|error| format!("MCAO could not restart the offline reset daemon: {error}"))?;
        reset_summary(&output)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        completed_since, discard_unstarted, publish_pending, read_pending, recovery_for_dir,
        select_desktop_data_dir, DataDirectoryLock, FactoryResetAccess, PendingReset, DAEMON_COMPLETE,
        DAEMON_PENDING, DESKTOP_IDENTIFIER, HOST_PENDING,
    };
    use std::fs;
    use std::path::Path;

    #[test]
    fn only_the_installed_app_and_default_daemon_directory_can_reset_desktop_settings() {
        let default = Path::new("profile").join("agent-orch");
        let custom = Path::new("scratch").join("agent-orch");

        assert!(select_desktop_data_dir(DESKTOP_IDENTIFIER, custom, &default).is_none());
        assert!(select_desktop_data_dir("com.agent-orch.dev", default.clone(), &default).is_none());
        assert_eq!(
            select_desktop_data_dir(DESKTOP_IDENTIFIER, default.clone(), &default),
            Some(default)
        );
    }

    #[test]
    fn a_refused_reset_preserves_desktop_state_until_the_daemon_commits() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let old = "b822e675-9fc9-4d60-9579-29e5add821fa";
        let next = "f534d935-0b6e-4a75-8bc5-2c287112ebde";
        let current = path.join(DAEMON_COMPLETE);
        fs::write(&current, format!("{old}\n")).unwrap();
        publish_pending(path, &PendingReset::new(Some(old.to_owned())).unwrap()).unwrap();
        let baseline = read_pending(path).unwrap().unwrap();
        assert!(!completed_since(path, baseline.previous.as_deref()).unwrap());
        fs::write(&current, format!("{next}\n")).unwrap();
        assert!(completed_since(path, baseline.previous.as_deref()).unwrap());
    }

    #[test]
    fn a_pending_daemon_reset_keeps_desktop_recovery_armed() {
        let directory = tempfile::tempdir().unwrap();
        let path = canonical_private_temp(&directory);
        let path = path.as_path();
        let pending = PendingReset::new(None).unwrap();
        publish_pending(path, &pending).unwrap();
        fs::write(path.join(DAEMON_PENDING), "{}").unwrap();
        assert!(!discard_unstarted(path, &pending).unwrap());
        let recovery = recovery_for_dir(path.to_owned()).unwrap().unwrap();
        assert_eq!(recovery.pending, pending);

        fs::remove_file(path.join(DAEMON_PENDING)).unwrap();
        assert!(discard_unstarted(path, &pending).unwrap());
        assert!(!path.join(HOST_PENDING).exists());
    }

    #[test]
    fn startup_cancels_unclaimed_reset_even_with_original_daemon_running() {
        let directory = tempfile::tempdir().unwrap();
        let path = canonical_private_temp(&directory);
        let _daemon = DataDirectoryLock::acquire(&path).unwrap();
        publish_pending(&path, &PendingReset::new(None).unwrap()).unwrap();

        assert!(recovery_for_dir(path.clone()).unwrap().is_none());
        assert!(!path.join(HOST_PENDING).exists());
    }

    #[test]
    fn startup_cannot_cancel_a_child_holding_the_reset_access_lock() {
        let directory = tempfile::tempdir().unwrap();
        let path = canonical_private_temp(&directory);
        let pending = PendingReset::new(None).unwrap();
        publish_pending(&path, &pending).unwrap();
        let _sidecar = FactoryResetAccess::for_reset(&path).unwrap();

        assert!(recovery_for_dir(path.clone()).is_err());
        assert_eq!(read_pending(&path).unwrap(), Some(pending));
    }

    #[test]
    fn a_failed_old_launch_cannot_cancel_a_new_request_for_the_same_generation() {
        let directory = tempfile::tempdir().unwrap();
        let path = canonical_private_temp(&directory);
        let stale = PendingReset::new(None).unwrap();
        let current = PendingReset::new(None).unwrap();
        publish_pending(&path, &current).unwrap();

        assert!(!discard_unstarted(&path, &stale).unwrap());
        assert_eq!(read_pending(&path).unwrap(), Some(current));
    }

    #[test]
    fn a_completion_receipt_does_not_override_pending_daemon_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let path = canonical_private_temp(&directory);
        let path = path.as_path();
        let pending = PendingReset::new(None).unwrap();
        publish_pending(path, &pending).unwrap();
        fs::write(path.join(DAEMON_PENDING), "{}").unwrap();
        fs::write(
            path.join(DAEMON_COMPLETE),
            "f534d935-0b6e-4a75-8bc5-2c287112ebde\n",
        )
        .unwrap();

        assert!(!completed_since(path, Some("-")).unwrap());
        assert!(!discard_unstarted(path, &pending).unwrap());
        assert!(path.join(HOST_PENDING).exists());

        fs::remove_file(path.join(DAEMON_PENDING)).unwrap();
        assert!(completed_since(path, Some("-")).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_daemon_marker_still_blocks_completion() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        fs::write(
            path.join(DAEMON_COMPLETE),
            "f534d935-0b6e-4a75-8bc5-2c287112ebde\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(path.join("missing"), path.join(DAEMON_PENDING)).unwrap();

        assert!(!completed_since(path, None).unwrap());
    }

    fn canonical_private_temp(directory: &tempfile::TempDir) -> std::path::PathBuf {
        let path = directory.path().canonicalize().unwrap();
        orchestrator_private_fs::create_private_dir(&path).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_directory_is_refused_without_changing_mode_or_contents() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(path.join(HOST_PENDING), "-\n").unwrap();

        assert!(discard_unstarted(&path, &PendingReset::new(None).unwrap()).is_err());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(fs::read(path.join(HOST_PENDING)).unwrap(), b"-\n");
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_private_directory_behind_a_symlink_cannot_be_used_for_reset() {
        let directory = tempfile::tempdir().unwrap();
        let base = canonical_private_temp(&directory);
        let target = base.join("other");
        orchestrator_private_fs::create_private_dir(&target).unwrap();
        fs::write(target.join(HOST_PENDING), "-\n").unwrap();
        let link = base.join("agent-orch");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(discard_unstarted(&link, &PendingReset::new(None).unwrap()).is_err());
        assert_eq!(fs::read(target.join(HOST_PENDING)).unwrap(), b"-\n");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    }

    #[test]
    fn a_fresh_reset_needs_a_valid_completion_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        publish_pending(path, &PendingReset::new(None).unwrap()).unwrap();
        let baseline = read_pending(path).unwrap().unwrap();
        assert!(!completed_since(path, baseline.previous.as_deref()).unwrap());
        fs::write(path.join(DAEMON_COMPLETE), "incomplete").unwrap();
        assert!(completed_since(path, baseline.previous.as_deref()).is_err());
        fs::write(path.join(DAEMON_COMPLETE), "f534d935-0b6e-4a75-8bc5-2c287112ebde\n").unwrap();
        assert!(completed_since(path, baseline.previous.as_deref()).unwrap());
    }
}
