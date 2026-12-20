#[cfg(target_os = "macos")]
use block2::RcBlock;
#[cfg(target_os = "macos")]
use objc2::runtime::Bool;
#[cfg(target_os = "macos")]
use objc2_foundation::{NSBundle, NSError};
#[cfg(target_os = "macos")]
use objc2_user_notifications::{
    UNAuthorizationOptions, UNNotificationSettings, UNUserNotificationCenter,
};
use orchestrator_ipc::{Capability, Relay, RelayError, RelayEvent};
use orchestrator_private_fs::{create_private_dir, create_private_file, is_owner_only};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

const SETTINGS_FILE: &str = "decision-notifications.json";
const MAX_STATE_BYTES: u64 = 1_048_576;
const MAX_MARKERS: usize = 4096;
const MAX_APPROVAL_ID_BYTES: usize = 256;
/// Owner decision 72334 (DPES-856): an unanswered decision is reminded once it is 4 hours old,
/// then every 4 hours until it is answered or deferred.
const DEFAULT_INTERVAL_MINUTES: u16 = 240;
const MIN_INTERVAL_MINUTES: u16 = 5;
const MAX_INTERVAL_MINUTES: u16 = 1440;
const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(15);
const AGGREGATE_WINDOW: Duration = Duration::from_secs(1);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const EVENT_CAPACITY: usize = 2048;
const OS_UNAVAILABLE: &str = "OS notifications are unavailable.";
/// The notifier only reads. Every request it sends must be on this list, so no code path here
/// can grant, decide, approve or reject an approval (`approvals.resolve`, `review.*`).
const READ_ONLY_METHODS: [&str; 3] = ["events.subscribe", "approvals.list", "queue.snapshot"];
static TEMP_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub reminder_interval_minutes: Option<u16>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            reminder_interval_minutes: Some(DEFAULT_INTERVAL_MINUTES),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Marker {
    /// When the decision was requested, from a real journal event timestamp. `None` when no real
    /// timestamp is known (`approvals.list` carries none): the age is never invented, so such a
    /// decision is announced once and never reminded by age.
    #[serde(default)]
    requested_at: Option<u64>,
    last_notified_at: Option<u64>,
    last_reminded_at: Option<u64>,
    new_notification_attempted: bool,
    /// The decision was answered (approved, rejected, superseded or changes requested).
    acknowledged: bool,
    /// Local only: the user silenced reminders for this decision. It stays pending.
    #[serde(default)]
    silenced: bool,
    /// Local only: no reminder before this time (unix seconds). The decision stays pending.
    #[serde(default)]
    deferred_until: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct DurableState {
    version: u8,
    settings: Settings,
    markers: BTreeMap<String, Marker>,
    /// An enable notice of the pending count is owed until it is delivered. Turning notifications off drops it.
    #[serde(default)]
    enable_notice_owed: bool,
    /// The first-run notifications question was answered. `None` marks a file written before this question existed;
    /// `load_state` migrates it.
    #[serde(default)]
    onboarding_answered: Option<bool>,
}

impl Default for DurableState {
    fn default() -> Self {
        Self {
            version: 1,
            settings: Settings::default(),
            markers: BTreeMap::new(),
            enable_notice_owed: false,
            onboarding_answered: Some(false),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Granted,
    Denied,
    Prompt,
    /// Windows and Linux do not report this app's permission, so none is claimed. Delivery is still attempted.
    Unknown,
    #[default]
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Status {
    pub enabled: bool,
    /// The first-run question is owed: macOS asks for permission and the person has not answered it.
    pub onboarding: bool,
    pub reminder_interval_minutes: Option<u16>,
    pub permission: Permission,
    pub pending_count: Option<usize>,
    pub error: Option<String>,
    /// Why reminders are paused right now, or `None` when they are not. Surfaces e.g. a missing
    /// `queue` capability in Welcome so the person sees a reason instead of a silent pause.
    pub reminder_paused_reason: Option<String>,
}

/// A turn-on or turn-off's place in the order its page made them: the session of the page load it came from, and its
/// count within that session. A session starts over with each page load.
#[derive(Deserialize, Clone, Copy, Default)]
#[serde(deny_unknown_fields)]
struct ToggleOrder {
    session: u64,
    sequence: u64,
}

/// Reads a field that may be absent, `null` or a number. Serde reads `null` as absent for a nested `Option`, so an
/// explicit `null` (reminders off) would keep the saved interval; this keeps `null` distinct from absent.
fn present_interval<'de, D>(deserializer: D) -> Result<Option<Option<u16>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<u16>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetRequest {
    /// `None` keeps the saved state, so an interval save cannot switch notifications on or off.
    enabled: Option<bool>,
    /// Absent keeps the saved interval, so a turn-on or turn-off cannot overwrite one saved meanwhile. `null` is off.
    #[serde(default, deserialize_with = "present_interval")]
    reminder_interval_minutes: Option<Option<u16>>,
    request_permission: bool,
    /// Places a turn-on or turn-off in its page's order. Interval saves carry none.
    order: Option<ToggleOrder>,
    /// Records the first-run answer and changes nothing else, so a stale page cannot overwrite a Settings change made
    /// meanwhile. It is sent with `enabled: null`, and it needs no `order`.
    #[serde(default)]
    answer_first_run: bool,
}
fn parse_set_request(input: Value) -> Result<SetRequest, &'static str> {
    if input.get("enabled").is_none() {
        return Err("Invalid notification settings.");
    }
    let request = serde_json::from_value::<SetRequest>(input)
        .map_err(|_| "Invalid notification settings.")?;
    if let Some(interval) = request.reminder_interval_minutes {
        if !valid_interval(interval) {
            return Err("Reminder interval must be 5–1440 minutes or off.");
        }
    }
    Ok(request)
}

fn apply_settings(
    path: &Path,
    state: &mut DurableState,
    request: &SetRequest,
) -> Result<bool, &'static str> {
    let updated = Settings {
        enabled: request.enabled.unwrap_or(state.settings.enabled),
        reminder_interval_minutes: request
            .reminder_interval_minutes
            .unwrap_or(state.settings.reminder_interval_minutes),
    };
    // An explicit turn-on or turn-off, or the first-run answer, records the answer even when it changes nothing.
    let onboarding_answered = if request.enabled.is_some() || request.answer_first_run {
        Some(true)
    } else {
        state.onboarding_answered
    };
    if state.settings == updated && state.onboarding_answered == onboarding_answered {
        return Ok(false);
    }
    let mut next = state.clone();
    // Turning notifications on owes one notice of the pending count; turning them off drops it.
    next.enable_notice_owed =
        updated.enabled && (state.enable_notice_owed || !state.settings.enabled);
    next.settings = updated;
    next.onboarding_answered = onboarding_answered;
    save_state(path, &next).map_err(|_| "Unable to save notification settings.")?;
    *state = next;
    Ok(true)
}
/// Accepts a turn-on or turn-off unless one from a newer page session, or a newer click of the same session, has been
/// accepted. The service numbers page sessions as pages start, so a closed window's late click is refused once a newer
/// window has clicked. No clock is read.
fn accept_toggle(last: &mut ToggleOrder, order: ToggleOrder) -> bool {
    if order.session > last.session {
        *last = order;
        return true;
    }
    if order.session < last.session || order.sequence < last.sequence {
        return false;
    }
    last.sequence = order.sequence;
    true
}

/// A local action on the current notice. It changes only this app's reminder state; the decisions
/// stay pending and no daemon request is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeAction {
    /// Silence reminders for the decisions pending now.
    Acknowledge,
    /// Postpone reminders for the decisions pending now by this many minutes.
    Defer(u16),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoticeRequest {
    action: String,
    minutes: Option<u16>,
}

fn parse_notice_request(input: Value) -> Result<NoticeAction, &'static str> {
    let request = serde_json::from_value::<NoticeRequest>(input)
        .map_err(|_| "Invalid notification action.")?;
    match (request.action.as_str(), request.minutes) {
        ("acknowledge", None) => Ok(NoticeAction::Acknowledge),
        ("defer", Some(minutes)) if valid_interval(Some(minutes)) => {
            Ok(NoticeAction::Defer(minutes))
        }
        ("defer", _) => Err("Defer must be 5–1440 minutes."),
        _ => Err("Invalid notification action."),
    }
}

/// Applies a local notice action to the decisions that are pending and unanswered. Returns whether
/// anything changed. It never touches `acknowledged` (answered) or the pending set.
fn apply_notice_action(
    markers: &mut BTreeMap<String, Marker>,
    pending: &BTreeSet<String>,
    action: NoticeAction,
    now: u64,
) -> bool {
    let mut changed = false;
    for id in pending {
        let Some(marker) = markers.get_mut(id).filter(|marker| !marker.acknowledged) else {
            continue;
        };
        match action {
            NoticeAction::Acknowledge if !marker.silenced => {
                marker.silenced = true;
                changed = true;
            }
            NoticeAction::Defer(minutes) => {
                let until = now.saturating_add(u64::from(minutes) * 60);
                if marker.deferred_until != Some(until) {
                    marker.deferred_until = Some(until);
                    changed = true;
                }
            }
            NoticeAction::Acknowledge => {}
        }
    }
    changed
}

#[derive(Default)]
struct RuntimeState {
    permission: Permission,
    pending_count: Option<usize>,
    error: Option<String>,
    pending_ids: BTreeSet<String>,
    /// Pending decisions whose task is waiting on a dependency (excluded from reminders).
    /// `None` when that is unknown, which also pauses reminders.
    held_ids: Option<BTreeSet<String>>,
    /// Whether the Welcome advertised the `queue` capability. When false, `queue.snapshot` is
    /// never sent and reminders pause with a visible reason.
    queue_available: bool,
    /// Tickets issued to permission reads and answers, and the newest ticket whose result was applied.
    permission_issued: u64,
    permission_applied: u64,
    /// Bumped when a fresh snapshot is wanted: a permission change or an enable. A snapshot
    /// decides an enable notice only when it was requested after the latest bump.
    refresh_generation: u64,
}

/// Takes the next ticket for a permission read or answer, in the order they begin.
fn take_permission_ticket(runtime: &mut RuntimeState) -> u64 {
    runtime.permission_issued += 1;
    runtime.permission_issued
}

/// Applies a permission result unless a newer one already was, so a read that began before an answer cannot
/// overwrite it. A change bumps the refresh generation under the same lock, so a snapshot that sees the new
/// permission also sees a newer generation. Returns whether the result was applied.
fn apply_permission(runtime: &mut RuntimeState, ticket: u64, permission: Permission) -> bool {
    if ticket <= runtime.permission_applied {
        return false;
    }
    runtime.permission_applied = ticket;
    if runtime.permission != permission {
        runtime.permission = permission;
        runtime.refresh_generation += 1;
    }
    true
}

fn current_generation(inner: &Inner) -> u64 {
    inner
        .runtime
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .refresh_generation
}

/// What a waiting OS prompt request ends with: the callback's result, or `Ok(())` when a Disable or a newer request
/// ended the wait without one.
type PromptAnswer = Result<(), &'static str>;

struct Inner {
    app: AppHandle,
    path: PathBuf,
    data_dir: Option<PathBuf>,
    durable: Mutex<DurableState>,
    /// Whether the saved state file was read at launch. An unreadable file shows no first-run step.
    state_readable: bool,
    /// Why the saved settings could not be used at launch, so defaults are in use. Set once in `Service::new`.
    /// Nothing else writes it, so a connection error cannot replace it.
    settings_error: Option<String>,
    runtime: Mutex<RuntimeState>,
    stop: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
    last_published: Mutex<Option<Status>>,
    /// Bumped on each enable transition, under the state lock. A send clears the obligation it was made for
    /// only while no newer enable has been made.
    enable_epoch: AtomicU64,
    /// The newest turn-on or turn-off accepted, by page session and count. Read and written under the prompt lock.
    toggle_order: Mutex<ToggleOrder>,
    /// The page sessions this service has issued. Each page that starts takes the next number.
    page_sessions: AtomicU64,
    /// The OS prompt request that is waiting for an answer, if any. It is locked across each settings save, so a
    /// Disable always finds the waiter an Enable installed, and an Enable never opens a prompt after a Disable saved.
    prompt_waiter: Mutex<Option<mpsc::Sender<PromptAnswer>>>,
    /// Single-flight guard so macOS permission queries never block the drain thread.
    permission_refresh_in_flight: Arc<AtomicBool>,
}

#[derive(Clone)]
pub struct Service(Arc<Inner>);

impl Service {
    pub fn new(app: AppHandle, data_dir: Option<PathBuf>) -> Result<Self, String> {
        let config_dir = app
            .path()
            .app_config_dir()
            .map_err(|_| "Unable to access private notification settings.".to_owned())?;
        create_private_dir(&config_dir)
            .map_err(|_| "Unable to protect notification settings.".to_owned())?;
        let path = config_dir.join(SETTINGS_FILE);
        let (durable, load_error) = load_state(&path);
        let state_readable = load_error.is_none();
        let runtime = RuntimeState {
            permission: Permission::Unavailable,
            pending_count: None,
            error: None,
            pending_ids: BTreeSet::new(),
            held_ids: None,
            permission_issued: 0,
            permission_applied: 0,
            refresh_generation: 0,
            queue_available: true,
        };
        Ok(Self(Arc::new(Inner {
            app,
            path,
            data_dir,
            durable: Mutex::new(durable),
            state_readable,
            settings_error: load_error,
            runtime: Mutex::new(runtime),
            stop: AtomicBool::new(false),
            worker: Mutex::new(None),
            last_published: Mutex::new(None),
            enable_epoch: AtomicU64::new(0),
            toggle_order: Mutex::new(ToggleOrder::default()),
            page_sessions: AtomicU64::new(0),
            prompt_waiter: Mutex::new(None),
            permission_refresh_in_flight: Arc::new(AtomicBool::new(false)),
        })))
    }

