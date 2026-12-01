//! Explicit quit. Cmd+Q, the menu or Dock Quit, and closing the last window on
//! Windows all come here. When work is running the user is asked; Stop, the
//! default answer, ends the daemon and with it every agent it started. Keep
//! running exits the app and leaves the daemon alone. Cancel stays open.
//! The updater's own restart passes through `allow_exit`.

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
const QUESTION: &str = "Agents are still working. Stopping ends them now, and their worktrees are kept. Keep running leaves them working in the background.";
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

/// Only tasks with an agent process count; a waiting task has none running.
fn count_running_tasks(tasks: &Value) -> Option<usize> {
    let rows = tasks.as_array()?;
    Some(
        rows.iter()
            .filter(|row| matches!(row["state"].as_str(), Some("Running" | "Verifying")))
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
}

struct LiveDaemon<'a> {
    data_dir: &'a Path,
}

impl DaemonControl for LiveDaemon<'_> {
    fn request_shutdown(&mut self) -> Result<(), IpcError> {
        Client::connect_with_timeout(self.data_dir, &[Capability::Health], PROBE_TIMEOUT)?
            .shutdown()
    }

    fn try_lock(&mut self) -> Result<(), DataDirectoryLockError> {
        DataDirectoryLock::acquire(self.data_dir).map(|_lock| ())
    }
}

#[derive(Debug, Clone, Copy)]
struct StopBounds {
    release_wait: Duration,
    terminate_wait: Duration,
    poll: Duration,
}

/// Sends `shutdown`, then waits for the lock; a failed request is not decided
/// here, the lock says whether the daemon left.
fn stop_daemon(control: &mut impl DaemonControl, bounds: StopBounds, terminate: impl FnOnce(u32)) {
    let _ = control.request_shutdown();
    await_daemon(control, bounds, terminate);
}

fn await_daemon(control: &mut impl DaemonControl, bounds: StopBounds, terminate: impl FnOnce(u32)) {
    let Err(error) = wait_for_release(control, bounds.release_wait, bounds.poll) else {
        return;
    };
    if let Some(pid) = holder_to_terminate(&error) {
        terminate(pid);
        let _ = wait_for_release(control, bounds.terminate_wait, bounds.poll);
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

/// Only a verified `AlreadyHeld` holder is signalled. Legacy and unknown
/// holders could be a reused pid, so they are left alone.
fn holder_to_terminate(error: &DataDirectoryLockError) -> Option<u32> {
    match error {
        DataDirectoryLockError::AlreadyHeld { holder_pid } if is_other_process(*holder_pid) => {
            Some(*holder_pid)
        }
        _ => None,
    }
}

/// Pid 0 and 1 name a process group and init, and this process is never a daemon.
fn is_other_process(pid: u32) -> bool {
    pid > 1 && pid != std::process::id()
}

#[cfg(target_os = "macos")]
fn terminate(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    // SAFETY: kill(2) sends SIGTERM to one pid. `holder_to_terminate` has ruled out
    // pids 0 and 1 and this process, and the conversion above rules out negative pids,
    // which would address a process group.
    unsafe { libc::kill(pid, libc::SIGTERM) };
}

#[cfg(windows)]
fn terminate(pid: u32) {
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
fn terminate(_pid: u32) {}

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

/// Starts the flow unless one is already running. It runs off the calling
/// thread, because it takes the bridge's install gate and that can wait on an open.
pub fn begin(app: &AppHandle) {
    if app
        .state::<QuitState>()
        .in_progress
        .swap(true, Ordering::SeqCst)
    {
        return;
    }
    let app = app.clone();
    thread::spawn(move || run(app));
}

fn run(app: AppHandle) {
    let Ok(guard) = app.state::<Bridge>().begin_install() else {
        return release(&app);
    };
    let Some(data_dir) = launch::data_dir() else {
        return quit_now(&app);
    };
    let step = first_step(probe(&data_dir));
    perform(app, data_dir, guard, step);
}

fn perform(app: AppHandle, data_dir: PathBuf, guard: InstallGuard, step: Step) {
    match step {
        Step::Exit => quit_now(&app),
        Step::Stay => {
            drop(guard);
            release(&app);
        }
        Step::AwaitDaemon => {
            await_daemon(
                &mut LiveDaemon {
                    data_dir: &data_dir,
                },
                STOP_BOUNDS,
                terminate,
            );
            quit_now(&app);
        }
        Step::StopDaemon => {
            stop_daemon(
                &mut LiveDaemon {
                    data_dir: &data_dir,
                },
                STOP_BOUNDS,
                terminate,
            );
            quit_now(&app);
        }
        Step::Ask(running_tasks) => ask(app, data_dir, guard, running_tasks),
    }
}

fn ask(app: AppHandle, data_dir: PathBuf, guard: InstallGuard, running_tasks: Option<usize>) {
    let stop = stop_label(running_tasks);
    let answered = app.clone();
    app.dialog()
        .message(QUESTION)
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

fn quit_now(app: &AppHandle) {
    allow_exit(app);
    app.exit(0);
}

fn release(app: &AppHandle) {
    app.state::<QuitState>()
        .in_progress
        .store(false, Ordering::SeqCst);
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
    use objc2_app_kit::NSApplication;
    use tauri::AppHandle;

    use super::{begin, confirmed};

    const NS_TERMINATE_CANCEL: NSUInteger = 0;
    const NS_TERMINATE_NOW: NSUInteger = 1;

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

    fn report(reason: &str) {
        eprintln!("quit_hook_unavailable: {reason}; Cmd+Q and Dock Quit keep today's behavior");
    }

    extern "C" fn should_terminate(
        _delegate: *mut AnyObject,
        _command: Sel,
        _sender: *mut AnyObject,
    ) -> NSUInteger {
        let Some(app) = APP.get() else {
            return NS_TERMINATE_NOW;
        };
        if confirmed(app) {
            NS_TERMINATE_NOW
        } else {
            begin(app);
            NS_TERMINATE_CANCEL
        }
    }
}

#[cfg(test)]
#[path = "quit_tests.rs"]
mod tests;
