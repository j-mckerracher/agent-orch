//! Explicit quit. Cmd+Q, the menu or Dock Quit, and closing the last window on
//! Windows all come here. When work is running the user is asked. Stop, the
//! default answer, asks the daemon to shut down and signals it only when the
//! lock holder is verified to be that daemon. Keep running exits the app and
//! leaves the daemon alone. Cancel stays open. The updater's own restart passes
//! through `allow_exit`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use orchestrator_ipc::{Capability, Client, IpcError};
use orchestrator_private_fs::{DataDirectoryLock, DataDirectoryLockError};
use serde_json::Value;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogResult};

use crate::bridge::{Bridge, InstallGuard};
use crate::launch;
use crate::updates::is_contention;

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
// A "busy" answer can be a session still closing or a tick holding the stop gate, so it is asked again.
const IDLE_WAIT: Duration = Duration::from_secs(1);
const IDLE_RETRY: Duration = Duration::from_millis(100);
// Covers the chat handoff (20 s), the agent kills (about 3 s) and the IPC drain (2 s).
const STOP_BOUNDS: StopBounds = StopBounds {
    release_wait: Duration::from_secs(30),
    terminate_wait: Duration::from_secs(10),
    poll: Duration::from_millis(100),
};
const QUESTION: &str = "Agents are still working. Stopping ends the agents MCAO's daemon runs, and their worktrees are kept. Work started from the command line or in the cloud keeps running. Keep running leaves everything working in the background.";
const STOP_FAILED: &str = "MCAO could not stop its daemon, so its work is still running. MCAO stays open. Try again, keep running in the background, or cancel.";
const KEEP_RUNNING: &str = "Keep running in the background";
const CANCEL: &str = "Cancel";

/// What the host learned about the daemon before the quit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkProbe {
    NoDaemon,
    Stopping,
    Busy { running_tasks: Option<usize> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitChoice {
    Stop,
    KeepRunning,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Exit,
    AwaitDaemon,
    Ask(Option<usize>),
    StopDaemon,
    Stay,
}

/// Whether the daemon left. `StillRunning` keeps the app open, so the user decides again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    Stopped,
    StillRunning,
}

pub fn first_step(probe: WorkProbe) -> Step {
    match probe {
        WorkProbe::NoDaemon => Step::Exit,
        WorkProbe::Stopping => Step::AwaitDaemon,
        WorkProbe::Busy { running_tasks } => Step::Ask(running_tasks),
    }
}

pub fn after_choice(choice: QuitChoice) -> Step {
    match choice {
        QuitChoice::Stop => Step::StopDaemon,
        QuitChoice::KeepRunning => Step::Exit,
        QuitChoice::Cancel => Step::Stay,
    }
}

pub fn stop_label(running_tasks: Option<usize>) -> String {
    match running_tasks {
        Some(1) => "Stop 1 task and quit".to_owned(),
        Some(count) if count > 0 => format!("Stop {count} tasks and quit"),
        _ => "Stop and quit".to_owned(),
    }
}

/// Counts the local work the daemon runs. A waiting task has no agent process, and
/// a cloud task keeps running after the daemon stops, so neither is counted.
fn count_running_tasks(tasks: &Value) -> Option<usize> {
    let rows = tasks.as_array()?;
    Some(
        rows.iter()
            .filter(|row| matches!(row["state"].as_str(), Some("Running" | "Verifying")))
            .filter(|row| row["contract"]["execution_target"].as_str() != Some("cloud"))
            .count(),
    )
}

/// Asks the daemon without a new RPC: the lock says whether one exists, and
/// `shutdown_if_idle` says whether it is busy (chat turns included).
pub fn probe(data_dir: &Path) -> WorkProbe {
    // Taking the lock proves nothing holds the directory; the guard drops at once.
    if DataDirectoryLock::acquire(data_dir).is_ok() {
        return WorkProbe::NoDaemon;
    }
    let Ok(mut client) = Client::connect_with_timeout(
        data_dir,
        &[Capability::Health, Capability::Tasks],
        PROBE_TIMEOUT,
    ) else {
        return WorkProbe::Busy {
            running_tasks: None,
        };
    };
    match ask_until_idle(&mut client) {
        Ok(true) => WorkProbe::Stopping,
        Ok(false) => WorkProbe::Busy {
            running_tasks: client
                .tasks_list()
                .ok()
                .and_then(|tasks| count_running_tasks(&tasks)),
        },
        Err(_) => WorkProbe::Busy {
            running_tasks: None,
        },
    }
}

fn ask_until_idle(client: &mut Client) -> Result<bool, IpcError> {
    let deadline = Instant::now() + IDLE_WAIT;
    loop {
        if client.shutdown_if_idle()? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(IDLE_RETRY);
    }
}