    pub fn start(&self) -> Result<(), String> {
        let inner = Arc::clone(&self.0);
        let worker = thread::Builder::new()
            .name("decision-notifications".into())
            .spawn(move || run(inner))
            .map_err(|_| "Unable to start decision notifications.".to_owned())?;
        *self.0.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
        Ok(())
    }

    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Release);
        if let Some(worker) = self
            .0
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = worker.join();
        }
    }

    pub async fn get(&self) -> Status {
        refresh_permission_async(&self.0).await;
        let snapshot = status(&self.0);
        publish(&self.0, &snapshot)
    }

    /// Saves the settings. A rejected or unsaved change is an `Err` with a reason the person can act on, so the
    /// caller's button can say why (DPES-1170); the snapshot's `error` stays for background faults.
    pub async fn set(&self, input: Value) -> Result<Status, String> {
        let answer = self.save_and_begin_prompt(input)?;
        if answer.is_some() {
            // The setting is saved, so it shows as on while the system answers.
            publish(&self.0, &status(&self.0));
        }
        let requested = match answer {
            Some(answer) => await_os_answer(answer).await,
            None => Ok(()),
        };
        refresh_permission_async(&self.0).await;
        let snapshot = status(&self.0);
        let snapshot = publish(&self.0, &snapshot);
        requested.map(|()| snapshot).map_err(str::to_owned)
    }

    /// Saves the settings and starts or ends the OS prompt they call for. The prompt slot is held across the save and
    /// the prompt, so a Disable cannot fall between an Enable's save and its prompt: the cancel that a Disable makes
    /// then always finds the waiter the Enable installed. A turn-on or turn-off that a newer one has overtaken is
    /// refused without a change. Returns the answer to wait for, when a prompt was started.
    fn save_and_begin_prompt(
        &self,
        input: Value,
    ) -> Result<Option<mpsc::Receiver<PromptAnswer>>, String> {
        let request = parse_set_request(input).map_err(str::to_owned)?;
        let mut waiting = self
            .0
            .prompt_waiter
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.0.stop.load(Ordering::Acquire) {
            return Err("MCAO is closing. Notification settings were not saved.".into());
        }
        if request.enabled.is_some() && request.order.is_none() {
            // A turn-on or turn-off must carry its place in the order, or a delayed one could undo a later one.
            return Err("Invalid notification settings.".to_owned());
        }
        if let Some(order) = request.order {
            let mut last = self
                .0
                .toggle_order
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !accept_toggle(&mut last, order) {
                return Ok(None);
            }
        }
        let enabled = {
            let mut durable = self.0.durable.lock().unwrap_or_else(|e| e.into_inner());
            let was_owed = durable.enable_notice_owed;
            apply_settings(&self.0.path, &mut durable, &request).map_err(str::to_owned)?;
            if durable.enable_notice_owed && !was_owed {
                // An enable transition, recorded under the state lock. A snapshot or send that began before it
                // predates it, so it decides or settles nothing for the new obligation.
                self.0.enable_epoch.fetch_add(1, Ordering::AcqRel);
                self.0
                    .runtime
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .refresh_generation += 1;
            }
            durable.settings.enabled
        };
        if !enabled {
            cancel_waiting(&mut waiting);
        }
        Ok(if enabled && request.request_permission {
            begin_os_permission(&self.0, &mut waiting)
        } else {
            None
        })
    }
}

impl Service {
    /// Local acknowledge/defer of the current notice. Touches only the private reminder state.
    pub fn notice(&self, input: Value) -> Result<Status, String> {
        let action = parse_notice_request(input).map_err(str::to_owned)?;
        let mut durable = self.0.durable.lock().unwrap_or_else(|e| e.into_inner());
        if self.0.stop.load(Ordering::Acquire) {
            return Err("MCAO is closing. Notification history was not saved.".into());
        }
        let pending = self
            .0
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_ids
            .clone();
        let mut next = durable.clone();
        if apply_notice_action(&mut next.markers, &pending, action, unix_now()) {
            if save_state(&self.0.path, &next).is_err() {
                return Err("Unable to save notification history.".to_owned());
            }
            *durable = next;
        }
        drop(durable);
        let snapshot = status(&self.0);
        Ok(publish(&self.0, &snapshot))
    }

    /// The next page session. The service numbers each page as it starts, so a later page outranks an earlier one.
    pub fn page_session(&self) -> u64 {
        self.0.page_sessions.fetch_add(1, Ordering::AcqRel) + 1
    }
}

pub(crate) fn reset_settings(app: &AppHandle, config: &Path) -> Result<(), String> {
    let service = app.try_state::<Result<Service, String>>();
    let service = service
        .as_ref()
        .and_then(|state| state.inner().as_ref().ok());
    let _durable = if let Some(service) = service {
        service.stop();
        let mut waiting = service
            .0
            .prompt_waiter
            .lock()
            .map_err(|error| error.to_string())?;
        cancel_waiting(&mut waiting);
        Some(service.0.durable.lock().map_err(|error| error.to_string())?)
    } else {
        None
    };
    remove_settings_files(config).map_err(|error| error.to_string())
}

fn remove_settings_files(config: &Path) -> std::io::Result<()> {
    crate::reset::remove_if_present(&config.join(SETTINGS_FILE))?;
    let entries = match fs::read_dir(config) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(is_settings_staging_name)
            && entry.file_type()?.is_file()
        {
            crate::reset::remove_if_present(&entry.path())?;
        }
    }
    Ok(())
}

fn is_settings_staging_name(name: &str) -> bool {
    let Some(numbers) = name
        .strip_prefix(SETTINGS_FILE)
        .and_then(|suffix| suffix.strip_prefix('.'))
        .and_then(|suffix| suffix.strip_suffix(".tmp"))
    else {
        return false;
    };
    let mut fields = numbers.split('.');
    let (Some(pid), Some(stamp), Some(id), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return false;
    };
    [pid, stamp, id].iter().all(|value| {
        value.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && (value.len() == 1 || !value.starts_with('0'))
    }) && pid.parse::<std::num::NonZeroU32>().is_ok()
        && stamp.parse::<u128>().is_ok()
        && id.parse::<u64>().is_ok()
}

fn unavailable_status(error: &str) -> Status {
    Status {
        enabled: false,
        onboarding: false,
        reminder_interval_minutes: Some(DEFAULT_INTERVAL_MINUTES),
        permission: Permission::Unavailable,
        pending_count: None,
        error: Some(error.to_owned()),
        reminder_paused_reason: None,
    }
}

#[tauri::command]
pub async fn decision_notifications_get(
    service: tauri::State<'_, Result<Service, String>>,
) -> Result<Status, String> {
    match service.inner() {
        Ok(service) => Ok(service.get().await),
        Err(error) => Ok(unavailable_status(error)),
    }
}

/// Issues this page its session number, which orders the page's turn-ons and turn-offs. Sessions are numbered by the
/// service as pages start, so a later page outranks an earlier one, whichever window it is in.
#[tauri::command]
pub fn decision_notifications_session(
    service: tauri::State<'_, Result<Service, String>>,
) -> Result<u64, String> {
    match service.inner() {
        Ok(service) => Ok(service.page_session()),
        Err(error) => Err(error.clone()),
    }
}

#[tauri::command]
pub async fn decision_notifications_set(
    service: tauri::State<'_, Result<Service, String>>,
    settings: Value,
) -> Result<Status, String> {
    match service.inner() {
        Ok(service) => service.set(settings).await,
        Err(error) => Ok(unavailable_status(error)),
    }
}

#[tauri::command]
pub fn decision_notifications_notice(
    service: tauri::State<'_, Result<Service, String>>,
    notice: Value,
) -> Result<Status, String> {
    match service.inner() {
        Ok(service) => service.notice(notice),
        Err(error) => Ok(unavailable_status(error)),
    }
}

/// Migrates a state file written before the onboarding question, in memory; the next save writes it. A person who had
/// notifications on has answered, and one who had them off is asked once. The answer migrates on every platform, though
/// only macOS shows the question. The old default interval of 15 minutes becomes the current default only where
/// `interval_default_applies` is set, which `load_state` does on macOS. Elsewhere every saved interval is kept.
fn migrate_legacy(state: &mut DurableState, interval_default_applies: bool) {
    if state.onboarding_answered.is_some() {
        return;
    }
    state.onboarding_answered = Some(state.settings.enabled);
    if interval_default_applies && state.settings.reminder_interval_minutes == Some(15) {
        state.settings.reminder_interval_minutes = Some(DEFAULT_INTERVAL_MINUTES);
    }
}

fn load_state(path: &Path) -> (DurableState, Option<String>) {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() && metadata.len() <= MAX_STATE_BYTES => {
            metadata
        }
        Ok(_) => {
            return (
                DurableState::default(),
                Some("Notification settings are unreadable.".into()),
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (DurableState::default(), None)
        }
        Err(_) => {
            return (
                DurableState::default(),
                Some("Notification settings are unavailable.".into()),
            )
        }
    };
    if !is_owner_only(path).unwrap_or(false) {
        return (
            DurableState::default(),
            Some("Notification settings are not private.".into()),
        );
    }
    let file = match OpenOptions::new().read(true).open(path) {
        Ok(file) => file,
        Err(_) => {
            return (
                DurableState::default(),
                Some("Notification settings are unavailable.".into()),
            )
        }
    };
    let opened = match file.metadata() {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_STATE_BYTES => metadata,
        _ => {
            return (
                DurableState::default(),
                Some("Notification settings are unreadable.".into()),
            )
        }
    };
    if opened.len() != metadata.len() {
        return (
            DurableState::default(),
            Some("Notification settings changed while loading.".into()),
        );
    }
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    if file
        .take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_STATE_BYTES
    {
        return (
            DurableState::default(),
            Some("Notification settings are unreadable.".into()),
        );
    }
    let parsed = serde_json::from_slice::<DurableState>(&bytes).ok();
    match parsed {
        Some(mut state)
            if state.version == 1
                && state.markers.len() <= MAX_MARKERS
                && state.markers.keys().all(|id| valid_id(id))
                && valid_interval(state.settings.reminder_interval_minutes) =>
        {
            migrate_legacy(&mut state, cfg!(target_os = "macos"));
            (state, None)
        }
        _ => (
            DurableState::default(),
            Some("Notification settings are invalid; defaults are active.".into()),
        ),
    }
}

fn save_state(path: &Path, state: &DurableState) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(state).map_err(std::io::Error::other)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(std::io::Error::other("notification state exceeds limit"));
    }
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = path.with_file_name(format!(
        "{SETTINGS_FILE}.{}.{}.{}.tmp",
        std::process::id(),
        stamp,
        id
    ));
    create_private_file(&temporary)?;
    let write_result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_APPROVAL_ID_BYTES && !id.chars().any(char::is_control)
}

fn valid_interval(interval: Option<u16>) -> bool {
    interval.is_none_or(|minutes| (MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&minutes))
}

/// The first-run question is owed where the platform asks for notification permission, until it is answered. A saved
/// file that could not be read shows no step: its answer is unknown.
fn onboarding_owed(state: &DurableState, platform_asks: bool, readable: bool) -> bool {
    readable && platform_asks && state.onboarding_answered != Some(true)
}

/// The error the status shows. A settings-file failure comes first and a runtime failure follows, one space apart,
/// so neither hides the other. The settings failure stays until a restart.
fn shown_error(settings_error: Option<&str>, runtime_error: Option<&str>) -> Option<String> {
    match (settings_error, runtime_error) {
        (Some(settings), Some(runtime)) => Some(format!("{settings} {runtime}")),
        (Some(message), None) | (None, Some(message)) => Some(message.to_owned()),
        (None, None) => None,
    }
}

fn status(inner: &Inner) -> Status {
    let durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
    let runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
    Status {
        enabled: durable.settings.enabled,
        onboarding: onboarding_owed(&durable, cfg!(target_os = "macos"), inner.state_readable),
        reminder_interval_minutes: durable.settings.reminder_interval_minutes,
        permission: runtime.permission,
        pending_count: runtime.pending_count,
        error: shown_error(inner.settings_error.as_deref(), runtime.error.as_deref()),
        reminder_paused_reason: if runtime.queue_available {
            None
        } else {
            Some(
                "Reminders paused: the local daemon does not report a queue capability.".to_owned(),
            )
        },
    }
}

fn set_error(inner: &Inner, message: Option<&str>) {
    inner
        .runtime
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .error = message.map(str::to_owned);
}

/// The notification permission the OS holds for this app, or `None` when the OS does not answer in time.
#[cfg(target_os = "macos")]
fn os_permission() -> Option<Permission> {
    if !bundled_app() {
        // An unbundled binary has no notification identity to ask about, so nothing is claimed.
        return Some(Permission::Unknown);
    }
    const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
    let (sender, receiver) = mpsc::channel();
    let handler = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
        // SAFETY: the notification center passes a settings object that is valid for this call.
        let authorization = unsafe { settings.as_ref() }.authorizationStatus();
        let _ = sender.send(authorization.0);
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .getNotificationSettingsWithCompletionHandler(&handler);
    permission_from_authorization(receiver.recv_timeout(QUERY_TIMEOUT).ok()?)
}

/// Windows and Linux do not report an app's notification permission, so none is claimed.
#[cfg(not(target_os = "macos"))]
fn os_permission() -> Option<Permission> {
    Some(Permission::Unknown)
}

/// Maps `UNAuthorizationStatus`: 0 not determined, 1 denied, 2 authorized, 3 provisional, 4 ephemeral.
#[cfg(any(target_os = "macos", test))]
fn permission_from_authorization(authorization: isize) -> Option<Permission> {
    match authorization {
        0 => Some(Permission::Prompt),
        1 => Some(Permission::Denied),
        2..=4 => Some(Permission::Granted),
        _ => None,
    }
}

/// UserNotifications needs an app bundle with an identifier; an unbundled binary would raise an exception.
#[cfg(target_os = "macos")]
fn bundled_app() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// Ends a waiting prompt request without an answer, so its Enable returns. Returns whether one was waiting. A callback
/// that arrives later still updates the permission, but it enables nothing, so a setting turned off stays off.
fn cancel_waiting(waiting: &mut Option<mpsc::Sender<PromptAnswer>>) -> bool {
    waiting
        .take()
        .is_some_and(|waiter| waiter.send(Ok(())).is_ok())
}

/// Asks macOS for notification permission and returns the receiver of its answer, or `None` when nothing is asked.
/// Only the Enable or Retry button starts this, so the system prompt never appears on its own.
#[cfg(target_os = "macos")]
fn begin_os_permission(
    inner: &Arc<Inner>,
    waiting: &mut Option<mpsc::Sender<PromptAnswer>>,
) -> Option<mpsc::Receiver<PromptAnswer>> {
    const REQUEST_FAILED: &str = "Unable to request OS notification permission.";
    if !bundled_app() {
        return None;
    }
    let (answered, answer) = mpsc::channel();
    // A newer request supersedes a waiting one, so at most one request waits for an answer at a time.
    cancel_waiting(waiting);
    *waiting = Some(answered.clone());
    let callback_inner = Arc::clone(inner);
    {
        let handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            let outcome = if error.is_null() {
                let state = if granted.as_bool() {
                    Permission::Granted
                } else {
                    Permission::Denied
                };
                {
                    let mut runtime = callback_inner
                        .runtime
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let ticket = take_permission_ticket(&mut runtime);
                    apply_permission(&mut runtime, ticket, state);
                }
                Ok(())
            } else {
                Err(REQUEST_FAILED)
            };
            publish(&callback_inner, &status(&callback_inner));
            let _ = answered.send(outcome);
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert,
                &handler,
            );
    }
    Some(answer)
}

/// Windows and Linux have no desktop notification permission prompt, so nothing is asked and nothing waits.
#[cfg(not(target_os = "macos"))]
fn begin_os_permission(
    _inner: &Arc<Inner>,
    _waiting: &mut Option<mpsc::Sender<PromptAnswer>>,
) -> Option<mpsc::Receiver<PromptAnswer>> {
    None
}

/// Waits on a worker thread for the answer to an OS prompt request, so the Enable that started it settles with it.
async fn await_os_answer(answer: mpsc::Receiver<PromptAnswer>) -> Result<(), &'static str> {
    match tauri::async_runtime::spawn_blocking(move || answer.recv()).await {
        Ok(Ok(outcome)) => outcome,
        // The request was released without an answer, so there is no answer to apply.
        _ => Ok(()),
    }
}

#[cfg(test)]
type PermissionQueryFn = dyn Fn() -> Option<Permission> + Send + Sync;

/// Test-only replacement for the OS permission read, so a slow query can be injected. A field on
/// `Inner` would be unreachable: no test can build an `Inner` (it owns a real `AppHandle`), so the
/// seam lives where the query is read.
#[cfg(test)]
static PERMISSION_QUERY_OVERRIDE: Mutex<Option<Box<PermissionQueryFn>>> = Mutex::new(None);

/// The OS permission read, or the injected one under test.
fn query_permission() -> Option<Permission> {
    #[cfg(test)]
    if let Some(query) = PERMISSION_QUERY_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return query();
    }
    os_permission()
}

fn refresh_permission(inner: &Inner) {
    let ticket = {
        let mut runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
        take_permission_ticket(&mut runtime)
    };
    let (state, error) = match query_permission() {
        Some(state) => (state, None),
        None => (Permission::Unavailable, Some(OS_UNAVAILABLE)),
    };
    let mut runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
    // A read that began before a newer answer must not overwrite it.
    if !apply_permission(&mut runtime, ticket, state) {
        return;
    }
    match error {
        Some(error) => runtime.error = Some(error.into()),
        None if runtime.error.as_deref() == Some(OS_UNAVAILABLE) => runtime.error = None,
        None => {}
    }
}

/// Refreshes the permission on a worker thread. The synchronous commands run on the UI thread, and the
/// macOS query can wait for the system, so it must not run there.
async fn refresh_permission_async(inner: &Arc<Inner>) {
    let inner = Arc::clone(inner);
    let _ = tauri::async_runtime::spawn_blocking(move || refresh_permission(&inner)).await;
}

fn publish(inner: &Inner, snapshot: &Status) -> Status {
    {
        let mut last = inner
            .last_published
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.as_ref() == Some(snapshot) {
            return snapshot.clone();
        }
        *last = Some(snapshot.clone());
    }
    if let Err(message) = update_badge(inner, snapshot.pending_count) {
        set_error(inner, Some(message));
        let updated = status(inner);
        *inner
            .last_published
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(updated.clone());
        if inner
            .app
            .emit("decision-notifications-status", &updated)
            .is_err()
        {
            set_error(inner, Some("Unable to publish notification status."));
            *inner
                .last_published
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            return status(inner);
        }
        return updated;
    }
    if inner
        .app
        .emit("decision-notifications-status", snapshot)
        .is_err()
    {
        set_error(inner, Some("Unable to publish notification status."));
        *inner
            .last_published
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        return status(inner);
    }
    snapshot.clone()
}

#[cfg(target_os = "windows")]
pub fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let icon = app
        .default_window_icon()
        .ok_or_else(|| std::io::Error::other("missing default window icon"))?
        .clone();
    tauri::tray::TrayIconBuilder::with_id("decision-notifications")
        .icon(icon)
        .tooltip("Pending decision count unavailable")
        .build(app)?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn create_tray(_app: &AppHandle) -> tauri::Result<()> {
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
fn tray_indicator_icon(
    base: &tauri::image::Image<'_>,
    count: Option<usize>,
) -> Result<tauri::image::Image<'static>, &'static str> {
    let width = base.width();
    let height = base.height();
    let mut rgba = base.rgba().to_vec();
    if rgba.len() != width as usize * height as usize * 4 {
        return Err("Windows tray icon data is invalid.");
    }
    if count != Some(0) {
        let color = if count.is_some() {
            [220, 40, 40, 255]
        } else {
            [245, 170, 20, 255]
        };
        let center_x = width as i32 - 4;
        let center_y = height as i32 - 4;
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let dx = x - center_x;
                let dy = y - center_y;
                if dx * dx + dy * dy <= 9 {
                    let offset = (y as usize * width as usize + x as usize) * 4;
                    rgba[offset..offset + 4].copy_from_slice(&color);
                }
            }
        }
    }
    Ok(tauri::image::Image::new_owned(rgba, width, height))
}

fn update_badge(inner: &Inner, count: Option<usize>) -> Result<(), &'static str> {
    #[cfg(target_os = "macos")]
    {
        let app = inner.app.clone();
        let label = match count {
            None => Some("?".to_owned()),
            Some(0) => None,
            Some(count) => Some(count.to_string()),
        };
        app.run_on_main_thread(move || {
            use objc2::MainThreadMarker;
            use objc2_app_kit::NSApplication;
            use objc2_foundation::NSString;
            let marker = MainThreadMarker::new().expect("AppKit updates run on the main thread");
            let tile = NSApplication::sharedApplication(marker).dockTile();
            let label = label.map(|value| NSString::from_str(&value));
            tile.setBadgeLabel(label.as_deref());
        })
        .map_err(|_| "Unable to update the macOS Dock badge.")?;
    }
    #[cfg(target_os = "windows")]
    {
        let tray = inner
            .app
            .tray_by_id("decision-notifications")
            .ok_or("Windows tray icon is unavailable.")?;
        let base = inner
            .app
            .default_window_icon()
            .ok_or("Windows tray icon is unavailable.")?;
        let icon = tray_indicator_icon(base, count)?;
        tray.set_icon(Some(icon))
            .map_err(|_| "Unable to update the Windows tray indicator.")?;
        let tooltip = match count {
            Some(0) => "No pending decisions".to_owned(),
            Some(1) => "1 pending decision".to_owned(),
            Some(count) => format!("{count} pending decisions"),
            None => "Pending decision count unavailable".to_owned(),
        };
        tray.set_tooltip(Some(&tooltip))
            .map_err(|_| "Unable to update the Windows tray count.")?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (inner, count);
    }
    Ok(())
}

fn invalidate_pending_state(runtime: &mut RuntimeState) {
    runtime.pending_count = None;
    runtime.pending_ids.clear();
    runtime.held_ids = None;
}

fn enqueue_relay_event(
    sender: &mpsc::SyncSender<RelayEvent>,
    overflowed: &AtomicBool,
    event: RelayEvent,
) {
    if sender.try_send(event).is_err() {
        overflowed.store(true, Ordering::Release);
    }
}

fn mark_unknown(inner: &Inner, message: &str) {
    {
        let mut runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
        invalidate_pending_state(&mut runtime);
        runtime.error = Some(message.to_owned());
    }
    publish(inner, &status(inner));
}

/// In-memory journal cursor persisted across reconnects within one `run` invocation.
#[derive(Default)]
struct JournalCursor {
    last_sequence: i64,
    epoch: Option<String>,
    requested_ts: BTreeMap<String, u64>,
    pending_ack: BTreeSet<String>,
}

/// Builds the `events.subscribe` params from a cursor. Sequence `<= 0` means "from the
/// beginning" (`{}`); otherwise `after_sequence` is set, with `epoch` only when present.
fn subscribe_params(sequence: i64, epoch: Option<&str>) -> Value {
    if sequence <= 0 {
        return json!({});
    }
    match epoch {
        Some(epoch) => json!({ "after_sequence": sequence, "epoch": epoch }),
        None => json!({ "after_sequence": sequence }),
    }
}

/// Advances a cursor to `sequence` only when it is exactly `cursor + 1` (contiguous replay).
/// On a gap the cursor is left untouched and `Err(())` is returned.
fn advance_cursor(cursor: &mut i64, sequence: i64) -> Result<(), ()> {
    if sequence == *cursor + 1 {
        *cursor = sequence;
        Ok(())
    } else {
        Err(())
    }
}

/// True when a stored Welcome epoch differs from the new one, meaning the journal was reset.
/// Returns `false` when no epoch has been stored yet (first connect).
fn epoch_reset_needed(stored: Option<&str>, welcome_epoch: Option<&str>) -> bool {
    stored.is_some() && stored != welcome_epoch
}

/// True when the subscribe reply carries a `-32017` (`ReplayGap`) or `-32018` (`EpochMismatch`)
/// error code, meaning the stored cursor is stale and must reset to 0.
fn is_cursor_reset_error(message: &Value) -> bool {
    matches!(
        message.get("error").and_then(|e| e.get("code")).and_then(Value::as_i64),
        Some(-32017 | -32018)
    )
}

/// True when `welcome["capabilities"]` contains an array item equal to `name`.
fn welcome_has_capability(welcome: &Value, name: &str) -> bool {
    welcome
        .get("capabilities")
        .and_then(Value::as_array)
        .is_some_and(|caps| caps.iter().any(|c| c.as_str() == Some(name)))
}

/// Drop guard that always releases `permission_refresh_in_flight`, even on panic.
struct InFlightGuard<'a>(&'a AtomicBool);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Claims the single-flight permission-refresh slot on `flag`, spawns `work` on a background
/// thread, and always releases the slot when the thread finishes (even on panic) or the spawn
/// fails. Returns `true` when this call won the claim, `false` when a refresh is already in flight
/// or could not be started.
fn try_start_permission_refresh(
    flag: Arc<AtomicBool>,
    work: impl FnOnce() + Send + 'static,
) -> bool {
    if flag
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    let flag_clone = Arc::clone(&flag);
    let spawned = std::thread::Builder::new()
        .name("decision-notifications-permission".into())
        .spawn(move || {
            let _guard = InFlightGuard(flag_clone.as_ref());
            work();
        });
    if spawned.is_err() {
        flag.store(false, Ordering::Release);
        return false;
    }
    true
}

/// Refreshes OS permission off the drain thread, coalesced so at most one refresh runs at a
/// time. Returns immediately when a refresh is already in flight.
fn spawn_permission_refresh(inner: &Arc<Inner>) {
    let inner = Arc::clone(inner);
    let flag = Arc::clone(&inner.permission_refresh_in_flight);
    let work = move || {
        refresh_permission(&inner);
        if !inner.stop.load(Ordering::Acquire) {
            publish(&inner, &status(&inner));
        }
    };
    let _ = try_start_permission_refresh(flag, work);
}