trait DaemonControl {
    fn request_shutdown(&mut self) -> Result<(), IpcError>;
    fn try_lock(&mut self) -> Result<(), DataDirectoryLockError>;
    /// Whether `pid` runs the daemon this app launches.
    fn is_daemon(&self, pid: u32) -> bool;
    fn terminate(&mut self, pid: u32);
}

struct LiveDaemon<'a> {
    data_dir: &'a Path,
    daemon: Option<PathBuf>,
}

impl DaemonControl for LiveDaemon<'_> {
    fn request_shutdown(&mut self) -> Result<(), IpcError> {
        Client::connect_with_timeout(self.data_dir, &[Capability::Health], PROBE_TIMEOUT)?
            .shutdown()
    }

    fn try_lock(&mut self) -> Result<(), DataDirectoryLockError> {
        DataDirectoryLock::acquire(self.data_dir).map(|_lock| ())
    }

    fn is_daemon(&self, pid: u32) -> bool {
        self.daemon
            .as_deref()
            .is_some_and(|daemon| is_daemon_process(pid, daemon))
    }

    fn terminate(&mut self, pid: u32) {
        terminate_process(pid);
    }
}

#[derive(Debug, Clone, Copy)]
struct StopBounds {
    release_wait: Duration,
    terminate_wait: Duration,
    poll: Duration,
}

/// Sends `shutdown`, then waits for the lock. A failed request is not decided
/// here: the lock says whether the daemon left.
fn stop_daemon(control: &mut impl DaemonControl, bounds: StopBounds) -> StopOutcome {
    let _ = control.request_shutdown();
    await_daemon(control, bounds)
}

/// Waits for the lock. A holder is signalled only when it is verified to be the
/// daemon, and the wait starts again after that signal.
fn await_daemon(control: &mut impl DaemonControl, bounds: StopBounds) -> StopOutcome {
    let Err(error) = wait_for_release(control, bounds.release_wait, bounds.poll) else {
        return StopOutcome::Stopped;
    };
    let Some(pid) = holder_to_signal(&error, |pid| control.is_daemon(pid)) else {
        return StopOutcome::StillRunning;
    };
    control.terminate(pid);
    match wait_for_release(control, bounds.terminate_wait, bounds.poll) {
        Ok(()) => StopOutcome::Stopped,
        Err(_) => StopOutcome::StillRunning,
    }
}