fn run(inner: Arc<Inner>) {
    spawn_permission_refresh(&inner);
    // The first snapshot of this process is the baseline: decisions already pending at app start
    // are recorded silently. Every later snapshot, including the first one after a reconnect, is
    // not: a decision that appeared while disconnected is announced.
    let mut baseline_done = false;
    let mut cursor = JournalCursor::default();
    loop {
        if inner.stop.load(Ordering::Acquire) {
            return;
        }
        let Some(data_dir) = inner.data_dir.as_ref() else {
            mark_unknown(&inner, "Local daemon data directory is unavailable.");
            sleep_or_stop(&inner, RETRY_DELAY);
            continue;
        };
        let (sender, receiver) = mpsc::sync_channel(EVENT_CAPACITY);
        let overflowed = Arc::new(AtomicBool::new(false));
        let open = |capabilities: &[Capability]| {
            let sender = sender.clone();
            let overflowed = Arc::clone(&overflowed);
            Relay::open(data_dir, capabilities, move |event| {
                enqueue_relay_event(&sender, &overflowed, event)
            })
        };
        // `queue.snapshot` tells which pending decisions wait on a dependency. A daemon without
        // it still works; reminders then pause because the hold state is unknown.
        let (relay, welcome) = match open(&[Capability::Events, Capability::Approvals, Capability::Queue])
        {
            Ok((relay, welcome)) => (relay, welcome),
            Err(RelayError::UnsupportedCapability) => {
                match open(&[Capability::Events, Capability::Approvals]) {
                    Ok((relay, welcome)) => (relay, welcome),
                    Err(_) => {
                        mark_unknown(&inner, "Unable to connect to the local daemon.");
                        sleep_or_stop(&inner, RETRY_DELAY);
                        continue;
                    }
                }
            }
            Err(_) => {
                mark_unknown(&inner, "Unable to connect to the local daemon.");
                sleep_or_stop(&inner, RETRY_DELAY);
                continue;
            }
        };
        let welcome_epoch = welcome.get("journal_epoch").and_then(Value::as_str);
        if epoch_reset_needed(cursor.epoch.as_deref(), welcome_epoch) {
            cursor.last_sequence = 0;
            cursor.requested_ts.clear();
            cursor.pending_ack.clear();
        }
        cursor.epoch = welcome_epoch.map(str::to_owned);
        let queue_available = welcome_has_capability(&welcome, "queue");
        let mut runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
        runtime.queue_available = queue_available;
        drop(runtime);
        let mut next_id = 1_u64;
        if send_rpc(
            &relay,
            next_id,
            "events.subscribe",
            subscribe_params(cursor.last_sequence, cursor.epoch.as_deref()),
        )
        .is_err()
        {
            relay.close();
            mark_unknown(&inner, "Unable to subscribe to decision events.");
            continue;
        }
        next_id += 1;
        let mut outstanding_generation = current_generation(&inner);
        let mut outstanding = match request_snapshot(&relay, &mut next_id, queue_available) {
            Ok(outstanding) => Some(outstanding),
            Err(_) => {
                relay.close();
                mark_unknown(&inner, "Unable to request pending decisions.");
                continue;
            }
        };
        let mut subscription: Option<String> = None;
        let subscription_deadline = Instant::now() + Duration::from_secs(10);
        let mut initial = false;
        // Real journal timestamps of unresolved `approval.requested` events (replayed or live).
        // Kept on the cursor so they survive reconnects instead of being lost each iteration.
        let mut snapshot_deadline = Instant::now() + SNAPSHOT_INTERVAL;
        let mut new_deadline: Option<Instant> = None;
        let mut reminder_deadline = Instant::now() + Duration::from_secs(30);
        // One-shot flag: after a -32017/-32018 rejection with cursor > 0, reconnect immediately
        // once instead of sleeping RETRY_DELAY, so the notifier does not tight-loop at cursor 0.
        let mut immediate_reconnect = false;
        loop {
            if inner.stop.load(Ordering::Acquire) {
                relay.close();
                return;
            }
            if overflowed.load(Ordering::Acquire) {
                mark_unknown(&inner, "Decision event backlog exceeded its safe limit.");
                break;
            }
            let now = Instant::now();
            if subscription.is_none() && now >= subscription_deadline {
                mark_unknown(&inner, "Decision event subscription timed out.");
                break;
            }
            if outstanding
                .as_ref()
                .is_some_and(|pending| now >= pending.deadline)
            {
                mark_unknown(&inner, "Pending decision snapshot timed out.");
                break;
            }
            let refresh_requested = current_generation(&inner) != outstanding_generation;
            let snapshot_due = refresh_requested
                || now >= snapshot_deadline
                || new_deadline.is_some_and(|deadline| now >= deadline);
            if snapshot_due && outstanding.is_none() {
                outstanding_generation = current_generation(&inner);
                match request_snapshot(&relay, &mut next_id, queue_available) {
                    Ok(pending) => outstanding = Some(pending),
                    Err(_) => {
                        mark_unknown(&inner, "Unable to request pending decisions.");
                        break;
                    }
                }
                snapshot_deadline = now + SNAPSHOT_INTERVAL;
                new_deadline = None;
            }
            if now >= reminder_deadline && initial {
                spawn_permission_refresh(&inner);
                publish(&inner, &status(&inner));
                send_due_reminder(&inner);
                reminder_deadline = now + Duration::from_secs(30);
            }
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(RelayEvent::Closed(_)) => break,
                Ok(RelayEvent::Message(message)) => {
                    let response_id = message.get("id").and_then(Value::as_u64);
                    if response_id == Some(1) {
                        subscription = message
                            .get("result")
                            .and_then(|result| result.get("subscription_id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        if subscription.is_none() {
                            if is_cursor_reset_error(&message) && cursor.last_sequence > 0 {
                                cursor.last_sequence = 0;
                                cursor.epoch = None;
                                cursor.requested_ts.clear();
                                cursor.pending_ack.clear();
                                immediate_reconnect = true;
                                break;
                            }
                            mark_unknown(&inner, "Decision event subscription was rejected.");
                            break;
                        }
                    } else if response_id.is_some()
                        && outstanding
                            .as_ref()
                            .is_some_and(|pending| pending.owns(response_id))
                    {
                        let Some(pending) = outstanding.as_mut() else {
                            continue;
                        };
                        if response_id == Some(pending.approvals_id) {
                            let Some(rows) = message.get("result").and_then(Value::as_array) else {
                                mark_unknown(&inner, "Unable to read pending decisions.");
                                break;
                            };
                            pending.rows = Some(pending_rows(rows));
                        } else {
                            // A failed or malformed `queue.snapshot` leaves the hold state unknown.
                            pending.waiting_tasks =
                                Some(message.get("result").and_then(dependency_waiting_tasks));
                        }
                        if outstanding.as_ref().is_some_and(Outstanding::complete) {
                            let Some((rows, waiting_tasks)) =
                                outstanding.take().and_then(Outstanding::finish)
                            else {
                                continue;
                            };
                            let ids: BTreeSet<String> =
                                rows.iter().map(|(id, _)| id.clone()).collect();
                            let held = held_approval_ids(&rows, waiting_tasks.as_ref());
                            reconcile(
                                &inner,
                                &ids,
                                held,
                                !baseline_done,
                                &cursor.requested_ts,
                                &cursor.pending_ack,
                            );
                            refresh_known_count(&inner);
                            initial = true;
                            baseline_done = true;
                            // Decided under the state lock, which an enable also takes, so a snapshot that
                            // predates the latest refresh or enable decides nothing.
                            notify_new(&inner, outstanding_generation);
                            cursor.pending_ack.clear();
                            snapshot_deadline = Instant::now() + SNAPSHOT_INTERVAL;
                            publish(&inner, &status(&inner));
                        }
                    } else if message.get("method").and_then(Value::as_str) == Some("events.event")
                    {
                        let params = &message["params"];
                        if params.get("subscription_id").and_then(Value::as_str)
                            != subscription.as_deref()
                        {
                            continue;
                        }
                        // Refresh the snapshot deadline on replay progress while awaiting
                        // `approvals.list`, so a long journal replay does not time out while
                        // events are still arriving; a stalled stream still hits the 10s limit.
                        if let Some(pending) = outstanding.as_mut() {
                            pending.refresh_deadline_for_replay(Instant::now());
                        }
                        let event = &params["event"];
                        let kind = event.get("kind").and_then(Value::as_str).unwrap_or("");
                        let seq = event.get("sequence").and_then(Value::as_i64);
                        if let Some(seq) = seq {
                            if seq != cursor.last_sequence + 1 {
                                mark_unknown(
                                    &inner,
                                    "Decision event stream had a sequence gap.",
                                );
                                break;
                            }
                        }
                        let Some(id) = event.get("payload").and_then(approval_id) else {
                            if let Some(seq) = seq {
                                let _ = advance_cursor(&mut cursor.last_sequence, seq);
                            }
                            continue;
                        };
                        if kind == "approval.requested" {
                            // Only a real journal timestamp counts; none means the age stays unknown.
                            if let Some(at) = event
                                .get("created_at")
                                .and_then(Value::as_str)
                                .and_then(parse_timestamp)
                            {
                                remember_requested(&mut cursor.requested_ts, &id, at);
                                adopt_requested_at(&inner, &id, at);
                            }
                            if initial {
                                new_deadline = Some(Instant::now() + AGGREGATE_WINDOW);
                            }
                        } else if is_acknowledgement_event(kind) {
                            cursor.requested_ts.remove(&id);
                            if answer_must_be_kept(outstanding.as_ref(), kind)
                                && !insert_acknowledgement_id(&mut cursor.pending_ack, &id)
                            {
                                mark_unknown(
                                    &inner,
                                    "Acknowledgement backlog exceeded its safe limit.",
                                );
                                break;
                            }
                            apply_answered_event(&inner, &id);
                            new_deadline = Some(Instant::now() + AGGREGATE_WINDOW);
                        }
                        if let Some(seq) = seq {
                            let _ = advance_cursor(&mut cursor.last_sequence, seq);
                        }
                    } else if message.get("method").and_then(Value::as_str) == Some("events.error")
                    {
                        mark_unknown(&inner, "Decision event stream failed.");
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        relay.close();
        if !inner.stop.load(Ordering::Acquire) {
            let current = status(&inner);
            // Runtime errors only: a settings error must not stop a lost connection from being recorded.
            let no_runtime_error = inner
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .error
                .is_none();
            if current.pending_count.is_some() || no_runtime_error {
                mark_unknown(
                    &inner,
                    "Daemon event connection lost; pending state unknown.",
                );
            }
            let skip_sleep = immediate_reconnect;
            immediate_reconnect = false;
            if !skip_sleep {
                sleep_or_stop(&inner, RETRY_DELAY);
            }
        }
    }
}

fn approval_id(value: &Value) -> Option<String> {
    let id = value
        .get("id")
        .or_else(|| value.get("approval_id"))?
        .as_str()?;
    valid_id(id).then(|| id.to_owned())
}

fn is_acknowledgement_event(kind: &str) -> bool {
    matches!(
        kind,
        "review.changes_requested"
            | "approval.approved"
            | "approval.rejected"
            | "approval.superseded"
    )
}

fn acknowledge_marker(marker: &mut Marker) -> bool {
    if marker.acknowledged {
        false
    } else {
        marker.acknowledged = true;
        true
    }
}

fn apply_acknowledgements(markers: &mut BTreeMap<String, Marker>, ids: &BTreeSet<String>) -> bool {
    let mut changed = false;
    for id in ids {
        if let Some(marker) = markers.get_mut(id) {
            changed |= acknowledge_marker(marker);
        }
    }
    changed
}

fn insert_acknowledgement_id(ids: &mut BTreeSet<String>, id: &str) -> bool {
    if ids.contains(id) {
        return true;
    }
    if ids.len() >= MAX_MARKERS {
        return false;
    }
    ids.insert(id.to_owned())
}

/// Whether an acknowledgement event must be kept until the pending list in flight is reconciled.
/// Terminal answers (`approval.approved`, `approval.rejected`, `approval.superseded`) received
/// before the `approvals.list` reply were journaled before the list was read, so the list leaves
/// them out; keeping them during a long journal replay would overflow the backlog cap.
/// `review.changes_requested` leaves the approval `Requested`, so `approvals.list` still returns
/// it and its acknowledgement must be kept even when replayed before the list reply.
fn answer_must_be_kept(outstanding: Option<&Outstanding>, kind: &str) -> bool {
    let Some(pending) = outstanding else {
        return false;
    };
    pending.rows.is_some() || kind == "review.changes_requested"
}

fn apply_answered_event(inner: &Inner, id: &str) {
    let mut durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
    let changed = durable.markers.get_mut(id).is_some_and(acknowledge_marker);
    if changed && save_state(&inner.path, &durable).is_err() {
        set_error(inner, Some("Unable to save notification history."));
    }
}

/// Remembers a real journal timestamp. When the map is full a new id is skipped, which only leaves
/// that decision's age unknown (it is then never reminded by age).
fn remember_requested(requested: &mut BTreeMap<String, u64>, id: &str, at: u64) {
    if requested.contains_key(id) || requested.len() < MAX_MARKERS {
        requested.insert(id.to_owned(), at);
    }
}

/// Fills in the real request time of a known decision that has none yet. Returns whether it did.
fn adopt_requested_time(markers: &mut BTreeMap<String, Marker>, id: &str, at: u64) -> bool {
    match markers.get_mut(id) {
        Some(marker) if marker.requested_at.is_none() => {
            marker.requested_at = Some(at);
            true
        }
        _ => false,
    }
}

fn adopt_requested_at(inner: &Inner, id: &str, at: u64) {
    let mut durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
    if adopt_requested_time(&mut durable.markers, id, at)
        && save_state(&inner.path, &durable).is_err()
    {
        set_error(inner, Some("Unable to save notification history."));
    }
}

/// `(approval id, task id)` of one pending decision.
type PendingRow = (String, Option<String>);

fn pending_rows(rows: &[Value]) -> Vec<PendingRow> {
    rows.iter()
        .filter_map(|row| {
            let task = row
                .pointer("/action/task_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            approval_id(row).map(|id| (id, task))
        })
        .collect()
}

/// Task ids that `queue.snapshot` reports as waiting on a dependency. `None` when the result is
/// not a queue snapshot.
fn dependency_waiting_tasks(result: &Value) -> Option<BTreeSet<String>> {
    let queued = result.get("queued")?.as_array()?;
    Some(
        queued
            .iter()
            .filter(|entry| {
                entry.get("waiting_reason").and_then(Value::as_str) == Some("dependency")
            })
            .filter_map(|entry| {
                entry
                    .get("task_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect(),
    )
}

/// Pending decisions whose task waits on a dependency. `None` (unknown) when the queue state is
/// unknown.
fn held_approval_ids(
    rows: &[PendingRow],
    waiting_tasks: Option<&BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    let waiting = waiting_tasks?;
    Some(
        rows.iter()
            .filter(|(_, task)| task.as_ref().is_some_and(|task| waiting.contains(task)))
            .map(|(id, _)| id.clone())
            .collect(),
    )
}

/// The two read-only requests of one snapshot, answered independently.
struct Outstanding {
    approvals_id: u64,
    queue_id: Option<u64>,
    deadline: Instant,
    rows: Option<Vec<PendingRow>>,
    /// Outer `None`: queue reply not received yet. Inner `None`: hold state unknown.
    waiting_tasks: Option<Option<BTreeSet<String>>>,
}

impl Outstanding {
    const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

    fn owns(&self, id: Option<u64>) -> bool {
        id == Some(self.approvals_id) || (id.is_some() && id == self.queue_id)
    }

    fn complete(&self) -> bool {
        self.rows.is_some() && self.waiting_tasks.is_some()
    }

    fn finish(self) -> Option<(Vec<PendingRow>, Option<BTreeSet<String>>)> {
        Some((self.rows?, self.waiting_tasks?))
    }

    /// Extends the snapshot deadline while journal replay events arrive before `approvals.list`
    /// is answered, keeping the 10-second idle timeout for stalled connections.
    fn refresh_deadline_for_replay(&mut self, now: Instant) {
        if self.rows.is_none() {
            self.deadline = now + Self::RESPONSE_TIMEOUT;
        }
    }
}

/// Builds a request only for a read-only method; anything else is refused.
fn rpc_request(id: u64, method: &str, params: Value) -> Option<Value> {
    READ_ONLY_METHODS
        .contains(&method)
        .then(|| json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
}

fn send_rpc(relay: &Relay, id: u64, method: &str, params: Value) -> Result<(), ()> {
    let request = rpc_request(id, method, params).ok_or(())?;
    relay.send(request).map_err(|_| ())
}

fn request_snapshot(
    relay: &Relay,
    next_id: &mut u64,
    queue_available: bool,
) -> Result<Outstanding, ()> {
    let approvals_id = *next_id;
    *next_id += 1;
    send_rpc(relay, approvals_id, "approvals.list", Value::Null)?;
    let queue_id = if queue_available {
        let id = *next_id;
        *next_id += 1;
        send_rpc(relay, id, "queue.snapshot", Value::Null)?;
        Some(id)
    } else {
        None
    };
    Ok(Outstanding {
        approvals_id,
        queue_id,
        deadline: Instant::now() + Outstanding::RESPONSE_TIMEOUT,
        rows: None,
        waiting_tasks: if queue_available { None } else { Some(None) },
    })
}

fn refresh_known_count(inner: &Inner) {
    let durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
    let mut runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
    if runtime.pending_count.is_some() {
        runtime.pending_count = pending_count(Some(&runtime.pending_ids), &durable.markers);
    }
}

fn prune_resolved(markers: &mut BTreeMap<String, Marker>, pending: &BTreeSet<String>) -> bool {
    let before = markers.len();
    markers.retain(|id, _| pending.contains(id));
    before != markers.len()
}

fn pending_count(
    pending: Option<&BTreeSet<String>>,
    markers: &BTreeMap<String, Marker>,
) -> Option<usize> {
    pending.map(|ids| {
        ids.iter()
            .filter(|id| !markers.get(*id).is_some_and(|marker| marker.acknowledged))
            .count()
    })
}

fn should_notify_new(marker: &Marker) -> bool {
    !marker.acknowledged && !marker.new_notification_attempted
}

fn recoverable_daemon_error(error: Option<&str>) -> bool {
    matches!(
        error,
        Some(
            "Local daemon data directory is unavailable."
                | "Unable to connect to the local daemon."
                | "Unable to subscribe to decision events."
                | "Unable to request pending decisions."
                | "Decision event subscription timed out."
                | "Decision event subscription was rejected."
                | "Pending decision snapshot timed out."
                | "Unable to read pending decisions."
                | "Decision event stream failed."
                | "Decision event stream had a sequence gap."
                | "Decision event backlog exceeded its safe limit."
                | "Acknowledgement backlog exceeded its safe limit."
                | "New decision backlog exceeded its safe limit."
                | "Daemon event connection lost; pending state unknown."
                | "Notification history is full; new alerts are paused."
                | "Unable to save notification history."
        )
    )
}

fn insert_marker_if_room(
    markers: &mut BTreeMap<String, Marker>,
    id: String,
    marker: Marker,
) -> bool {
    if markers.contains_key(&id) || markers.len() >= MAX_MARKERS {
        return false;
    }
    markers.insert(id, marker);
    true
}
/// Records the pending decisions. `baseline` is true only for the first snapshot of this app
/// process: decisions already pending then are recorded as already announced, so launching the app
/// never produces a notification burst. A later snapshot (including the first one after a
/// reconnect) leaves a decision it has not seen before unannounced, so it is announced once.
/// `requested` holds real journal timestamps only; a decision without one keeps an unknown age.
fn reconcile_markers(
    markers: &mut BTreeMap<String, Marker>,
    pending: &BTreeSet<String>,
    baseline: bool,
    requested: &BTreeMap<String, u64>,
    acknowledgement_ids: &BTreeSet<String>,
    now: u64,
) -> (bool, bool) {
    let mut changed = prune_resolved(markers, pending);
    let mut at_capacity = false;
    for id in pending {
        let requested_at = requested.get(id).copied().filter(|at| *at <= now);
        if markers.contains_key(id) {
            if let Some(at) = requested_at {
                changed |= adopt_requested_time(markers, id, at);
            }
            continue;
        }
        let marker = Marker {
            requested_at,
            last_notified_at: None,
            last_reminded_at: None,
            new_notification_attempted: baseline,
            acknowledged: false,
            silenced: false,
            deferred_until: None,
        };
        if insert_marker_if_room(markers, id.clone(), marker) {
            changed = true;
        } else {
            at_capacity = true;
        }
    }
    changed |= apply_acknowledgements(markers, acknowledgement_ids);
    (changed, at_capacity)
}

fn reconcile(
    inner: &Inner,
    pending: &BTreeSet<String>,
    held: Option<BTreeSet<String>>,
    baseline: bool,
    requested: &BTreeMap<String, u64>,
    acknowledgement_ids: &BTreeSet<String>,
) {
    let now = unix_now();
    let mut durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
    let (changed, at_capacity) = reconcile_markers(
        &mut durable.markers,
        pending,
        baseline,
        requested,
        acknowledgement_ids,
        now,
    );
    let retry_save = inner
        .runtime
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .error
        .as_deref()
        == Some("Unable to save notification history.");
    let saved = !changed && !retry_save || save_state(&inner.path, &durable).is_ok();
    let count = pending_count(Some(pending), &durable.markers);
    drop(durable);
    let mut runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
    runtime.pending_ids = pending.clone();
    runtime.held_ids = held;
    runtime.pending_count = count;
    if !saved {
        runtime.error = Some("Unable to save notification history.".into());
    } else if at_capacity {
        runtime.error = Some("Notification history is full; new alerts are paused.".into());
    } else if recoverable_daemon_error(runtime.error.as_deref()) {
        runtime.error = None;
    }
}

/// Parses a journal `created_at`: SQLite `CURRENT_TIMESTAMP` (`YYYY-MM-DD HH:MM:SS`, UTC) as the
/// daemon stores it, or RFC 3339. Anything else, or a future time, is not a real timestamp.
fn parse_timestamp_at(timestamp: &str, now: u64) -> Option<u64> {
    let parsed =
        time::OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339)
            .ok()
            .or_else(|| {
                let format = time::format_description::parse_borrowed::<2>(
                    "[year]-[month]-[day] [hour]:[minute]:[second]",
                )
                .ok()?;
                Some(
                    time::PrimitiveDateTime::parse(timestamp, &format)
                        .ok()?
                        .assume_utc(),
                )
            })?
            .unix_timestamp();
    u64::try_from(parsed).ok().filter(|value| *value <= now)
}

fn parse_timestamp(timestamp: &str) -> Option<u64> {
    parse_timestamp_at(timestamp, unix_now())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A reminder is due once the decision is `interval` old by its real request time, then every
/// `interval` after the last reminder. No real request time means no age, so never due. Answered,
/// silenced and deferred (until the deferral passes) decisions are never due.
fn reminder_due(marker: &Marker, now: u64, interval: Option<u16>) -> bool {
    let (Some(minutes), Some(requested_at)) = (interval, marker.requested_at) else {
        return false;
    };
    let since = marker.last_reminded_at.unwrap_or(requested_at);
    !marker.acknowledged
        && !marker.silenced
        && marker.deferred_until.is_none_or(|until| now >= until)
        && requested_at <= now
        && now.saturating_sub(since) >= u64::from(minutes) * 60
}

/// Pending decisions to remind about now. Decisions waiting on a dependency are excluded; when
/// that is unknown (`held` is `None`) nothing is reminded.
fn reminders_due(
    markers: &BTreeMap<String, Marker>,
    pending: &BTreeSet<String>,
    held: Option<&BTreeSet<String>>,
    now: u64,
    interval: Option<u16>,
) -> Vec<String> {
    let Some(held) = held else {
        return Vec::new();
    };
    markers
        .iter()
        .filter(|(id, marker)| {
            pending.contains(*id) && !held.contains(*id) && reminder_due(marker, now, interval)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

fn notification_allowed(enabled: bool, permission: Permission) -> bool {
    enabled && matches!(permission, Permission::Granted | Permission::Unknown)
}
fn delivery_allowed(known: bool, enabled: bool, permission: Permission) -> bool {
    known && notification_allowed(enabled, permission)
}

/// The announced decisions whose reminder is due now. Reminders wait while an enable notice is owed: that notice
/// counts the same decisions and restarts their interval, so a reminder first would repeat them.
fn due_reminders(
    durable: &DurableState,
    pending: &BTreeSet<String>,
    held: Option<&BTreeSet<String>>,
    now: u64,
) -> Vec<String> {
    if durable.enable_notice_owed {
        return Vec::new();
    }
    let interval = durable.settings.reminder_interval_minutes;
    reminders_due(&durable.markers, pending, held, now, interval)
        .into_iter()
        // Announced first (see `notify_new`), so an enable notice is never doubled by a reminder.
        .filter(|id| {
            durable
                .markers
                .get(id)
                .is_some_and(|marker| marker.new_notification_attempted)
        })
        .collect()
}

fn send_due_reminder(inner: &Inner) {
    let now = unix_now();
    let (enabled, interval, permission, known, due) = {
        let durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let interval = durable.settings.reminder_interval_minutes;
        let due = due_reminders(
            &durable,
            &runtime.pending_ids,
            runtime.held_ids.as_ref(),
            now,
        );
        (
            durable.settings.enabled,
            interval,
            runtime.permission,
            runtime.pending_count.is_some(),
            due,
        )
    };
    if interval.is_none() || due.is_empty() || !delivery_allowed(known, enabled, permission) {
        return;
    }
    let count = due.len();
    // Sent before it is recorded, so a reminder that could not be delivered is due again on the next tick.
    let delivered = inner
        .app
        .notification()
        .builder()
        .title("Decision reminder")
        .body(notification_body(count))
        .show()
        .is_ok();
    if !delivered {
        set_error(inner, Some("Unable to deliver OS notification."));
        publish(inner, &status(inner));
        return;
    }
    let mut durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
    for id in &due {
        if let Some(marker) = durable.markers.get_mut(id) {
            marker.last_reminded_at = Some(now);
        }
    }
    let saved = save_state(&inner.path, &durable).is_ok();
    drop(durable);
    set_error(
        inner,
        (!saved).then_some("Unable to save notification history."),
    );
    publish(inner, &status(inner));
}

fn notification_body(count: usize) -> String {
    if count == 1 {
        "1 decision is waiting for your review.".into()
    } else {
        format!("{count} decisions are waiting for your review.")
    }
}

/// The decisions the next notice announces, or none while the pending state or the system permission does
/// not allow one. An owed enable notice covers every unanswered decision; otherwise each new decision is
/// announced once.
fn notice_decisions(
    durable: &DurableState,
    pending: &BTreeSet<String>,
    known: bool,
    permission: Permission,
) -> Vec<String> {
    if !delivery_allowed(known, durable.settings.enabled, permission) {
        return Vec::new();
    }
    let owed = durable.enable_notice_owed;
    // An enable notice counts the decisions it can mark, so it waits while one can still get a marker.
    // Once the marker map is full, the rest are announced when a slot frees, so the notice does not wait on them.
    let room = durable.markers.len() < MAX_MARKERS;
    if owed && room && pending.iter().any(|id| !durable.markers.contains_key(id)) {
        return Vec::new();
    }
    pending
        .iter()
        .filter(|id| match durable.markers.get(*id) {
            Some(marker) if owed => !marker.acknowledged,
            Some(marker) => should_notify_new(marker),
            None => false,
        })
        .cloned()
        .collect()
}

/// Whether an owed enable notice has nothing left to count, so it is settled without a send: no decision is
/// unanswered, or the marker map is full and every decision it could count is answered. The permission must allow
/// a notice. A later launch then treats decisions that arrive as its baseline, not as a fresh enable count.
fn enable_notice_settled(
    durable: &DurableState,
    unanswered: Option<usize>,
    nothing_to_count: bool,
    permission: Permission,
) -> bool {
    let counted = unanswered == Some(0)
        || (nothing_to_count && unanswered.is_some() && durable.markers.len() >= MAX_MARKERS);
    durable.enable_notice_owed
        && counted
        && delivery_allowed(true, durable.settings.enabled, permission)
}

/// Records that a notice announced these decisions. `owed_delivered` says the notice settled the enable
/// obligation it was made for, which is cleared only if no newer enable has been made since.
fn record_announced(
    durable: &mut DurableState,
    decisions: &[String],
    now: u64,
    owed_delivered: bool,
) {
    let interval = durable.settings.reminder_interval_minutes;
    if owed_delivered {
        durable.enable_notice_owed = false;
    }
    for id in decisions {
        if let Some(marker) = durable.markers.get_mut(id) {
            marker.new_notification_attempted = true;
            marker.last_notified_at = Some(now);
            // A decision already due for a reminder is reminded by this notice, so its next
            // reminder comes a full interval later.
            if reminder_due(marker, now, interval) {
                marker.last_reminded_at = Some(now);
            }
        }
    }
}

fn notify_new(inner: &Inner, generation: u64) {
    let now = unix_now();
    let (decisions, epoch, settled) = {
        let durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
        let runtime = inner.runtime.lock().unwrap_or_else(|e| e.into_inner());
        // Checked under the state lock, which an enable also takes, so a snapshot that predates an enable
        // cannot send a partial count.
        if runtime.refresh_generation != generation {
            return;
        }
        let decisions = notice_decisions(
            &durable,
            &runtime.pending_ids,
            runtime.pending_count.is_some(),
            runtime.permission,
        );
        let settled = enable_notice_settled(
            &durable,
            runtime.pending_count,
            decisions.is_empty(),
            runtime.permission,
        );
        (
            decisions,
            inner.enable_epoch.load(Ordering::Acquire),
            settled,
        )
    };
    if settled {
        let mut durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
        // Settled only for the enable it was decided for: a newer enable owes its own notice.
        if inner.enable_epoch.load(Ordering::Acquire) == epoch {
            durable.enable_notice_owed = false;
            let saved = save_state(&inner.path, &durable).is_ok();
            drop(durable);
            set_error(
                inner,
                (!saved).then_some("Unable to save notification history."),
            );
            publish(inner, &status(inner));
        }
        return;
    }
    if decisions.is_empty() {
        return;
    }
    // Sent before its decisions are marked, so a notice that could not be delivered stays owed.
    let delivered = inner
        .app
        .notification()
        .builder()
        .title("Decision needed")
        .body(notification_body(decisions.len()))
        .show()
        .is_ok();
    if !delivered {
        set_error(inner, Some("Unable to deliver OS notification."));
        publish(inner, &status(inner));
        return;
    }
    let mut durable = inner.durable.lock().unwrap_or_else(|e| e.into_inner());
    // Clears the obligation only if no enable has been made while this send was in flight.
    let owed_delivered = inner.enable_epoch.load(Ordering::Acquire) == epoch;
    record_announced(&mut durable, &decisions, now, owed_delivered);
    let saved = save_state(&inner.path, &durable).is_ok();
    drop(durable);
    set_error(
        inner,
        (!saved).then_some("Unable to save notification history."),
    );
    publish(inner, &status(inner));
}

fn sleep_or_stop(inner: &Inner, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !inner.stop.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses and applies a settings request in one step, for tests that set the durable state directly.
    fn update_settings(
        path: &Path,
        state: &mut DurableState,
        input: Value,
    ) -> Result<SetRequest, &'static str> {
        let request = parse_set_request(input)?;
        apply_settings(path, state, &request)?;
        Ok(request)
    }

    #[test]
    fn an_explicit_null_interval_turns_reminders_off_and_an_absent_one_keeps_it() {
        let absent =
            parse_set_request(serde_json::json!({"enabled": true, "request_permission": false}))
                .unwrap();
        assert_eq!(absent.reminder_interval_minutes, None);
        let off = parse_set_request(serde_json::json!({"enabled": true, "reminder_interval_minutes": null, "request_permission": false})).unwrap();
        assert_eq!(off.reminder_interval_minutes, Some(None));
        let sixty = parse_set_request(serde_json::json!({"enabled": true, "reminder_interval_minutes": 60, "request_permission": false})).unwrap();
        assert_eq!(sixty.reminder_interval_minutes, Some(Some(60)));
    }

    #[test]
    fn an_older_toggle_that_arrives_late_is_refused() {
        let mut last = ToggleOrder::default();
        let order = |session, sequence| ToggleOrder { session, sequence };
        assert!(accept_toggle(&mut last, order(1, 1)));
        assert!(accept_toggle(&mut last, order(1, 2)));
        assert!(!accept_toggle(&mut last, order(1, 1)));
        assert!(accept_toggle(&mut last, order(1, 2)));
        // A newer page session outranks every click of the older one.
        assert!(accept_toggle(&mut last, order(2, 1)));
        // A closed window's late click cannot undo a click from the newer window.
        assert!(!accept_toggle(&mut last, order(1, 3)));
    }

    fn marker() -> Marker {
        Marker {
            requested_at: Some(1_000),
            last_notified_at: None,
            last_reminded_at: None,
            new_notification_attempted: false,
            acknowledged: false,
            silenced: false,
            deferred_until: None,
        }
    }

    const FOUR_HOURS: u64 = 4 * 60 * 60;

    #[test]
    fn defaults_and_interval_bounds_are_supported() {
        assert!(!Settings::default().enabled);
        // Owner decision 72334: the default reminder interval is 4 hours.
        assert_eq!(DEFAULT_INTERVAL_MINUTES, 240);
        assert_eq!(Settings::default().reminder_interval_minutes, Some(240));
        assert_eq!(unavailable_status("x").reminder_interval_minutes, Some(240));
        assert!(valid_interval(Some(DEFAULT_INTERVAL_MINUTES)));
        assert!(valid_interval(None));
        assert!(valid_interval(Some(5)));
        assert!(valid_interval(Some(1440)));
        assert!(!valid_interval(Some(4)));
        assert!(!valid_interval(Some(1441)));
    }

    #[test]
    fn reset_removes_notification_history_and_only_its_abandoned_staged_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let staged = directory.path().join(format!("{SETTINGS_FILE}.12.1234.0.tmp"));
        let unrelated = [
            format!("{SETTINGS_FILE}.bak"),
            format!("{SETTINGS_FILE}.12.1234.tmp"),
            format!("{SETTINGS_FILE}.12.1234.0.tmp.bak"),
            format!("{SETTINGS_FILE}.12.1234.0.extra.tmp"),
            format!("{SETTINGS_FILE}.12.01234.0.tmp"),
            format!("{SETTINGS_FILE}.12.1234.+0.tmp"),
            format!("{SETTINGS_FILE}.4294967296.1234.0.tmp"),
        ];
        fs::write(&path, "history").unwrap();
        fs::write(&staged, "staged history").unwrap();
        for name in &unrelated {
            fs::write(directory.path().join(name), "keep").unwrap();
        }
        let folder = directory.path().join(format!("{SETTINGS_FILE}.12.1234.1.tmp"));
        fs::create_dir(&folder).unwrap();

        remove_settings_files(directory.path()).unwrap();

        assert!(!path.exists());
        assert!(!staged.exists());
        for name in &unrelated {
            assert_eq!(fs::read(directory.path().join(name)).unwrap(), b"keep");
        }
        assert!(folder.is_dir());
    }

    #[test]
    fn invalid_settings_leave_memory_and_private_disk_state_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let mut state = DurableState::default();
        state.settings.enabled = true;
        state.markers.insert("approval-1".into(), marker());
        save_state(&path, &state).unwrap();
        let memory_before = serde_json::to_vec(&state).unwrap();
        let disk_before = fs::read(&path).unwrap();

        let result = update_settings(
            &path,
            &mut state,
            serde_json::json!({
                "enabled": false,
                "reminder_interval_minutes": 4,
                "request_permission": false
            }),
        );

        assert!(result.is_err());
        assert_eq!(serde_json::to_vec(&state).unwrap(), memory_before);
        assert_eq!(fs::read(&path).unwrap(), disk_before);
    }

    #[test]
    fn a_turn_off_of_an_off_state_answers_onboarding_and_saves_but_an_interval_save_does_not() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let mut state = DurableState::default();
        let interval = parse_set_request(json!({
            "enabled": null,
            "reminder_interval_minutes": 60,
            "request_permission": false
        }))
        .unwrap();
        // The interval changes and is saved, but the first-run question stays open.
        assert!(apply_settings(&path, &mut state, &interval).unwrap());
        assert_eq!(state.onboarding_answered, Some(false));
        let off = parse_set_request(json!({
            "enabled": false,
            "reminder_interval_minutes": 60,
            "request_permission": false
        }))
        .unwrap();
        // Already off, but the answer is new, so the change is saved.
        assert!(apply_settings(&path, &mut state, &off).unwrap());
        let (saved, error) = load_state(&path);
        assert_eq!(error, None);
        assert_eq!(saved.onboarding_answered, Some(true));
        // Nothing differs now, so nothing is saved.
        assert!(!apply_settings(&path, &mut state, &off).unwrap());
    }

    #[test]
    fn delivery_requires_known_state_enabled_setting_and_a_granted_or_unreported_permission() {
        assert!(delivery_allowed(true, true, Permission::Granted));
        assert!(delivery_allowed(true, true, Permission::Unknown));
        assert!(!delivery_allowed(false, true, Permission::Granted));
        assert!(!delivery_allowed(true, false, Permission::Granted));
        for permission in [
            Permission::Denied,
            Permission::Prompt,
            Permission::Unavailable,
        ] {
            assert!(!delivery_allowed(true, true, permission));
        }
    }

    #[test]
    fn reminder_fires_at_four_hours_then_every_four_hours_from_the_real_request_time() {
        let requested = Marker {
            requested_at: Some(10_000),
            ..marker()
        };
        let interval = Some(DEFAULT_INTERVAL_MINUTES);
        assert!(!reminder_due(&requested, 10_000 + FOUR_HOURS - 1, interval));
        assert!(reminder_due(&requested, 10_000 + FOUR_HOURS, interval));
        // Announcing the new decision does not move the first reminder.
        let announced = Marker {
            last_notified_at: Some(10_100),
            ..requested.clone()
        };
        assert!(reminder_due(&announced, 10_000 + FOUR_HOURS, interval));
        // After a reminder the next one is four hours later, again and again.
        let reminded_at = 10_000 + FOUR_HOURS + 30;
        let reminded = Marker {
            last_reminded_at: Some(reminded_at),
            ..requested.clone()
        };
        assert!(!reminder_due(
            &reminded,
            reminded_at + FOUR_HOURS - 1,
            interval
        ));
        assert!(reminder_due(&reminded, reminded_at + FOUR_HOURS, interval));
        // Reminders off, a future request time and an answered decision are never due.
        assert!(!reminder_due(&requested, 10_000 + 10 * FOUR_HOURS, None));
        let future = Marker {
            requested_at: Some(20_000),
            ..marker()
        };
        assert!(!reminder_due(&future, 10_000 + FOUR_HOURS, interval));
        let answered = Marker {
            acknowledged: true,
            ..requested
        };
        assert!(!reminder_due(&answered, 10_000 + 10 * FOUR_HOURS, interval));
    }

    #[test]
    fn a_decision_without_a_real_timestamp_is_announced_once_and_never_reminded_by_age() {
        let pending = BTreeSet::from(["approval-1".to_owned()]);
        let mut markers = BTreeMap::new();
        // `approvals.list` carries no timestamp and no journal event was seen: nothing is invented.
        reconcile_markers(
            &mut markers,
            &pending,
            false,
            &BTreeMap::new(),
            &BTreeSet::new(),
            1_000,
        );
        let unknown_age = markers.get("approval-1").unwrap();
        assert_eq!(unknown_age.requested_at, None);
        assert!(should_notify_new(unknown_age), "announced once");
        for now in [1_000, 1_000 + FOUR_HOURS, 1_000 + 100 * FOUR_HOURS] {
            assert!(!reminder_due(
                unknown_age,
                now,
                Some(DEFAULT_INTERVAL_MINUTES)
            ));
            assert!(
                reminders_due(&markers, &pending, Some(&BTreeSet::new()), now, Some(5)).is_empty()
            );
        }
        // A later real event timestamp is adopted, and only then can the age-based reminder fire.
        assert!(adopt_requested_time(&mut markers, "approval-1", 500));
        assert!(
            !adopt_requested_time(&mut markers, "approval-1", 900),
            "a known time is kept"
        );
        let due = reminders_due(
            &markers,
            &pending,
            Some(&BTreeSet::new()),
            500 + FOUR_HOURS,
            Some(240),
        );
        assert_eq!(due, ["approval-1"]);
    }

    #[test]
    fn real_event_timestamps_set_the_age_and_a_future_timestamp_is_not_real() {
        let pending = BTreeSet::from(["approval-1".to_owned(), "approval-2".to_owned()]);
        let requested = BTreeMap::from([
            ("approval-1".to_owned(), 400),
            ("approval-2".to_owned(), 5_000),
        ]);
        let mut markers = BTreeMap::new();
        reconcile_markers(
            &mut markers,
            &pending,
            true,
            &requested,
            &BTreeSet::new(),
            1_000,
        );
        assert_eq!(markers["approval-1"].requested_at, Some(400));
        assert_eq!(markers["approval-2"].requested_at, None, "in the future");
    }

    #[test]
    fn journal_timestamps_parse_in_the_sqlite_utc_format_and_rfc3339() {
        let now = 2_000_000_000;
        // SQLite CURRENT_TIMESTAMP, as the daemon's durable_events.created_at stores it.
        assert_eq!(
            parse_timestamp_at("2026-01-02 03:04:05", now),
            Some(1_767_323_045)
        );
        assert_eq!(
            parse_timestamp_at("2026-01-02T03:04:05Z", now),
            Some(1_767_323_045)
        );
        assert_eq!(
            parse_timestamp_at("2026-01-02T04:04:05+01:00", now),
            Some(1_767_323_045)
        );
        for bad in [
            "",
            "yesterday",
            "2026-01-02",
            "2026-13-02 03:04:05",
            "1767323045",
        ] {
            assert_eq!(parse_timestamp_at(bad, now), None, "{bad}");
        }
        assert_eq!(
            parse_timestamp_at("2026-01-02 03:04:05", 1_767_323_044),
            None,
            "future"
        );
    }

    #[test]
    fn decisions_waiting_on_a_dependency_are_excluded_from_reminders() {
        let pending = BTreeSet::from(["held".to_owned(), "free".to_owned()]);
        let markers =
            BTreeMap::from([("held".to_owned(), marker()), ("free".to_owned(), marker())]);
        let now = 1_000 + FOUR_HOURS;
        let rows = vec![
            ("held".to_owned(), Some("task-waiting".to_owned())),
            ("free".to_owned(), Some("task-running".to_owned())),
        ];
        let queue = serde_json::json!({"queued": [
            {"task_id": "task-waiting", "waiting_reason": "dependency", "waiting_on": "task-a"},
            {"task_id": "task-running", "waiting_reason": "global_cap"}
        ]});
        let waiting = dependency_waiting_tasks(&queue);
        assert_eq!(waiting, Some(BTreeSet::from(["task-waiting".to_owned()])));
        let held = held_approval_ids(&rows, waiting.as_ref());
        assert_eq!(held, Some(BTreeSet::from(["held".to_owned()])));

        assert_eq!(
            reminders_due(&markers, &pending, held.as_ref(), now, Some(240)),
            ["free"]
        );
        // Once the dependency is met the decision is reminded.
        let released = held_approval_ids(&rows, Some(&BTreeSet::new()));
        assert_eq!(
            reminders_due(&markers, &pending, released.as_ref(), now, Some(240)),
            ["free", "held"]
        );
        // An unknown hold state (no queue snapshot) pauses every reminder.
        assert_eq!(held_approval_ids(&rows, None), None);
        assert!(reminders_due(&markers, &pending, None, now, Some(240)).is_empty());
        assert_eq!(
            dependency_waiting_tasks(&serde_json::json!({"nope": []})),
            None
        );
    }

    #[test]
    fn acknowledge_and_defer_are_local_and_leave_the_decision_pending() {
        let pending = BTreeSet::from(["approval-1".to_owned(), "approval-2".to_owned()]);
        let answered = Marker {
            acknowledged: true,
            ..marker()
        };
        let mut markers = BTreeMap::from([
            ("approval-1".to_owned(), marker()),
            ("approval-2".to_owned(), answered),
        ]);
        let now = 1_000 + FOUR_HOURS;
        let interval = Some(DEFAULT_INTERVAL_MINUTES);
        let none_held = BTreeSet::new();
        assert_eq!(
            reminders_due(&markers, &pending, Some(&none_held), now, interval),
            ["approval-1"]
        );

        // Defer postpones: not due until the deferral passes, then due again.
        assert!(apply_notice_action(
            &mut markers,
            &pending,
            NoticeAction::Defer(60),
            now
        ));
        assert_eq!(markers["approval-1"].deferred_until, Some(now + 3_600));
        assert!(
            reminders_due(&markers, &pending, Some(&none_held), now + 3_599, interval).is_empty()
        );
        assert_eq!(
            reminders_due(&markers, &pending, Some(&none_held), now + 3_600, interval),
            ["approval-1"]
        );

        // Acknowledge silences until the decision is answered.
        assert!(apply_notice_action(
            &mut markers,
            &pending,
            NoticeAction::Acknowledge,
            now
        ));
        assert!(!apply_notice_action(
            &mut markers,
            &pending,
            NoticeAction::Acknowledge,
            now
        ));
        assert!(reminders_due(
            &markers,
            &pending,
            Some(&none_held),
            now + 100 * FOUR_HOURS,
            interval
        )
        .is_empty());

        // Neither action answers the decision: it is still pending, still counted, and no answer
        // (`acknowledged`) was recorded. An already answered decision is left untouched.
        assert_eq!(pending_count(Some(&pending), &markers), Some(1));
        assert!(!markers["approval-1"].acknowledged);
        assert!(!markers["approval-2"].silenced && markers["approval-2"].deferred_until.is_none());
    }

    #[test]
    fn notice_requests_are_validated_and_the_notifier_can_only_send_read_only_requests() {
        assert_eq!(
            parse_notice_request(serde_json::json!({"action": "acknowledge", "minutes": null})),
            Ok(NoticeAction::Acknowledge)
        );
        assert_eq!(
            parse_notice_request(serde_json::json!({"action": "defer", "minutes": 60})),
            Ok(NoticeAction::Defer(60))
        );
        for invalid in [
            serde_json::json!({"action": "defer", "minutes": 4}),
            serde_json::json!({"action": "defer", "minutes": 1441}),
            serde_json::json!({"action": "defer", "minutes": null}),
            serde_json::json!({"action": "acknowledge", "minutes": 60}),
            serde_json::json!({"action": "approve", "minutes": null}),
            serde_json::json!({"action": "acknowledge", "minutes": null, "approval_id": "a"}),
            serde_json::json!({"minutes": 60}),
        ] {
            assert!(parse_notice_request(invalid.clone()).is_err(), "{invalid}");
        }

        // No approval RPC can be built, so none can be sent: only reads are allowed.
        for read in ["events.subscribe", "approvals.list", "queue.snapshot"] {
            assert!(rpc_request(7, read, Value::Null).is_some(), "{read}");
        }
        for write in [
            "approvals.resolve",
            "review.request_approval",
            "review.request_changes",
            "delivery.request",
            "tasks.cancel",
            "tasks.archive",
            "tasks.discard",
        ] {
            assert!(
                rpc_request(7, write, serde_json::json!({"decision": "approve"})).is_none(),
                "{write}"
            );
        }
    }

    #[test]
    fn first_launch_baseline_is_silent_and_a_reconnect_announces_what_appeared_while_disconnected()
    {
        let no_acks = BTreeSet::new();
        let none = BTreeMap::new();
        let mut markers = BTreeMap::new();

        // First launch: decisions already pending are recorded as announced (no burst).
        let at_start = BTreeSet::from(["old-1".to_owned(), "old-2".to_owned()]);
        reconcile_markers(&mut markers, &at_start, true, &none, &no_acks, 1_000);
        assert!(markers.values().all(|marker| !should_notify_new(marker)));

        // Disconnected; "new-1" is requested meanwhile. The first snapshot after the reconnect is
        // not a baseline: only the decision not seen before is announced.
        let after_reconnect =
            BTreeSet::from(["old-1".to_owned(), "old-2".to_owned(), "new-1".to_owned()]);
        reconcile_markers(
            &mut markers,
            &after_reconnect,
            false,
            &none,
            &no_acks,
            2_000,
        );
        let announce: Vec<_> = after_reconnect
            .iter()
            .filter(|id| should_notify_new(&markers[*id]))
            .collect();
        assert_eq!(announce, ["new-1"]);

        // A decision answered while disconnected is dropped, not announced.
        let later = BTreeSet::from(["old-2".to_owned(), "new-1".to_owned()]);
        reconcile_markers(&mut markers, &later, false, &none, &no_acks, 3_000);
        assert!(!markers.contains_key("old-1"));
    }

    #[test]
    fn markers_from_before_these_fields_still_load_with_no_age_and_no_local_action() {
        let old = r#"{"first_observed_at":5,"last_notified_at":null,"last_reminded_at":null,"new_notification_attempted":true,"acknowledged":false}"#;
        let restored: Marker = serde_json::from_str(old).unwrap();
        assert_eq!(restored.requested_at, None);
        assert!(!restored.silenced && restored.deferred_until.is_none());
    }

    /// Writes a state file exactly as given, then loads it with the code the app runs at launch.
    fn load_written_state(state: Value) -> DurableState {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        create_private_file(&path).unwrap();
        fs::write(&path, state.to_string()).unwrap();
        let (loaded, error) = load_state(&path);
        assert_eq!(error, None);
        loaded
    }

    /// Parses a state file as `load_state` reads it, without the disk, so migration tests run on every platform.
    fn parse_written_state(state: Value) -> DurableState {
        serde_json::from_value(state).unwrap()
    }

    #[test]
    fn a_legacy_off_state_is_asked_and_its_fifteen_minute_interval_becomes_four_hours() {
        let mut legacy = parse_written_state(json!({
            "version": 1,
            "settings": {"enabled": false, "reminder_interval_minutes": 15},
            "markers": {},
            "enable_notice_owed": false
        }));
        migrate_legacy(&mut legacy, true);
        assert!(!legacy.settings.enabled);
        assert_eq!(legacy.onboarding_answered, Some(false));
        assert_eq!(legacy.settings.reminder_interval_minutes, Some(240));
    }

    #[test]
    fn a_legacy_fifteen_minute_interval_is_kept_where_the_default_migration_does_not_apply() {
        let mut legacy = parse_written_state(json!({
            "version": 1,
            "settings": {"enabled": false, "reminder_interval_minutes": 15},
            "markers": {},
            "enable_notice_owed": false
        }));
        migrate_legacy(&mut legacy, false);
        // The answer still migrates everywhere; only the interval default depends on the platform.
        assert_eq!(legacy.onboarding_answered, Some(false));
        assert_eq!(legacy.settings.reminder_interval_minutes, Some(15));
    }

    #[test]
    fn a_legacy_on_state_has_already_answered_the_question() {
        let legacy = load_written_state(json!({
            "version": 1,
            "settings": {"enabled": true, "reminder_interval_minutes": 240},
            "markers": {},
            "enable_notice_owed": false
        }));
        assert_eq!(legacy.onboarding_answered, Some(true));
    }

    #[test]
    fn a_legacy_state_keeps_any_other_chosen_interval() {
        let legacy = load_written_state(json!({
            "version": 1,
            "settings": {"enabled": false, "reminder_interval_minutes": 60},
            "markers": {},
            "enable_notice_owed": false
        }));
        assert_eq!(legacy.onboarding_answered, Some(false));
        assert_eq!(legacy.settings.reminder_interval_minutes, Some(60));
    }

    #[test]
    fn a_migrated_state_keeps_its_answer_and_its_interval() {
        for answered in [false, true] {
            let migrated = load_written_state(json!({
                "version": 1,
                "settings": {"enabled": false, "reminder_interval_minutes": 15},
                "markers": {},
                "enable_notice_owed": false,
                "onboarding_answered": answered
            }));
            assert_eq!(migrated.onboarding_answered, Some(answered));
            // Fifteen minutes is a valid interval to choose after the migration, so a migrated state keeps it.
            assert_eq!(migrated.settings.reminder_interval_minutes, Some(15));
        }
    }

    #[test]
    fn onboarding_is_owed_only_where_the_platform_asks_and_until_it_is_answered() {
        let mut state = DurableState::default();
        assert!(onboarding_owed(&state, true, true));
        assert!(!onboarding_owed(&state, false, true));
        state.onboarding_answered = Some(true);
        assert!(!onboarding_owed(&state, true, true));
        // A saved file that could not be read shows no step, even when its answer is not given.
        state.onboarding_answered = Some(false);
        assert!(!onboarding_owed(&state, true, false));
    }

    #[test]
    fn answering_the_first_run_question_keeps_the_saved_on_or_off_state() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let answer = parse_set_request(json!({
            "enabled": null,
            "answer_first_run": true,
            "request_permission": false
        }))
        .unwrap();
        // Off stays off, and the answer is saved. Answering again changes nothing.
        let mut off = DurableState::default();
        assert!(apply_settings(&path, &mut off, &answer).unwrap());
        assert!(!off.settings.enabled);
        assert!(!off.enable_notice_owed);
        assert_eq!(off.onboarding_answered, Some(true));
        assert!(!apply_settings(&path, &mut off, &answer).unwrap());
        let (saved, error) = load_state(&path);
        assert_eq!(error, None);
        assert!(!saved.settings.enabled);
        assert_eq!(saved.onboarding_answered, Some(true));
        // On stays on, and an enable notice that is owed stays owed. Only the answer changes.
        let mut on = DurableState::default();
        on.settings.enabled = true;
        on.enable_notice_owed = true;
        assert!(apply_settings(&path, &mut on, &answer).unwrap());
        assert!(on.settings.enabled);
        assert!(on.enable_notice_owed);
        assert_eq!(on.onboarding_answered, Some(true));
    }

    #[test]
    fn a_settings_load_failure_stays_visible_over_a_connection_error() {
        // Both show, the settings failure first, so a later runtime failure cannot hide it.
        let delivery = "Unable to deliver OS notification.";
        let both = shown_error(Some("settings"), Some(delivery));
        let expected = "settings Unable to deliver OS notification.";
        assert_eq!(both.as_deref(), Some(expected));
        // Either one alone shows as it is, and with no error at all none shows.
        let settings = shown_error(Some("settings"), None);
        assert_eq!(settings.as_deref(), Some("settings"));
        let connection = shown_error(None, Some("offline"));
        assert_eq!(connection.as_deref(), Some("offline"));
        assert_eq!(shown_error(None, None), None);
    }

    #[test]
    fn acknowledged_pending_decision_is_not_counted_notified_or_reminded() {
        let acknowledged = Marker {
            acknowledged: true,
            ..marker()
        };
        let pending = BTreeSet::from(["approval-1".to_owned()]);
        let markers = BTreeMap::from([("approval-1".to_owned(), acknowledged.clone())]);

        assert_eq!(pending_count(Some(&pending), &markers), Some(0));
        assert!(!should_notify_new(&acknowledged));
        assert!(!reminder_due(&acknowledged, 10_000, Some(15)));
    }

    #[test]
    fn buffered_ack_before_snapshot_marks_new_pending_id_ineligible() {
        let mut acknowledgement_ids = BTreeSet::new();
        assert!(insert_acknowledgement_id(
            &mut acknowledgement_ids,
            "approval-1"
        ));
        let pending = BTreeSet::from(["approval-1".to_owned()]);
        let new_ids = BTreeMap::from([("approval-1".to_owned(), 1_000)]);
        let mut markers = BTreeMap::new();

        let (changed, at_capacity) = reconcile_markers(
            &mut markers,
            &pending,
            false,
            &new_ids,
            &acknowledgement_ids,
            1_000,
        );

        let marker = markers.get("approval-1").unwrap();
        assert!(changed);
        assert!(!at_capacity);
        assert!(marker.acknowledged);
        assert!(!should_notify_new(marker));
        assert_eq!(pending_count(Some(&pending), &markers), Some(0));
    }

    #[test]
    fn private_state_save_load_preserves_restart_deduplication() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let persisted = Marker {
            last_notified_at: Some(1_000),
            new_notification_attempted: true,
            ..marker()
        };
        let mut state = DurableState::default();
        state.settings.enabled = true;
        state.markers.insert("approval-1".into(), persisted.clone());
        save_state(&path, &state).unwrap();

        let (restored, error) = load_state(&path);

        assert_eq!(error, None);
        assert_eq!(restored.settings, state.settings);
        assert_eq!(restored.markers.get("approval-1"), Some(&persisted));
        assert!(!should_notify_new(
            restored.markers.get("approval-1").unwrap()
        ));
    }

    #[test]
    fn marker_insertion_enforces_capacity_and_event_parser_rejects_invalid_ids() {
        let mut markers = BTreeMap::new();
        for index in 0..MAX_MARKERS {
            assert!(insert_marker_if_room(
                &mut markers,
                format!("approval-{index}"),
                marker()
            ));
        }
        assert_eq!(markers.len(), MAX_MARKERS);
        assert!(!insert_marker_if_room(
            &mut markers,
            "approval-over-capacity".into(),
            marker()
        ));
        assert_eq!(markers.len(), MAX_MARKERS);

        assert_eq!(
            approval_id(&serde_json::json!({"id": "approval-1"})),
            Some("approval-1".into())
        );
        assert!(approval_id(&serde_json::json!({"id": ""})).is_none());
        assert!(approval_id(&serde_json::json!({"id": "bad\u{0001}id"})).is_none());
        assert!(approval_id(&serde_json::json!({
            "id": "x".repeat(MAX_APPROVAL_ID_BYTES + 1)
        }))
        .is_none());
    }

    #[test]
    fn bounded_relay_overflow_invalidates_known_pending_state() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let overflowed = AtomicBool::new(false);
        enqueue_relay_event(
            &sender,
            &overflowed,
            RelayEvent::Message(serde_json::json!({})),
        );
        assert!(!overflowed.load(Ordering::Acquire));
        enqueue_relay_event(
            &sender,
            &overflowed,
            RelayEvent::Message(serde_json::json!({})),
        );
        assert!(overflowed.load(Ordering::Acquire));
        assert!(matches!(receiver.try_recv(), Ok(RelayEvent::Message(_))));

        let mut runtime = RuntimeState {
            pending_count: Some(1),
            pending_ids: BTreeSet::from(["approval-1".to_owned()]),
            ..RuntimeState::default()
        };
        invalidate_pending_state(&mut runtime);
        assert_eq!(runtime.pending_count, None);
        assert!(runtime.pending_ids.is_empty());
        assert!(!delivery_allowed(
            runtime.pending_count.is_some(),
            true,
            Permission::Granted
        ));
    }

    #[test]
    fn a_cancelled_prompt_releases_its_waiter_once() {
        let (waiter, answer) = mpsc::channel();
        let mut waiting = Some(waiter);
        assert!(cancel_waiting(&mut waiting));
        assert_eq!(answer.recv(), Ok(Ok(())));
        // Nothing waits any more, so a second cancel finds no prompt.
        assert!(!cancel_waiting(&mut waiting));
    }

    #[test]
    fn permission_change_bumps_the_refresh_generation_once() {
        let mut runtime = RuntimeState::default();
        let granted = take_permission_ticket(&mut runtime);
        assert!(apply_permission(&mut runtime, granted, Permission::Granted));
        assert_eq!(runtime.refresh_generation, 1);

        // The same permission again is no change, so outstanding snapshots stay valid.
        let repeat = take_permission_ticket(&mut runtime);
        assert!(apply_permission(&mut runtime, repeat, Permission::Granted));
        assert_eq!(runtime.refresh_generation, 1);

        // A read that began before the last answer is discarded and bumps nothing.
        let stale = take_permission_ticket(&mut runtime);
        let denied = take_permission_ticket(&mut runtime);
        assert!(apply_permission(&mut runtime, denied, Permission::Denied));
        assert!(!apply_permission(&mut runtime, stale, Permission::Granted));
        assert_eq!(runtime.permission, Permission::Denied);
        assert_eq!(runtime.refresh_generation, 2);
    }

    #[test]
    fn enable_notice_at_the_marker_cap_counts_marked_decisions_without_waiting() {
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        durable.enable_notice_owed = true;
        let mut pending = BTreeSet::new();
        for index in 0..MAX_MARKERS {
            let id = format!("approval-{index}");
            durable.markers.insert(id.clone(), marker());
            pending.insert(id);
        }
        pending.insert("approval-overflow".to_owned());
        let counted = notice_decisions(&durable, &pending, true, Permission::Granted);
        assert_eq!(counted.len(), MAX_MARKERS);
        assert!(!counted.contains(&"approval-overflow".to_owned()));
    }

    #[test]
    fn enable_notice_waits_for_markers_while_the_map_has_room() {
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        durable.enable_notice_owed = true;
        durable.markers.insert("approval-0".into(), marker());
        let pending = BTreeSet::from(["approval-0".to_owned(), "approval-1".to_owned()]);
        assert!(notice_decisions(&durable, &pending, true, Permission::Granted).is_empty());
        assert!(!enable_notice_settled(
            &durable,
            Some(2),
            true,
            Permission::Granted
        ));
    }

    #[test]
    fn enable_notice_at_the_marker_cap_settles_when_nothing_is_countable() {
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        durable.enable_notice_owed = true;
        let mut pending = BTreeSet::new();
        for index in 0..MAX_MARKERS {
            let id = format!("approval-{index}");
            durable.markers.insert(
                id.clone(),
                Marker {
                    acknowledged: true,
                    ..marker()
                },
            );
            pending.insert(id);
        }
        pending.insert("approval-overflow".to_owned());
        let decisions = notice_decisions(&durable, &pending, true, Permission::Granted);
        assert!(decisions.is_empty());
        assert!(enable_notice_settled(
            &durable,
            Some(1),
            decisions.is_empty(),
            Permission::Granted
        ));
        assert!(!enable_notice_settled(
            &durable,
            None,
            decisions.is_empty(),
            Permission::Granted
        ));
        assert!(!enable_notice_settled(
            &durable,
            Some(1),
            decisions.is_empty(),
            Permission::Denied
        ));
    }

    #[test]
    fn unavailable_status_preserves_native_command_failure_contract() {
        let status = unavailable_status("service initialization failed");
        let serialized = serde_json::to_value(&status).unwrap();

        assert_eq!(serialized["enabled"], false);
        assert_eq!(serialized["onboarding"], false);
        assert_eq!(serialized["permission"], "unavailable");
        assert!(serialized["pending_count"].is_null());
        assert!(serialized["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()));
    }

    #[test]
    fn only_canonical_acknowledgement_kinds_are_accepted() {
        for kind in [
            "review.changes_requested",
            "approval.approved",
            "approval.rejected",
            "approval.superseded",
        ] {
            assert!(is_acknowledgement_event(kind), "{kind}");
        }
        for lookalike in [
            "approved",
            "task.approved",
            "approval.approved_extra",
            "approval.rejected.v2",
            "review.not_changes_requested",
        ] {
            assert!(!is_acknowledgement_event(lookalike), "{lookalike}");
        }
    }
    #[test]
    fn tray_indicator_pixels_distinguish_zero_pending_and_unknown() {
        let base = tauri::image::Image::new_owned(vec![0; 8 * 8 * 4], 8, 8);
        let clear = tray_indicator_icon(&base, Some(0)).unwrap();
        let pending = tray_indicator_icon(&base, Some(2)).unwrap();
        let unknown = tray_indicator_icon(&base, None).unwrap();
        assert_eq!(clear.rgba(), base.rgba());
        assert_ne!(pending.rgba(), clear.rgba());
        assert_ne!(unknown.rgba(), clear.rgba());
        assert_ne!(pending.rgba(), unknown.rgba());
    }

    #[test]
    fn permission_from_authorization_maps_every_system_state() {
        assert_eq!(permission_from_authorization(0), Some(Permission::Prompt));
        assert_eq!(permission_from_authorization(1), Some(Permission::Denied));
        for authorized in [2, 3, 4] {
            assert_eq!(
                permission_from_authorization(authorized),
                Some(Permission::Granted)
            );
        }
        assert_eq!(permission_from_authorization(5), None);
        assert_eq!(permission_from_authorization(-1), None);
    }

    #[test]
    fn enabling_owes_one_notice_that_covers_every_unanswered_decision() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let mut state = DurableState::default();
        // One decision was announced before notifications were turned off, and one arrived while they were off.
        state.markers.insert(
            "announced".into(),
            Marker {
                new_notification_attempted: true,
                ..marker()
            },
        );
        state.markers.insert("unseen".into(), marker());
        // Answered, but still listed as pending before the next snapshot: it is not counted.
        state.markers.insert(
            "answered".into(),
            Marker {
                acknowledged: true,
                ..marker()
            },
        );
        let pending = BTreeSet::from([
            "announced".to_owned(),
            "unseen".to_owned(),
            "answered".to_owned(),
        ]);
        let enable = serde_json::json!({
            "enabled": true,
            "reminder_interval_minutes": 240,
            "request_permission": true
        });
        update_settings(&path, &mut state, enable).unwrap();
        assert!(state.enable_notice_owed);

        let decisions = notice_decisions(&state, &pending, true, Permission::Granted);
        assert_eq!(decisions, ["announced".to_owned(), "unseen".to_owned()]);
        record_announced(&mut state, &decisions, 1_000, true);
        assert!(!state.enable_notice_owed);
        assert_eq!(state.markers["unseen"].last_notified_at, Some(1_000));
        assert!(notice_decisions(&state, &pending, true, Permission::Granted).is_empty());
    }

    #[test]
    fn an_owed_notice_waits_for_known_state_and_permission_and_is_dropped_when_turned_off() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let mut state = DurableState::default();
        state.markers.insert("pending".into(), marker());
        let pending = BTreeSet::from(["pending".to_owned()]);
        let enable = serde_json::json!({
            "enabled": true,
            "reminder_interval_minutes": 240,
            "request_permission": true
        });
        update_settings(&path, &mut state, enable).unwrap();

        // Before the first snapshot, or while the system has not allowed notifications, the notice waits.
        assert!(notice_decisions(&state, &pending, false, Permission::Granted).is_empty());
        assert!(notice_decisions(&state, &pending, true, Permission::Prompt).is_empty());
        assert!(state.enable_notice_owed);

        let disable = serde_json::json!({
            "enabled": false,
            "reminder_interval_minutes": 240,
            "request_permission": false
        });
        update_settings(&path, &mut state, disable).unwrap();
        assert!(!state.enable_notice_owed);
        assert!(notice_decisions(&state, &pending, true, Permission::Granted).is_empty());
    }

    #[test]
    fn reminders_wait_for_an_owed_enable_notice() {
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        // One decision was announced earlier and is overdue; another arrived while notifications were off.
        durable.markers.insert(
            "announced".into(),
            Marker {
                new_notification_attempted: true,
                ..marker()
            },
        );
        durable.markers.insert("unseen".into(), marker());
        let pending = BTreeSet::from(["announced".to_owned(), "unseen".to_owned()]);
        let held = BTreeSet::new();
        let overdue = 1_000 + FOUR_HOURS;
        durable.enable_notice_owed = true;
        assert!(due_reminders(&durable, &pending, Some(&held), overdue).is_empty());

        // The enable notice counts both decisions and restarts their intervals, so nothing is due right after it.
        let counted = notice_decisions(&durable, &pending, true, Permission::Granted);
        record_announced(&mut durable, &counted, overdue, true);
        assert!(due_reminders(&durable, &pending, Some(&held), overdue).is_empty());
        assert_eq!(
            due_reminders(&durable, &pending, Some(&held), overdue + FOUR_HOURS),
            ["announced".to_owned(), "unseen".to_owned()]
        );
    }

    #[test]
    fn a_notice_that_could_not_be_sent_stays_owed_for_the_next_snapshot() {
        let pending = BTreeSet::from(["decision".to_owned()]);
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        durable.enable_notice_owed = true;
        durable.markers.insert("decision".into(), marker());
        let owed = notice_decisions(&durable, &pending, true, Permission::Granted);
        assert_eq!(owed, ["decision".to_owned()]);
        // The send failed, so nothing is marked: the next snapshot still owes the same notice.
        assert_eq!(
            notice_decisions(&durable, &pending, true, Permission::Granted),
            owed
        );
        // The send succeeded on a later attempt, and only then is the notice settled.
        record_announced(&mut durable, &owed, 1_000, true);
        assert!(!durable.enable_notice_owed);
        assert!(notice_decisions(&durable, &pending, true, Permission::Granted).is_empty());
    }

    #[test]
    fn a_permission_read_that_began_before_an_answer_cannot_overwrite_it() {
        let mut runtime = RuntimeState::default();
        let read = take_permission_ticket(&mut runtime);
        let answer = take_permission_ticket(&mut runtime);
        assert!(apply_permission(&mut runtime, answer, Permission::Granted));
        assert!(!apply_permission(&mut runtime, read, Permission::Prompt));
        assert_eq!(runtime.permission, Permission::Granted);
    }

    #[test]
    fn a_send_made_for_an_earlier_enable_does_not_settle_a_newer_one() {
        let pending = BTreeSet::from(["decision".to_owned()]);
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        durable.enable_notice_owed = true;
        durable.markers.insert("decision".into(), marker());
        let sent = notice_decisions(&durable, &pending, true, Permission::Granted);
        // A newer enable was made while the send was in flight, so it owes its own notice. The
        // obligation this send was made for is not cleared.
        record_announced(&mut durable, &sent, 1_000, false);
        assert!(durable.enable_notice_owed);
        assert_eq!(durable.markers["decision"].last_notified_at, Some(1_000));
    }

    #[test]
    fn an_enable_notice_waits_until_every_counted_decision_has_a_marker() {
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        durable.enable_notice_owed = true;
        durable.markers.insert("tracked".into(), marker());
        let pending = BTreeSet::from(["tracked".to_owned(), "untracked".to_owned()]);
        // Without a marker a decision has no slot, so the notice waits rather than count it.
        assert!(notice_decisions(&durable, &pending, true, Permission::Granted).is_empty());
        durable.markers.insert("untracked".into(), marker());
        assert_eq!(
            notice_decisions(&durable, &pending, true, Permission::Granted),
            ["tracked".to_owned(), "untracked".to_owned()]
        );
    }

    #[test]
    fn an_enable_notice_with_nothing_unanswered_settles_and_stays_settled_after_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        let mut durable = DurableState::default();
        durable.settings.enabled = true;
        durable.enable_notice_owed = true;
        // An unknown pending state, or a permission that does not allow a notice, never settles it.
        assert!(!enable_notice_settled(
            &durable,
            None,
            false,
            Permission::Granted
        ));
        assert!(!enable_notice_settled(
            &durable,
            Some(0),
            false,
            Permission::Prompt
        ));
        assert!(enable_notice_settled(
            &durable,
            Some(0),
            false,
            Permission::Granted
        ));
        // A later launch loads the settled state, so decisions that arrive then are not an enable count.
        durable.enable_notice_owed = false;
        save_state(&path, &durable).unwrap();
        let (loaded, error) = load_state(&path);
        assert!(error.is_none());
        assert!(!loaded.enable_notice_owed);
    }

    #[test]
    fn a_configured_interval_sets_each_reminder_and_a_change_applies_to_the_next_one() {
        let requested: u64 = 10_000;
        let mut durable = DurableState::default();
        durable.settings.reminder_interval_minutes = Some(30);
        durable.markers.insert(
            "approval-1".to_owned(),
            Marker {
                requested_at: Some(requested),
                new_notification_attempted: true,
                ..marker()
            },
        );
        let pending = BTreeSet::from(["approval-1".to_owned()]);
        let none_held = BTreeSet::new();
        let due = |durable: &DurableState, now: u64| {
            due_reminders(durable, &pending, Some(&none_held), now)
        };
        // The first reminder comes one configured interval after the request, and not before.
        assert!(due(&durable, requested + 30 * 60 - 1).is_empty());
        assert_eq!(due(&durable, requested + 30 * 60), ["approval-1"]);
        // Each later reminder comes one configured interval after the last.
        let reminded_at = requested + 30 * 60;
        let reminded = durable.markers.get_mut("approval-1").unwrap();
        reminded.last_reminded_at = Some(reminded_at);
        assert!(due(&durable, reminded_at + 30 * 60 - 1).is_empty());
        assert_eq!(due(&durable, reminded_at + 30 * 60), ["approval-1"]);
        // A changed interval applies from the next reminder. Reminders off means none at all.
        durable.settings.reminder_interval_minutes = Some(60);
        assert!(due(&durable, reminded_at + 30 * 60).is_empty());
        assert_eq!(due(&durable, reminded_at + 60 * 60), ["approval-1"]);
        durable.settings.reminder_interval_minutes = None;
        assert!(due(&durable, reminded_at + 100 * 60 * 60).is_empty());
    }

    #[test]
    fn a_decision_that_is_decided_leaves_the_pending_list_and_is_never_reminded() {
        let requested = BTreeMap::from([
            ("approval-1".to_owned(), 400),
            ("approval-2".to_owned(), 400),
        ]);
        let both = BTreeSet::from(["approval-1".to_owned(), "approval-2".to_owned()]);
        let mut markers = BTreeMap::new();
        reconcile_markers(
            &mut markers,
            &both,
            true,
            &requested,
            &BTreeSet::new(),
            1_000,
        );
        // approval-1 is answered, so the next pending list no longer has it.
        let still_pending = BTreeSet::from(["approval-2".to_owned()]);
        reconcile_markers(
            &mut markers,
            &still_pending,
            false,
            &requested,
            &BTreeSet::new(),
            1_000,
        );
        let durable = DurableState {
            markers,
            ..DurableState::default()
        };
        assert_eq!(
            due_reminders(
                &durable,
                &still_pending,
                Some(&BTreeSet::new()),
                400 + FOUR_HOURS
            ),
            ["approval-2"]
        );
    }

    #[test]
    fn only_an_answer_received_after_the_pending_list_reply_is_kept_for_reconciliation() {
        let start = Instant::now();
        let mut unread = Outstanding {
            approvals_id: 2,
            queue_id: Some(3),
            deadline: start + Outstanding::RESPONSE_TIMEOUT,
            rows: None,
            waiting_tasks: None,
        };
        assert!(!answer_must_be_kept(None, "approval.approved"));
        assert!(!answer_must_be_kept(None, "review.changes_requested"));
        assert!(!answer_must_be_kept(Some(&unread), "approval.approved"));
        assert!(!answer_must_be_kept(Some(&unread), "approval.rejected"));
        assert!(!answer_must_be_kept(Some(&unread), "approval.superseded"));
        // `review.changes_requested` leaves the approval `Requested` so `approvals.list` still
        // includes it; keeping it before the list reply preserves suppression on reconciliation.
        assert!(answer_must_be_kept(Some(&unread), "review.changes_requested"));

        // A replay lasting longer than 10 seconds refreshes the deadline on each event before
        // `approvals.list` arrives, while a stall past the refreshed deadline still times out.
        let after_six = start + Duration::from_secs(6);
        unread.refresh_deadline_for_replay(after_six);
        let after_twelve = start + Duration::from_secs(12);
        assert!(after_twelve < unread.deadline);
        unread.refresh_deadline_for_replay(after_twelve);
        assert!(start + Duration::from_secs(21) < unread.deadline);
        assert!(start + Duration::from_secs(23) >= unread.deadline);

        let mut read = Outstanding {
            rows: Some(Vec::new()),
            ..unread
        };
        let before_refresh = read.deadline;
        read.refresh_deadline_for_replay(start + Duration::from_secs(30));
        assert_eq!(read.deadline, before_refresh);
        assert!(answer_must_be_kept(Some(&read), "approval.approved"));
        assert!(answer_must_be_kept(Some(&read), "review.changes_requested"));
    }

    #[test]
    fn subscribe_params_from_zero_is_empty() {
        assert_eq!(subscribe_params(0, None), serde_json::json!({}));
        assert_eq!(subscribe_params(0, Some("e1")), serde_json::json!({}));
    }

    #[test]
    fn subscribe_params_carries_after_sequence_and_epoch() {
        assert_eq!(
            subscribe_params(5, Some("e1")),
            serde_json::json!({ "after_sequence": 5, "epoch": "e1" })
        );
        assert_eq!(
            subscribe_params(5, None),
            serde_json::json!({ "after_sequence": 5 })
        );
    }

    #[test]
    fn advance_cursor_moves_only_on_contiguous_sequence() {
        let mut cursor = 0;
        assert_eq!(advance_cursor(&mut cursor, 1), Ok(()));
        assert_eq!(cursor, 1);
        assert_eq!(advance_cursor(&mut cursor, 2), Ok(()));
        assert_eq!(cursor, 2);
        // A gap leaves the cursor untouched.
        assert_eq!(advance_cursor(&mut cursor, 4), Err(()));
        assert_eq!(cursor, 2);
        // A duplicate also leaves it untouched.
        assert_eq!(advance_cursor(&mut cursor, 2), Err(()));
        assert_eq!(cursor, 2);
    }

    #[test]
    fn advance_cursor_applies_even_without_an_approval_id() {
        // Non-approval events still advance the cursor in the drain loop.
        let mut cursor = 3;
        assert_eq!(advance_cursor(&mut cursor, 4), Ok(()));
        assert_eq!(cursor, 4);
    }

    #[test]
    fn epoch_reset_needed_only_on_changed_stored_epoch() {
        assert!(!epoch_reset_needed(None, Some("e1")));
        assert!(!epoch_reset_needed(Some("e1"), Some("e1")));
        assert!(!epoch_reset_needed(None, None));
        assert!(epoch_reset_needed(Some("e1"), Some("e2")));
        assert!(epoch_reset_needed(Some("e1"), None));
    }

    #[test]
    fn is_cursor_reset_error_matches_replay_gap_and_epoch_mismatch() {
        assert!(is_cursor_reset_error(&serde_json::json!({ "error": { "code": -32017 } })));
        assert!(is_cursor_reset_error(&serde_json::json!({ "error": { "code": -32018 } })));
        assert!(!is_cursor_reset_error(&serde_json::json!({ "error": { "code": -32603 } })));
        assert!(!is_cursor_reset_error(&serde_json::json!({ "error": { "code": -32600 } })));
        assert!(!is_cursor_reset_error(&serde_json::json!({ "result": {} })));
        assert!(!is_cursor_reset_error(&serde_json::json!({})));
    }

    #[test]
    fn welcome_has_capability_inspects_the_capabilities_array() {
        let with_queue = serde_json::json!({ "capabilities": ["events", "approvals", "queue"] });
        let without_queue = serde_json::json!({ "capabilities": ["events", "approvals"] });
        let no_caps = serde_json::json!({});
        assert!(welcome_has_capability(&with_queue, "queue"));
        assert!(welcome_has_capability(&with_queue, "events"));
        assert!(!welcome_has_capability(&without_queue, "queue"));
        assert!(!welcome_has_capability(&no_caps, "queue"));
    }

    #[test]
    fn try_start_permission_refresh_coalesces_and_releases_after_slow_work() {
        // AC6: the single-flight helper returns immediately even when work blocks for 2 seconds,
        // and a second back-to-back call is coalesced. The flag is released after work completes.
        let flag = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let started_clone = Arc::clone(&started);
        let second_started = Arc::new(AtomicBool::new(false));
        let second_started_clone = Arc::clone(&second_started);
        let start = Instant::now();
        assert!(
            try_start_permission_refresh(Arc::clone(&flag), move || {
                started_clone.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_secs(2));
            }),
            "first call must win the claim"
        );
        // Drain-tick-equivalent: call returns well under 100 ms even with 2 s of blocked work.
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "first call returned in {:?}",
            start.elapsed()
        );
        // Flag is set while background work runs.
        assert!(
            flag.load(Ordering::Acquire),
            "flag still set while background work runs"
        );
        // Second call coalesces: returns false and its closure never runs.
        assert!(
            !try_start_permission_refresh(Arc::clone(&flag), move || {
                second_started_clone.store(true, Ordering::Release);
            }),
            "second call must be coalesced"
        );
        assert!(
            !second_started.load(Ordering::Acquire),
            "coalesced call did not run its work"
        );
        std::thread::sleep(Duration::from_secs(3));
        assert!(
            !flag.load(Ordering::Acquire),
            "flag released after background work finished"
        );
    }

    /// Releases every injected permission query, so one test's closure cannot outlive it.
    struct QueryOverrideGuard;

    impl Drop for QueryOverrideGuard {
        fn drop(&mut self) {
            *PERMISSION_QUERY_OVERRIDE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    fn install_permission_query(
        query: impl Fn() -> Option<Permission> + Send + Sync + 'static,
    ) -> QueryOverrideGuard {
        *PERMISSION_QUERY_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(query));
        QueryOverrideGuard
    }

    #[test]
    fn a_slow_injected_permission_query_never_blocks_the_drain_tick() {
        // AC6: the drain tick starts a permission refresh and returns at once, even when the OS
        // query it injects sleeps 2 s. A second tick while the thread runs is coalesced, and the
        // single-flight flag is released once the thread finishes.
        let finished = Arc::new(AtomicBool::new(false));
        let finished_clone = Arc::clone(&finished);
        let _override = install_permission_query(move || {
            std::thread::sleep(Duration::from_secs(2));
            finished_clone.store(true, Ordering::Release);
            Some(Permission::Granted)
        });
        let flag = Arc::new(AtomicBool::new(false));
        // Exactly what the drain loop does on a startup or 30 s reminder tick.
        let start = Instant::now();
        let first = try_start_permission_refresh(Arc::clone(&flag), move || {
            let _ = query_permission();
        });
        let elapsed = start.elapsed();
        assert!(first, "first tick must win the claim");
        assert!(
            elapsed < Duration::from_millis(100),
            "drain tick took {elapsed:?} with a 2 s query"
        );
        assert!(
            !try_start_permission_refresh(Arc::clone(&flag), move || {
                let _ = query_permission();
            }),
            "second tick while the thread runs must be coalesced"
        );
        assert!(
            flag.load(Ordering::Acquire),
            "flag stays set while the query runs"
        );
        // Wait for the background thread, bounded so a stuck query fails instead of hanging.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(finished.load(Ordering::Acquire), "injected query never ran");
        let deadline = Instant::now() + Duration::from_secs(10);
        while flag.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !flag.load(Ordering::Acquire),
            "flag released after the query finished"
        );
    }
}