/// Retries while the lock is contended. Any other error ends the wait at once,
/// since nothing can then say who holds the directory.
fn wait_for_release(
    control: &mut impl DaemonControl,
    wait: Duration,
    poll: Duration,
) -> Result<(), DataDirectoryLockError> {
    let deadline = Instant::now() + wait;
    loop {
        match control.try_lock() {
            Ok(()) => return Ok(()),
            Err(error) if is_contention(&error) && Instant::now() < deadline => {
                thread::sleep(poll);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Only an `AlreadyHeld` holder that is not this process and is verified to be the
/// daemon is signalled. A CLI or unknown holder is left alone: its pid could belong
/// to another process by the time we signal it.
fn holder_to_signal(
    error: &DataDirectoryLockError,
    is_daemon: impl FnOnce(u32) -> bool,
) -> Option<u32> {
    match error {
        DataDirectoryLockError::AlreadyHeld { holder_pid }
            if is_other_process(*holder_pid) && is_daemon(*holder_pid) =>
        {
            Some(*holder_pid)
        }
        _ => None,
    }
}

/// Pid 0 and 1 name a process group and init, and this process is never a daemon.
pub(crate) fn is_other_process(pid: u32) -> bool {
    pid > 1 && pid != std::process::id()
}

/// The daemon is recognised by its executable, the one `launch` starts. The lock
/// proves a live holder, not which program it runs.
pub(crate) fn is_daemon_process(pid: u32, daemon: &Path) -> bool {
    let Ok(daemon) = fs::canonicalize(daemon) else {
        return false;
    };
    executable_path(pid)
        .and_then(|path| fs::canonicalize(path).ok())
        .is_some_and(|path| path == daemon)
}

#[cfg(target_os = "macos")]
fn executable_path(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let pid = i32::try_from(pid).ok()?;
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most `buffer.len()` bytes into `buffer` and returns the
    // number written, or a value of 0 or less when the process cannot be read.
    let written =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let written = usize::try_from(written)
        .ok()
        .filter(|written| *written > 0)?;
    buffer.truncate(written);
    Some(PathBuf::from(OsString::from_vec(buffer)))
}

#[cfg(windows)]
fn executable_path(pid: u32) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: OpenProcess takes no pointers. A null handle means the process could not be opened.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: `buffer` holds `length` UTF-16 units, and the call writes at most that many and
    // sets `length` to the count written.
    let found = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) };
    // SAFETY: `handle` is the live process handle opened above, closed exactly once here.
    unsafe { CloseHandle(handle) };
    (found != 0).then(|| PathBuf::from(OsString::from_wide(&buffer[..length as usize])))
}

// ponytail: no other platform ships the desktop app, so no daemon is ever recognised there.
#[cfg(not(any(target_os = "macos", windows)))]
fn executable_path(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn terminate_process(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    // SAFETY: kill(2) sends SIGTERM to one pid. `holder_to_signal` has ruled out pids 0 and 1
    // and this process, and the conversion above rules out negative pids, which would address
    // a process group.
    unsafe { libc::kill(pid, libc::SIGTERM) };
}

#[cfg(windows)]
fn terminate_process(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    // SAFETY: OpenProcess takes no pointers. A null handle means the process could not be opened.
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if handle.is_null() {
        return;
    }
    // SAFETY: `handle` is the live process handle opened above, closed exactly once here.
    unsafe {
        TerminateProcess(handle, 1);
        CloseHandle(handle);
    }
}

// ponytail: no other platform ships the desktop app; there the daemon's own shutdown is the only stop.
#[cfg(not(any(target_os = "macos", windows)))]
fn terminate_process(_pid: u32) {}

/// Set once the app may exit without asking: by the answers that end the app,
/// and by the updater, whose restart must not be turned into a quit prompt.
#[derive(Default)]
pub struct QuitState {
    in_progress: AtomicBool,
    confirmed: AtomicBool,
}

pub fn allow_exit(app: &AppHandle) {
    app.state::<QuitState>()
        .confirmed
        .store(true, Ordering::SeqCst);
}

fn confirmed(app: &AppHandle) -> bool {
    app.state::<QuitState>().confirmed.load(Ordering::SeqCst)
}

/// Starts the flow unless one is already running, and says whether it started. The
/// flow runs off the calling thread, because it takes the bridge's install gate, which
/// can wait on an open.
pub fn begin(app: &AppHandle) -> bool {
    if app
        .state::<QuitState>()
        .in_progress
        .swap(true, Ordering::SeqCst)
    {
        return false;
    }
    let app = app.clone();
    thread::spawn(move || run(app));
    true
}

fn run(app: AppHandle) {
    let Ok(guard) = app.state::<Bridge>().begin_install() else {
        return decline(&app);
    };
    let Some(data_dir) = launch::data_dir() else {
        return quit_now(&app, guard);
    };
    let step = first_step(probe(&data_dir));
    perform(app, data_dir, guard, step);
}

fn perform(app: AppHandle, data_dir: PathBuf, guard: InstallGuard, step: Step) {
    match step {
        Step::Exit => quit_now(&app, guard),
        Step::Stay => decline_with(&app, guard),
        Step::AwaitDaemon => {
            let outcome = await_daemon(
                &mut LiveDaemon {
                    data_dir: &data_dir,
                    daemon: launch::daemon_program(),
                },
                STOP_BOUNDS,
            );
            settle(app, data_dir, guard, outcome);
        }
        Step::StopDaemon => {
            let outcome = stop_daemon(
                &mut LiveDaemon {
                    data_dir: &data_dir,
                    daemon: launch::daemon_program(),
                },
                STOP_BOUNDS,
            );
            settle(app, data_dir, guard, outcome);
        }
        Step::Ask(running_tasks) => ask(app, data_dir, guard, running_tasks, QUESTION),
    }
}

fn settle(app: AppHandle, data_dir: PathBuf, guard: InstallGuard, outcome: StopOutcome) {
    match outcome {
        StopOutcome::Stopped => quit_now(&app, guard),
        StopOutcome::StillRunning => ask(app, data_dir, guard, None, STOP_FAILED),
    }
}

fn ask(
    app: AppHandle,
    data_dir: PathBuf,
    guard: InstallGuard,
    running_tasks: Option<usize>,
    question: &'static str,
) {
    let stop = stop_label(running_tasks);
    let answered = app.clone();
    app.dialog()
        .message(question)
        .title("Quit MCAO?")
        .buttons(MessageDialogButtons::YesNoCancelCustom(
            stop.clone(),
            KEEP_RUNNING.to_owned(),
            CANCEL.to_owned(),
        ))
        .show_with_result(move |answer| {
            let step = after_choice(choice_for(&answer, &stop));
            thread::spawn(move || perform(answered, data_dir, guard, step));
        });
}

/// The dialog reports a custom button by its label, and the first button is the default.
fn choice_for(answer: &MessageDialogResult, stop: &str) -> QuitChoice {
    match answer {
        MessageDialogResult::Custom(label) if label == stop => QuitChoice::Stop,
        MessageDialogResult::Custom(label) if label == KEEP_RUNNING => QuitChoice::KeepRunning,
        _ => QuitChoice::Cancel,
    }
}

/// The guard stays closed: this process exits next, and a pending reconnect must not
/// start a daemon in the gap.
fn quit_now(app: &AppHandle, guard: InstallGuard) {
    guard.keep_closed();
    allow_exit(app);
    #[cfg(target_os = "macos")]
    terminate_hook::reply(app, true);
    #[cfg(not(target_os = "macos"))]
    app.exit(0);
}

fn decline_with(app: &AppHandle, guard: InstallGuard) {
    drop(guard);
    decline(app);
}

/// The app stays open. On macOS the held terminate request is refused, so logout or
/// shutdown is not aborted silently.
fn decline(app: &AppHandle) {
    app.state::<QuitState>()
        .in_progress
        .store(false, Ordering::SeqCst);
    #[cfg(target_os = "macos")]
    terminate_hook::reply(app, false);
}

/// Closing the last Windows window is a quit. The close is held until the user answers.
#[cfg(not(target_os = "macos"))]
pub fn on_close_requested(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    let app = window.app_handle();
    if !confirmed(app) && app.webview_windows().len() == 1 {
        api.prevent_close();
        begin(app);
    }
}

#[cfg(target_os = "macos")]
pub use terminate_hook::install as install_terminate_hook;

/// macOS quits through `NSApplication terminate:`, which tao gives no
/// `applicationShouldTerminate:` for, so the hook is added to the delegate's class.
#[cfg(target_os = "macos")]
mod terminate_hook {
    use std::sync::OnceLock;

    use objc2::ffi::{self, NSUInteger};
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{sel, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
    use tauri::AppHandle;

    use super::{begin, confirmed};

    static APP: OnceLock<AppHandle> = OnceLock::new();

    pub fn install(app: &AppHandle) {
        let _ = APP.set(app.clone());
        let Some(mtm) = MainThreadMarker::new() else {
            return report("not on the main thread");
        };
        let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else {
            return report("the application has no delegate");
        };
        let object: &AnyObject = delegate.as_ref();
        let class = object.class() as *const AnyClass as *mut AnyClass;
        // SAFETY: both types are plain function pointers of the same size. AppKit calls the hook
        // with (self, _cmd, sender) and reads an NSUInteger back, which is what `should_terminate`
        // and the type encoding below declare.
        let imp = unsafe {
            std::mem::transmute::<
                extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSUInteger,
                Imp,
            >(should_terminate)
        };
        // SAFETY: `class` is the live class of the NSApp delegate. The selector and the type
        // encoding "Q@:@" match `imp`, and class_addMethod only adds a method to that class.
        let added = unsafe {
            ffi::class_addMethod(
                class,
                sel!(applicationShouldTerminate:),
                imp,
                c"Q@:@".as_ptr(),
            )
        };
        if added.is_false() {
            report("the delegate already implements applicationShouldTerminate:");
        }
    }

    /// Answers the terminate request that was held. Queued onto the main thread, so
    /// the answer lands after the hook has returned.
    pub fn reply(app: &AppHandle, should_terminate: bool) {
        let _ = app.run_on_main_thread(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                NSApplication::sharedApplication(mtm)
                    .replyToApplicationShouldTerminate(should_terminate);
            }
        });
    }

    fn report(reason: &str) {
        eprintln!("quit_hook_unavailable: {reason}; Cmd+Q and Dock Quit keep today's behavior");
    }

    /// AppKit asks this on logout and shutdown as well. A held request is answered later
    /// by `reply`, so the system operation is not aborted while the user decides.
    extern "C" fn should_terminate(
        _delegate: *mut AnyObject,
        _command: Sel,
        _sender: *mut AnyObject,
    ) -> NSUInteger {
        let Some(app) = APP.get() else {
            return NSApplicationTerminateReply::TerminateNow.0;
        };
        if crate::reset::active(app) {
            NSApplicationTerminateReply::TerminateCancel.0
        } else if confirmed(app) {
            NSApplicationTerminateReply::TerminateNow.0
        } else if begin(app) {
            NSApplicationTerminateReply::TerminateLater.0
        } else {
            NSApplicationTerminateReply::TerminateCancel.0
        }
    }
}

#[cfg(test)]
#[path = "quit_tests.rs"]
mod tests;
