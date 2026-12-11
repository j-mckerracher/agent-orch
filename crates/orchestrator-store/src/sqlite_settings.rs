//! The orchestrator's settings (DPES-1105 phase 2c migration 0039, phase 3 migration 0041).
//!
//! One row holds the three machine load limits, the supervision intervals, the wake limits
//! and the monitoring mode. The database keeps that row single and each column in range, and
//! [`SqliteStore::update_orchestrator_settings`] checks the same ranges first, so a bad value
//! is a typed error and never a raw constraint message. A load limit of 100 turns that
//! meter's check off. The rule `minimum interval <= base interval` lives only in
//! [`IntervalPolicy::new`], because `ALTER TABLE` cannot add a table-level CHECK.
//!
//! The wake cursor shares the row but is not a setting: it has its own functions in
//! `sqlite_wake.rs`, and no write here names its column.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::time::Duration;

use orchestrator_core::battery::LowBatteryThreshold;
use orchestrator_core::contract::{
    CloudOverflowConsent, ModelSelection, CLOUD_MODELS, CLOUD_THINKING_LEVELS,
};
use orchestrator_core::interval::{IntervalPolicy, IntervalPolicyError};
use orchestrator_core::load_gate::{LoadLimits, LoadMeter};
use orchestrator_core::orchestrator_action::UnattendedTaskPolicy;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::policy_layers::PolicyDefaults;
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_core::question::QuestionStance;
use orchestrator_core::retention::RetentionSettings;
use orchestrator_core::rules::{validate_rules, RulesError};
use orchestrator_core::scheduler::SchedulerLimits;
use orchestrator_core::supervision::{MonitoringMode, WakeLimits};
use serde_json::{json, Value};
use sqlx::{Row, SqliteConnection};

use crate::sqlite_conversations::corrupt;
use crate::sqlite_process_audit::{append_process_audit_in, user_row, SETTINGS_CHANGED};
use crate::{SqliteStore, StoreError};

/// The settings row. Later phases add fields at the end; none are removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrchestratorSettings {
    pub load: LoadLimits,
    pub supervision: SupervisionSettings,
    pub wake_limits: WakeLimits,
    /// Read and written only through `monitoring.*`.
    pub mode: MonitoringMode,
    /// Phase 4b: chat may propose a task that ends in a pull request. Off by default.
    pub chat_pr_delivery: bool,
    pub cloud_first: bool,
    /// DPES-1296: the daemon-wide switch for cloud overflow. On by default; off stops new placements, and in-flight runs finish.
    pub cloud_overflow_enabled: bool,
    /// DPES-1296: how long a machine hold lasts before a held task overflows to the cloud. Never below 30.
    pub cloud_overflow_after_seconds: u32,
    /// Phase 6b: the read-only task tools for the orchestrator chat. On by default for every install
    /// (migration 0077); the user can turn it off in Settings.
    pub mcp: McpSettings,
    /// Migration 0055: the directory a task runs in when it is not clear which project it
    /// belongs to. The daemon validates the path before it is stored. `None` means none is set.
    pub home_directory: Option<String>,
    pub dispatch_defaults: DispatchDefaults,
    /// Migration 0090 (DPES-692): the machine-wide task policy, the bottom layer under a
    /// project's row and a task's own choice. Set through `settings.set` only.
    pub policy_defaults: PolicyDefaults,
    /// Migration 0066 (DPES-1108 phase 5): the orchestrator runs autonomous-class actions on its
    /// own. On by default; off makes every action a card for the user again.
    pub autonomous_actions: bool,
    /// Migration 0085: global user rules injected into every orchestrator turn.
    pub orchestrator_rules: Option<String>,
    /// Migration 0087 (DPES-1220): how long each kind of record is kept. The defaults when unset.
    pub retention: RetentionSettings,
    /// Migration 0101: a standing grant may run a pull-request task without a user click. Off by default.
    pub unattended_pr_tasks: bool,
    /// Migration 0101: a standing grant may run a Full-permission task without a user click. Off by default.
    pub unattended_full_permission: bool,
    /// Migration 0101: the level a task takes when its request names none. Never Extended.
    pub default_task_permission: PermissionLevel,
    /// Migration 0101: the most workers running at once, across all projects and per project.
    pub worker_limits: WorkerLimits,
    /// Migration 0101: a local task on a pull-request project opens its pull request when it succeeds.
    pub auto_create_pull_requests: bool,
    /// Migration 0105 (DPES-1220): stops all orchestrators from assigning work to agents when true.
    pub work_paused: bool,
    /// Migration 0107: how orchestrators handle worker questions (from always deciding and
    /// logging to always asking the user).
    pub question_stance: QuestionStance,
    /// Migration 0111: the most resumes in a row one failing check may cause before the watch asks.
    pub pr_resume_max_per_check: u32,
    /// Migration 0111: the most resumes a pull request may cause in all before the watch asks.
    pub pr_resume_max_per_pr: u32,
    /// Migration 0126 (DPES-1273): dispatch pauses while the battery is below this percent on battery power. `None` is off.
    pub low_battery_threshold: Option<LowBatteryThreshold>,
}

/// The most workers running at once, machine-wide and per project (migration 0101). Each is 1 to 64.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerLimits {
    pub max_concurrent_workers: u32,
    pub max_workers_per_project: u32,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            max_concurrent_workers: 10,
            max_workers_per_project: 10,
        }
    }
}

impl WorkerLimits {
    /// The scheduler's limits for this pair. The store keeps each value from 1 to 64, so only a damaged
    /// row fails here.
    pub fn scheduler_limits(&self) -> Result<SchedulerLimits, StoreError> {
        SchedulerLimits::new(
            Some(self.max_concurrent_workers as usize),
            Some(self.max_workers_per_project as usize),
        )
        .map_err(|_| damaged())
    }
}

/// Defaults for new tasks and conversations. Provider keys are canonical agent adapter ids.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchDefaults {
    /// The implementation primary: its provider, with the model and effort saved in `providers`.
    pub default_agent: Option<String>,
    pub providers: BTreeMap<String, ModelSelection>,
    /// Runs implementation tasks while the primary provider is out of usage (DPES-1106). Left out while unset,
    /// so a document without role choices is written and read as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation_backup: Option<AgentChoice>,
    /// Scout tasks. A missing primary means the implementation primary.
    #[serde(default, skip_serializing_if = "RoleChoices::is_empty")]
    pub scout: RoleChoices,
    /// Workstream conversations. A missing primary means the Global default.
    #[serde(default, skip_serializing_if = "RoleChoices::is_empty")]
    pub sub_orchestrator: RoleChoices,
    /// Cloud agent default model and effort. Left out while unset so older records and wire
    /// payloads stay unchanged; absent fields fall back to the cloud protocol defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<ModelSelection>,
}

/// A provider with the model and effort a role runs it with. An empty selection is the
/// provider's own default.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentChoice {
    pub agent: String,
    #[serde(default)]
    pub selection: ModelSelection,
}

/// The primary provider of a role and its backup. The backup runs while the primary's provider
/// reports that it is out of usage.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoleChoices {
    pub primary: Option<AgentChoice>,
    pub backup: Option<AgentChoice>,
}

impl RoleChoices {
    fn is_empty(&self) -> bool {
        self.primary.is_none() && self.backup.is_none()
    }
}

const INVALID_DEFAULTS: &str = "dispatch defaults contain an invalid agent or selection";
const BACKUP_SAME_PROVIDER: &str = "a backup must use a different provider from its primary";

fn valid_agent_id(agent: &str) -> bool {
    !agent.is_empty()
        && agent.len() <= 64
        && agent.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
}

impl AgentChoice {
    fn is_valid(&self) -> bool {
        let unset = self.selection.model.is_none() && self.selection.effort.is_none();
        valid_agent_id(&self.agent) && (unset || self.selection.validate().is_ok())
    }
}

impl DispatchDefaults {
    /// Effective cloud model and effort, falling back to the cloud protocol defaults when unset.
    pub fn cloud_defaults(&self) -> (String, String) {
        let standing = CloudOverflowConsent::standing();
        let model = self
            .cloud
            .as_ref()
            .and_then(|selection| selection.model.as_deref())
            .filter(|model| CLOUD_MODELS.contains(model))
            .unwrap_or(standing.model.as_str())
            .to_owned();
        let effort = self
            .cloud
            .as_ref()
            .and_then(|selection| selection.effort.as_deref())
            .filter(|effort| CLOUD_THINKING_LEVELS.contains(effort))
            .unwrap_or(standing.thinking.as_str())
            .to_owned();
        (model, effort)
    }

    /// `default_agent` with the selection saved for it.
    fn implementation_primary(&self) -> Option<AgentChoice> {
        self.default_agent.as_ref().map(|agent| AgentChoice {
            agent: agent.clone(),
            selection: self.providers.get(agent).cloned().unwrap_or_default(),
        })
    }

    pub fn validate(&self) -> Result<(), StoreError> {
        if self
            .default_agent
            .as_deref()
            .is_some_and(|agent| !valid_agent_id(agent))
            || self.providers.len() > 16
            || self
                .providers
                .iter()
                .any(|(agent, selection)| !valid_agent_id(agent) || selection.validate().is_err())
        {
            return Err(invalid_input(INVALID_DEFAULTS));
        }
        let choices = [
            self.implementation_backup.as_ref(),
            self.scout.primary.as_ref(),
            self.scout.backup.as_ref(),
            self.sub_orchestrator.primary.as_ref(),
            self.sub_orchestrator.backup.as_ref(),
        ];
        if choices
            .into_iter()
            .flatten()
            .any(|choice| !choice.is_valid())
        {
            return Err(invalid_input(INVALID_DEFAULTS));
        }
        let implementation = self.implementation_primary();
        let scout = self.scout.primary.as_ref().or(implementation.as_ref());
        // A sub-orchestrator with no primary runs the Global default, which the store cannot see. The
        // settings path checks that backup against the Global default instead.
        let pairs = [
            (self.implementation_backup.as_ref(), implementation.as_ref()),
            (self.scout.backup.as_ref(), scout),
            (
                self.sub_orchestrator.backup.as_ref(),
                self.sub_orchestrator.primary.as_ref(),
            ),
        ];
        // Limits are kept per provider, so a backup on its primary's provider could never run.
        if pairs.into_iter().any(|(backup, primary)| {
            matches!((backup, primary), (Some(backup), Some(primary)) if backup.agent == primary.agent)
        }) {
            return Err(invalid_input(BACKUP_SAME_PROVIDER));
        }
        if let Some(cloud) = &self.cloud {
            if cloud
                .model
                .as_deref()
                .is_some_and(|model| !CLOUD_MODELS.contains(&model))
                || cloud
                    .effort
                    .as_deref()
                    .is_some_and(|effort| !CLOUD_THINKING_LEVELS.contains(&effort))
            {
                return Err(invalid_input(INVALID_DEFAULTS));
            }
        }
        Ok(())
    }

    /// Read-time normalization of legacy persisted `DispatchDefaults` to the bundled `omp` agent
    /// with `provider/model` selectors. Returns `(normalized, needs_model_reselect)`.
    pub fn normalized_for_omp(&self) -> (Self, bool) {
        use orchestrator_core::agent_migration::{
            normalize_agent_id, normalize_model_selection, OMP_AGENT_ID,
        };
        let mut needs_reselect = false;
        let default_agent = self.default_agent.as_deref().map(normalize_agent_id);
        let mut providers = BTreeMap::new();
        if let Some(omp_sel) = self.providers.get(OMP_AGENT_ID) {
            providers.insert(OMP_AGENT_ID.to_owned(), omp_sel.clone());
        } else if let Some(preferred_legacy) = self.default_agent.as_deref() {
            if let Some(sel) = self.providers.get(preferred_legacy) {
                let (norm, reselect) = normalize_model_selection(preferred_legacy, sel);
                needs_reselect |= reselect;
                providers.insert(OMP_AGENT_ID.to_owned(), norm);
            }
        }
        if !providers.contains_key(OMP_AGENT_ID) {
            if let Some((legacy_agent, sel)) = self.providers.iter().next() {
                let (norm, reselect) = normalize_model_selection(legacy_agent, sel);
                needs_reselect |= reselect;
                providers.insert(OMP_AGENT_ID.to_owned(), norm);
            }
        }
        (
            Self {
                default_agent,
                providers,
                ..self.clone()
            },
            needs_reselect,
        )
    }
}

/// The read-only MCP server setting (migration 0049). Only `settings.set` changes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McpSettings {
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SupervisionSettings {
    pub base_interval_secs: u32,
    pub min_interval_secs: u32,
    /// 5 to 1440.
    pub attempt_wall_minutes: u32,
    /// 1 to 1440. The global heartbeat's wait while anything is open (DPES-1108 Section D).
    pub open_work_check_minutes: u32,
    /// 1 to 1440. The global heartbeat's wait while nothing is open.
    pub idle_check_minutes: u32,
}

impl OrchestratorSettings {
    /// The check interval policy. A stored row always validates, because the store checks it
    /// on every read; the default policy is the fallback that never applies.
    pub fn interval_policy(&self) -> IntervalPolicy {
        IntervalPolicy::new(
            Duration::from_secs(u64::from(self.supervision.base_interval_secs)),
            Duration::from_secs(u64::from(self.supervision.min_interval_secs)),
        )
        .unwrap_or_default()
    }

    /// What the saved settings let an unattended run start without a click (migration 0101).
    pub fn unattended_task_policy(&self) -> UnattendedTaskPolicy {
        UnattendedTaskPolicy {
            allow_pull_request: self.unattended_pr_tasks,
            allow_full_permission: self.unattended_full_permission,
            default_permission: self.default_task_permission,
        }
    }
}

/// The away window and the return brief window (phase 5b). Not a setting: `monitoring.set`
/// and `monitoring.brief_ack` write it through [`SqliteStore::set_monitoring_mode`] and
/// [`SqliteStore::ack_brief`], and `settings.set` never does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AwayWindows {
    /// Set while the mode is `away`.
    pub away_since_ms: Option<u64>,
    /// The closed window of the last away period, until the user acknowledges it.
    pub brief_from_ms: Option<u64>,
    pub brief_to_ms: Option<u64>,
}

/// `None` leaves a limit as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadPatch {
    pub cpu: Option<u8>,
    pub memory: Option<u8>,
    pub disk: Option<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McpPatch {
    pub enabled: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SupervisionPatch {
    pub base_interval_secs: Option<u32>,
    pub min_interval_secs: Option<u32>,
    pub attempt_wall_minutes: Option<u32>,
    pub open_work_check_minutes: Option<u32>,
    pub idle_check_minutes: Option<u32>,
}

/// `None` leaves a field alone. For each limit, `Some(None)` sets NULL (no cap).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeLimitsPatch {
    pub hourly_cap: Option<Option<u32>>,
    pub daily_cap: Option<Option<u32>>,
    pub daily_token_budget: Option<Option<u64>>,
}

/// A change to the settings row. A field that is not named stays as it is. Later phases add
/// fields at the end; none are removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsPatch {
    pub load: LoadPatch,
    pub supervision: SupervisionPatch,
    pub wake_limits: WakeLimitsPatch,
    /// `settings.set` never sets it; `monitoring.set` sets only it.
    pub mode: Option<MonitoringMode>,
    pub chat_pr_delivery: Option<bool>,
    pub cloud_first: Option<bool>,
    pub cloud_overflow_enabled: Option<bool>,
    pub cloud_overflow_after_seconds: Option<u32>,
    pub mcp: McpPatch,
    /// `Some(None)` clears the home directory.
    pub home_directory: Option<Option<String>>,
    /// Replaces this group; an absent group leaves it unchanged.
    pub dispatch_defaults: Option<DispatchDefaults>,
    /// Updates cloud agent default model/effort inside `dispatch_defaults` without touching local
    /// provider defaults. `None` leaves it unchanged; empty `ModelSelection` clears overrides.
    pub cloud_defaults: Option<ModelSelection>,
    /// Replaces the machine-wide task policy as a whole; an absent group leaves it unchanged.
    pub policy_defaults: Option<PolicyDefaults>,
    pub autonomous_actions: Option<bool>,
    /// `Some(None)` clears the global orchestrator rules.
    pub orchestrator_rules: Option<Option<String>>,
    /// Replaces every retention setting; an absent group leaves them unchanged.
    pub retention: Option<RetentionSettings>,
    /// Migration 0101: a standing grant may run pull-request tasks unattended.
    pub unattended_pr_tasks: Option<bool>,
    /// Migration 0101: a standing grant may run Full-permission tasks unattended.
    pub unattended_full_permission: Option<bool>,
    /// Migration 0101: the level a task takes when its request names none. Never Extended.
    pub default_task_permission: Option<PermissionLevel>,
    /// Migration 0101: replaces both worker limits as a group; an absent group leaves them unchanged.
    pub worker_limits: Option<WorkerLimits>,
    /// Migration 0101: a local task on a pull-request project opens its pull request when it succeeds.
    pub auto_create_pull_requests: Option<bool>,
    /// Migration 0105 (DPES-1220): stops all orchestrators from assigning work to agents when true.
    pub work_paused: Option<bool>,
    /// Migration 0107: how orchestrators handle worker questions.
    pub question_stance: Option<QuestionStance>,
    /// Migration 0111: the most resumes in a row one failing check may cause. Each cap is 1 to 50.
    pub pr_resume_max_per_check: Option<u32>,
    /// Migration 0111: the most resumes a pull request may cause in all. Each cap is 1 to 50.
    pub pr_resume_max_per_pr: Option<u32>,
    /// Migration 0126 (DPES-1273): `Some(None)` turns the low-battery pause off.
    pub low_battery_threshold: Option<Option<LowBatteryThreshold>>,
}

impl SettingsPatch {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A value to bind to a named column.
enum Bound {
    Integer(i64),
    Null,
    Text(&'static str),
    Owned(String),
}

impl Bound {
    fn optional(value: Option<i64>) -> Self {
        value.map_or(Self::Null, Self::Integer)
    }
}

const SETTINGS_COLUMNS: &str = "load_cpu_percent, load_memory_percent, load_disk_percent, \
    monitoring_mode, base_interval_secs, min_interval_secs, wake_hourly_cap, wake_daily_cap, \
    wake_daily_token_budget, attempt_wall_minutes, chat_pr_delivery, mcp_server_enabled, \
    home_directory, dispatch_defaults, default_mode, default_checks_json, autonomous_actions, \
    orchestrator_rules, unattended_pr_tasks, unattended_full_permission, \
    default_task_permission, max_concurrent_workers, max_workers_per_project, \
    auto_create_pull_requests, work_paused, question_stance, pr_resume_max_per_check, \
    pr_resume_max_per_pr, open_work_check_minutes, idle_check_minutes, low_battery_threshold_percent, \
    cloud_overflow_enabled, cloud_overflow_after_seconds, cloud_first";

impl SqliteStore {
    /// Opens the store a user's machine runs on. A path with no store yet gets the first-run
    /// dispatch defaults; an existing store keeps what it holds, even when that is empty.
    /// [`SqliteStore::new`] seeds nothing; tests and the daemon's own reopen use it.
    pub fn open_with_first_run_defaults(path: &Path) -> Result<Self, StoreError> {
        let first_run = !path.exists();
        let store = Self::new(path)?;
        if first_run {
            // The catalog accepts only aliases (DPES-1105), so this follows the newest Haiku.
            let defaults = DispatchDefaults {
                default_agent: Some("claude-code".to_owned()),
                providers: BTreeMap::from([(
                    "claude-code".to_owned(),
                    ModelSelection {
                        model: Some("haiku".to_owned()),
                        effort: None,
                    },
                )]),
                ..Default::default()
            };
            store.update_orchestrator_settings(&SettingsPatch {
                dispatch_defaults: Some(defaults),
                ..Default::default()
            })?;
        }
        Ok(store)
    }

    /// The settings row. A new store holds the defaults: load limits 80, 85 and 90, mode on,
    /// base interval 600 s, minimum 60 s, caps 6 and 40, no token budget, wall time 120
    /// minutes. A row whose intervals do not form a valid policy is reported as damaged.
    pub fn orchestrator_settings(&self) -> Result<OrchestratorSettings, StoreError> {
        self.call_read(|pool| async move {
            let mut connection = pool.acquire().await?;
            read_settings(&mut connection).await
        })
    }

    /// Changes the fields `patch` names, in one transaction: reads the row, merges the patch,
    /// checks the named groups (the load limits together, the intervals together through
    /// [`IntervalPolicy::new`], each cap and the wall time by range), then sets only the
    /// columns the patch names and bumps `updated_at`. Every other column keeps its value,
    /// the wake cursor included. A value out of range fails with an `InvalidInput` I/O error
    /// before anything is written. An empty patch writes nothing. Returns the row as stored.
    pub fn update_orchestrator_settings(
        &self,
        patch: &SettingsPatch,
    ) -> Result<OrchestratorSettings, StoreError> {
        if patch.is_empty() {
            return self.orchestrator_settings();
        }
        let patch = patch.clone();
        self.call(move |pool| async move {
            // IMMEDIATE takes the write lock before the read, so two updates cannot merge
            // into the same old row and lose one of the changes.
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = read_settings(&mut transaction).await?;
            let mut named: Vec<(&'static str, Bound)> = Vec::new();
            if let Some(settings) = &patch.retention {
                settings.validate().map_err(|field| {
                    StoreError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("the retention setting {field} is not an allowed value"),
                    ))
                })?;
                let json = serde_json::to_string(settings).map_err(|_| damaged())?;
                named.push(("retention", Bound::Owned(json)));
            }

            if patch.load != LoadPatch::default() {
                LoadLimits::new(
                    patch.load.cpu.unwrap_or(current.load.cpu),
                    patch.load.memory.unwrap_or(current.load.memory),
                    patch.load.disk.unwrap_or(current.load.disk),
                )
                .map_err(|error| out_of_range(error.0))?;
                for (column, value) in [
                    ("load_cpu_percent", patch.load.cpu),
                    ("load_memory_percent", patch.load.memory),
                    ("load_disk_percent", patch.load.disk),
                ] {
                    if let Some(value) = value {
                        named.push((column, Bound::Integer(i64::from(value))));
                    }
                }
            }

            let supervision = patch.supervision;
            if supervision.base_interval_secs.is_some() || supervision.min_interval_secs.is_some() {
                let base = supervision
                    .base_interval_secs
                    .unwrap_or(current.supervision.base_interval_secs);
                let minimum = supervision
                    .min_interval_secs
                    .unwrap_or(current.supervision.min_interval_secs);
                IntervalPolicy::new(
                    Duration::from_secs(u64::from(base)),
                    Duration::from_secs(u64::from(minimum)),
                )
                .map_err(interval_refused)?;
            }
            for (column, value) in [
                ("base_interval_secs", supervision.base_interval_secs),
                ("min_interval_secs", supervision.min_interval_secs),
            ] {
                if let Some(value) = value {
                    named.push((column, Bound::Integer(i64::from(value))));
                }
            }
            if let Some(minutes) = supervision.attempt_wall_minutes {
                if !(5..=1440).contains(&minutes) {
                    return Err(invalid_input(
                        "the attempt wall time must be from 5 to 1440 minutes",
                    ));
                }
                named.push(("attempt_wall_minutes", Bound::Integer(i64::from(minutes))));
            }
            for (column, minutes) in [
                (
                    "open_work_check_minutes",
                    supervision.open_work_check_minutes,
                ),
                ("idle_check_minutes", supervision.idle_check_minutes),
            ] {
                if let Some(minutes) = minutes {
                    if !(1..=1440).contains(&minutes) {
                        return Err(invalid_input(
                            "the check interval must be from 1 to 1440 minutes",
                        ));
                    }
                    named.push((column, Bound::Integer(i64::from(minutes))));
                }
            }

            let limits = patch.wake_limits;
            if let Some(cap) = limits.hourly_cap {
                if matches!(cap, Some(value) if !(1..=1000).contains(&value)) {
                    return Err(invalid_input("the hourly wake cap must be from 1 to 1000"));
                }
                named.push(("wake_hourly_cap", Bound::optional(cap.map(i64::from))));
            }
            if let Some(cap) = limits.daily_cap {
                if matches!(cap, Some(value) if !(1..=10_000).contains(&value)) {
                    return Err(invalid_input("the daily wake cap must be from 1 to 10000"));
                }
                named.push(("wake_daily_cap", Bound::optional(cap.map(i64::from))));
            }
            if let Some(budget) = limits.daily_token_budget {
                let stored = match budget {
                    None => None,
                    Some(0) => {
                        return Err(invalid_input("the daily token budget must be above zero"))
                    }
                    Some(value) => Some(i64::try_from(value).map_err(|_| {
                        invalid_input("the daily token budget is above the storable range")
                    })?),
                };
                named.push(("wake_daily_token_budget", Bound::optional(stored)));
            }
            if let Some(mode) = patch.mode {
                named.push(("monitoring_mode", Bound::Text(mode.as_str())));
            }
            if let Some(value) = patch.chat_pr_delivery {
                named.push(("chat_pr_delivery", Bound::Integer(i64::from(value))));
            }
            if let Some(value) = patch.cloud_first {
                named.push(("cloud_first", Bound::Integer(i64::from(value))));
            }
            if let Some(value) = patch.cloud_overflow_enabled {
                named.push(("cloud_overflow_enabled", Bound::Integer(i64::from(value))));
            }
            if let Some(value) = patch.cloud_overflow_after_seconds {
                if value < 30 {
                    return Err(invalid_input(
                        "cloud_overflow_after_seconds must be at least 30",
                    ));
                }
                named.push((
                    "cloud_overflow_after_seconds",
                    Bound::Integer(i64::from(value)),
                ));
            }
            if let Some(value) = patch.autonomous_actions {
                named.push(("autonomous_actions", Bound::Integer(i64::from(value))));
            }
            if let Some(value) = patch.mcp.enabled {
                named.push(("mcp_server_enabled", Bound::Integer(i64::from(value))));
            }
            if let Some(directory) = &patch.home_directory {
                let bound = match directory {
                    None => Bound::Null,
                    Some(path) if path.is_empty() || path.len() > 4096 || path.contains('\0') => {
                        return Err(invalid_input(
                            "the home directory must be a path of 1 to 4096 bytes",
                        ))
                    }
                    Some(path) => Bound::Owned(path.clone()),
                };
                named.push(("home_directory", bound));
            }
            if patch.dispatch_defaults.is_some() || patch.cloud_defaults.is_some() {
                let mut defaults = match &patch.dispatch_defaults {
                    Some(incoming) => {
                        let mut next = incoming.clone();
                        if next.cloud.is_none() && patch.cloud_defaults.is_none() {
                            next.cloud = current.dispatch_defaults.cloud.clone();
                        }
                        next
                    }
                    None => current.dispatch_defaults.clone(),
                };
                if let Some(cloud) = &patch.cloud_defaults {
                    defaults.cloud = if cloud.model.is_none() && cloud.effort.is_none() {
                        None
                    } else {
                        Some(cloud.clone())
                    };
                }
                defaults.validate()?;
                let json = serde_json::to_string(&defaults).map_err(|_| damaged())?;
                named.push(("dispatch_defaults", Bound::Owned(json)));
            }
            if let Some(policy) = &patch.policy_defaults {
                policy
                    .validate()
                    .map_err(|error| invalid_input(error.as_str()))?;
                let checks = serde_json::to_string(&policy.checks).map_err(|_| damaged())?;
                if checks.len() > 4096 {
                    return Err(invalid_input(
                        "the machine checks are above 4096 bytes as JSON",
                    ));
                }
                named.push(("default_mode", Bound::Text(policy.mode.as_str())));
                named.push(("default_checks_json", Bound::Owned(checks)));
            }
            if let Some(rules) = &patch.orchestrator_rules {
                let bound = match rules {
                    None => Bound::Null,
                    Some(text) => {
                        validate_rules(text).map_err(rules_refused)?;
                        Bound::Owned(text.clone())
                    }
                };
                named.push(("orchestrator_rules", bound));
            }
            if let Some(value) = patch.unattended_pr_tasks {
                named.push(("unattended_pr_tasks", Bound::Integer(i64::from(value))));
            }
            if let Some(value) = patch.unattended_full_permission {
                named.push((
                    "unattended_full_permission",
                    Bound::Integer(i64::from(value)),
                ));
            }
            if let Some(level) = patch.default_task_permission {
                // Extended is never a default: no task starts at a level the user did not name.
                if !matches!(
                    level,
                    PermissionLevel::Restricted | PermissionLevel::Auto | PermissionLevel::Full
                ) {
                    return Err(invalid_input(
                        "the default task permission must be restricted, auto or full",
                    ));
                }
                named.push(("default_task_permission", Bound::Text(level.as_str())));
            }
            if let Some(limits) = patch.worker_limits {
                for (column, value) in [
                    ("max_concurrent_workers", limits.max_concurrent_workers),
                    ("max_workers_per_project", limits.max_workers_per_project),
                ] {
                    if !(1..=64).contains(&value) {
                        return Err(invalid_input("a worker limit must be from 1 to 64"));
                    }
                    named.push((column, Bound::Integer(i64::from(value))));
                }
            }
            if let Some(value) = patch.auto_create_pull_requests {
                named.push((
                    "auto_create_pull_requests",
                    Bound::Integer(i64::from(value)),
                ));
            }
            if let Some(value) = patch.work_paused {
                named.push(("work_paused", Bound::Integer(i64::from(value))));
            }
            if let Some(stance) = patch.question_stance {
                named.push(("question_stance", Bound::Text(stance.as_str())));
            }
            for (column, cap) in [
                ("pr_resume_max_per_check", patch.pr_resume_max_per_check),
                ("pr_resume_max_per_pr", patch.pr_resume_max_per_pr),
            ] {
                if let Some(cap) = cap {
                    if !(1..=50).contains(&cap) {
                        return Err(invalid_input(
                            "a pull request resume cap must be from 1 to 50",
                        ));
                    }
                    named.push((column, Bound::Integer(i64::from(cap))));
                }
            }
            if let Some(threshold) = patch.low_battery_threshold {
                named.push((
                    "low_battery_threshold_percent",
                    Bound::optional(threshold.map(|value| i64::from(value.percent()))),
                ));
            }

            // Set only the columns the patch names. A write must never touch a column it was
            // not given, the wake cursor above all.
            let assignments = named
                .iter()
                .map(|(column, _)| format!("{column} = ?"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "UPDATE orchestrator_settings SET {assignments}, \
                 updated_at = CURRENT_TIMESTAMP WHERE id = 1"
            );
            // Safe to assert: `assignments` is built only from the fixed column names above, and
            // every value is bound.
            let mut update = sqlx::query(sqlx::AssertSqlSafe(sql));
            for (_, value) in &named {
                update = match value {
                    Bound::Integer(value) => update.bind(*value),
                    Bound::Null => update.bind(None::<i64>),
                    Bound::Text(value) => update.bind(*value),
                    Bound::Owned(value) => update.bind(value.as_str()),
                };
            }
            update.execute(&mut *transaction).await?;
            let saved = read_settings(&mut transaction).await?;
            journal_posture_changes(&mut transaction, &current, &saved).await?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// The away window columns (migration 0048).
    pub fn away_windows(&self) -> Result<AwayWindows, StoreError> {
        self.call_read(|pool| async move {
            let mut connection = pool.acquire().await?;
            read_away(&mut connection).await
        })
    }

    /// Sets the monitoring mode and keeps the away window in step, in one transaction. Entering
    /// `away` stores `away_since_ms = now_ms` when none is set. Leaving `away` closes the
    /// window into `brief_from_ms` and `brief_to_ms` (an earlier brief the user never
    /// acknowledged keeps its start) and clears `away_since_ms`. Away to away changes nothing.
    /// `now_ms` comes from the caller, so a test injects the clock. Returns the mode that was
    /// stored before. Only `monitoring.set` calls this; no other column is touched.
    pub fn set_monitoring_mode(
        &self,
        mode: MonitoringMode,
        now_ms: u64,
    ) -> Result<MonitoringMode, StoreError> {
        let now = i64::try_from(now_ms)
            .map_err(|_| invalid_input("the time is above the storable range"))?;
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let before_text: String = sqlx::query_scalar(
                "SELECT monitoring_mode FROM orchestrator_settings WHERE id = 1",
            )
            .fetch_one(&mut *transaction)
            .await?;
            let before = MonitoringMode::parse(&before_text).ok_or_else(damaged)?;
            let windows = read_away(&mut transaction).await?;
            let to_i64 = |value: u64| i64::try_from(value).map_err(|_| damaged());
            let mut away_since = windows.away_since_ms.map(to_i64).transpose()?;
            let mut brief_from = windows.brief_from_ms.map(to_i64).transpose()?;
            // `None` leaves the stored end as it is.
            let mut brief_to: Option<i64> = None;
            if mode == MonitoringMode::Away {
                if away_since.is_none() {
                    away_since = Some(now);
                }
            } else if let Some(since) = away_since.take() {
                let from = *brief_from.get_or_insert(since);
                brief_to = Some(now.max(from));
            }
            sqlx::query(
                "UPDATE orchestrator_settings SET monitoring_mode = ?, away_since_ms = ?, \
                 brief_from_ms = ?, brief_to_ms = COALESCE(?, brief_to_ms), \
                 updated_at = CURRENT_TIMESTAMP WHERE id = 1",
            )
            .bind(mode.as_str())
            .bind(away_since)
            .bind(brief_from)
            .bind(brief_to)
            .execute(&mut *transaction)
            .await?;
            if before != mode {
                let fields = json!({
                    "setting": "monitoring_mode",
                    "previous_value": before.as_str(),
                    "new_value": mode.as_str(),
                });
                append_process_audit_in(&mut transaction, SETTINGS_CHANGED, &user_row(fields))
                    .await?;
            }
            transaction.commit().await?;
            Ok(before)
        })
    }

    /// Clears the closed brief window. The user has seen the brief. Idempotent; it changes no
    /// other column and the open away window stays.
    pub fn ack_brief(&self) -> Result<(), StoreError> {
        self.call(|pool| async move {
            sqlx::query(
                "UPDATE orchestrator_settings SET brief_from_ms = NULL, brief_to_ms = NULL, \
                 updated_at = CURRENT_TIMESTAMP WHERE id = 1 \
                 AND (brief_from_ms IS NOT NULL OR brief_to_ms IS NOT NULL)",
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
    }
}

async fn read_away(connection: &mut SqliteConnection) -> Result<AwayWindows, StoreError> {
    let row = sqlx::query(
        "SELECT away_since_ms, brief_from_ms, brief_to_ms FROM orchestrator_settings WHERE id = 1",
    )
    .fetch_one(connection)
    .await?;
    let read = |column: &str| -> Result<Option<u64>, StoreError> {
        row.try_get::<Option<i64>, _>(column)?
            .map(|value| u64::try_from(value).map_err(|_| damaged()))
            .transpose()
    };
    Ok(AwayWindows {
        away_since_ms: read("away_since_ms")?,
        brief_from_ms: read("brief_from_ms")?,
        brief_to_ms: read("brief_to_ms")?,
    })
}

pub(crate) async fn read_settings(
    connection: &mut SqliteConnection,
) -> Result<OrchestratorSettings, StoreError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        // Safe to assert: a constant list of column names.
        "SELECT {SETTINGS_COLUMNS}, retention FROM orchestrator_settings WHERE id = 1"
    )))
    .fetch_one(connection)
    .await?;
    // The table's CHECKs keep these in range, so a row that is not is a damaged database.
    let load_value = |column: &str| -> Result<u8, StoreError> {
        u8::try_from(row.try_get::<i64, _>(column)?).map_err(|_| damaged())
    };
    let small = |column: &str| -> Result<u32, StoreError> {
        u32::try_from(row.try_get::<i64, _>(column)?).map_err(|_| damaged())
    };
    let optional = |column: &str| -> Result<Option<i64>, StoreError> {
        Ok(row.try_get::<Option<i64>, _>(column)?)
    };
    let load = LoadLimits::new(
        load_value("load_cpu_percent")?,
        load_value("load_memory_percent")?,
        load_value("load_disk_percent")?,
    )
    .map_err(|_| damaged())?;
    let supervision = SupervisionSettings {
        base_interval_secs: small("base_interval_secs")?,
        min_interval_secs: small("min_interval_secs")?,
        attempt_wall_minutes: small("attempt_wall_minutes")?,
        open_work_check_minutes: small("open_work_check_minutes")?,
        idle_check_minutes: small("idle_check_minutes")?,
    };
    IntervalPolicy::new(
        Duration::from_secs(u64::from(supervision.base_interval_secs)),
        Duration::from_secs(u64::from(supervision.min_interval_secs)),
    )
    .map_err(|_| damaged())?;
    let cap = |column: &str| -> Result<Option<u32>, StoreError> {
        optional(column)?
            .map(|value| u32::try_from(value).map_err(|_| damaged()))
            .transpose()
    };
    let wake_limits = WakeLimits {
        hourly: cap("wake_hourly_cap")?,
        daily: cap("wake_daily_cap")?,
        daily_tokens: optional("wake_daily_token_budget")?
            .map(|value| u64::try_from(value).map_err(|_| damaged()))
            .transpose()?,
    };
    let mode_text: String = row.try_get("monitoring_mode")?;
    let mode = MonitoringMode::parse(&mode_text).ok_or_else(damaged)?;
    let dispatch_defaults: DispatchDefaults =
        serde_json::from_str(row.try_get("dispatch_defaults")?).map_err(|_| damaged())?;
    dispatch_defaults.validate().map_err(|_| damaged())?;
    let default_mode_text: String = row.try_get("default_mode")?;
    let default_mode = ProjectMode::parse(&default_mode_text).ok_or_else(damaged)?;
    let default_checks: Vec<Vec<String>> =
        serde_json::from_str(row.try_get("default_checks_json")?).map_err(|_| damaged())?;
    let policy_defaults = PolicyDefaults {
        mode: default_mode,
        checks: default_checks,
    };
    policy_defaults.validate().map_err(|_| damaged())?;
    let retention = match row.try_get::<Option<String>, _>("retention")? {
        None => RetentionSettings::default(),
        Some(text) => {
            let stored: RetentionSettings = serde_json::from_str(&text).map_err(|_| damaged())?;
            stored.validate().map_err(|_| damaged())?;
            stored
        }
    };
    let question_stance_raw: String = row.try_get("question_stance")?;
    let question_stance = QuestionStance::parse(&question_stance_raw).ok_or_else(damaged)?;
    Ok(OrchestratorSettings {
        load,
        supervision,
        wake_limits,
        mode,
        chat_pr_delivery: row.try_get::<i64, _>("chat_pr_delivery")? != 0,
        cloud_first: row.try_get::<i64, _>("cloud_first")? != 0,
        cloud_overflow_enabled: row.try_get::<i64, _>("cloud_overflow_enabled")? != 0,
        cloud_overflow_after_seconds: u32::try_from(
            row.try_get::<i64, _>("cloud_overflow_after_seconds")?,
        )
        .map_err(|_| damaged())?,
        mcp: McpSettings {
            enabled: row.try_get::<i64, _>("mcp_server_enabled")? != 0,
        },
        home_directory: row.try_get("home_directory")?,
        dispatch_defaults,
        policy_defaults,
        autonomous_actions: row.try_get::<i64, _>("autonomous_actions")? != 0,
        orchestrator_rules: row.try_get("orchestrator_rules")?,
        retention,
        unattended_pr_tasks: row.try_get::<i64, _>("unattended_pr_tasks")? != 0,
        unattended_full_permission: row.try_get::<i64, _>("unattended_full_permission")? != 0,
        default_task_permission: default_task_permission(&row)?,
        worker_limits: WorkerLimits {
            max_concurrent_workers: small("max_concurrent_workers")?,
            max_workers_per_project: small("max_workers_per_project")?,
        },
        auto_create_pull_requests: row.try_get::<i64, _>("auto_create_pull_requests")? != 0,
        work_paused: row.try_get::<i64, _>("work_paused")? != 0,
        question_stance,
        pr_resume_max_per_check: small("pr_resume_max_per_check")?,
        pr_resume_max_per_pr: small("pr_resume_max_per_pr")?,
        low_battery_threshold: stored_threshold(row.try_get("low_battery_threshold_percent")?)?,
    })
}

/// One posture setting as the journal reads it. `value` decides whether a write changed it.
/// `recorded` is false for content: the default checks are commands, so their row says that the
/// setting changed and never what it is.
struct Posture {
    name: &'static str,
    value: Value,
    recorded: bool,
}

/// The posture settings: the bounds the person sets, and the authority that lets work run with no
/// click. Scheduler load limits, supervision timing, the chat's read-only tools, dispatch defaults,
/// the home directory, the rules text and retention are not posture, so they are not listed.
fn postures(settings: &OrchestratorSettings) -> Vec<Posture> {
    let kept = |name: &'static str, value: Value| Posture {
        name,
        value,
        recorded: true,
    };
    vec![
        kept("autonomous_actions", json!(settings.autonomous_actions)),
        kept("unattended_pr_tasks", json!(settings.unattended_pr_tasks)),
        kept(
            "unattended_full_permission",
            json!(settings.unattended_full_permission),
        ),
        kept(
            "default_task_permission",
            json!(settings.default_task_permission.as_str()),
        ),
        kept(
            "auto_create_pull_requests",
            json!(settings.auto_create_pull_requests),
        ),
        kept("chat_pr_delivery", json!(settings.chat_pr_delivery)),
        kept("question_stance", json!(settings.question_stance.as_str())),
        kept("work_paused", json!(settings.work_paused)),
        kept("monitoring_mode", json!(settings.mode.as_str())),
        kept(
            "default_mode",
            json!(settings.policy_defaults.mode.as_str()),
        ),
        Posture {
            name: "default_checks_json",
            value: json!(settings.policy_defaults.checks),
            recorded: false,
        },
        kept(
            "max_concurrent_workers",
            json!(settings.worker_limits.max_concurrent_workers),
        ),
        kept(
            "max_workers_per_project",
            json!(settings.worker_limits.max_workers_per_project),
        ),
        kept(
            "pr_resume_max_per_check",
            json!(settings.pr_resume_max_per_check),
        ),
        kept("pr_resume_max_per_pr", json!(settings.pr_resume_max_per_pr)),
        kept(
            "low_battery_threshold_percent",
            json!(settings
                .low_battery_threshold
                .map(LowBatteryThreshold::percent)),
        ),
        kept("wake_hourly_cap", json!(settings.wake_limits.hourly)),
        kept("wake_daily_cap", json!(settings.wake_limits.daily)),
        kept(
            "wake_daily_token_budget",
            json!(settings.wake_limits.daily_tokens),
        ),
    ]
}

/// Journals each posture setting whose value differs between `before` and `after`: one
/// `settings.changed` row per setting, written in the transaction that changed it.
async fn journal_posture_changes(
    connection: &mut SqliteConnection,
    before: &OrchestratorSettings,
    after: &OrchestratorSettings,
) -> Result<(), StoreError> {
    for (old, new) in postures(before).into_iter().zip(postures(after)) {
        if old.value == new.value {
            continue;
        }
        let fields = if new.recorded {
            json!({"setting": new.name, "previous_value": old.value, "new_value": new.value})
        } else {
            json!({"setting": new.name})
        };
        append_process_audit_in(&mut *connection, SETTINGS_CHANGED, &user_row(fields)).await?;
    }
    Ok(())
}

fn damaged() -> StoreError {
    corrupt("the stored orchestrator settings are not valid".to_owned())
}

/// The stored low-battery threshold. The table's CHECK keeps it to 5 to 95; anything else reads as damage.
fn stored_threshold(value: Option<i64>) -> Result<Option<LowBatteryThreshold>, StoreError> {
    value
        .map(|percent| {
            u8::try_from(percent)
                .ok()
                .and_then(LowBatteryThreshold::new)
                .ok_or_else(damaged)
        })
        .transpose()
}

/// The stored default task level. The table's CHECK keeps it to the three defaults; a stored Extended
/// (which no setting may write) reads as damage, so it never becomes a task's level.
fn default_task_permission(row: &sqlx::sqlite::SqliteRow) -> Result<PermissionLevel, StoreError> {
    match PermissionLevel::parse(&row.try_get::<String, _>("default_task_permission")?) {
        Some(
            level @ (PermissionLevel::Restricted | PermissionLevel::Auto | PermissionLevel::Full),
        ) => Ok(level),
        _ => Err(damaged()),
    }
}

fn invalid_input(message: &'static str) -> StoreError {
    StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, message))
}

fn out_of_range(meter: LoadMeter) -> StoreError {
    StoreError::Io(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("the {} load limit must be from 50 to 100", meter.label()),
    ))
}

fn interval_refused(error: IntervalPolicyError) -> StoreError {
    invalid_input(match error {
        IntervalPolicyError::BaseOutOfRange => {
            "the base check interval must be from 1 to 240 minutes"
        }
        IntervalPolicyError::MinimumBelowFloor => {
            "the minimum check interval must be at least 10 seconds"
        }
        IntervalPolicyError::MinimumAboveBase => {
            "the minimum check interval must not be above the base interval"
        }
    })
}

fn rules_refused(error: RulesError) -> StoreError {
    invalid_input(match error {
        RulesError::Empty => "orchestrator rules must not be empty",
        RulesError::TooLong => "orchestrator rules must be at most 4096 bytes",
        RulesError::InvalidCharacter => {
            "orchestrator rules must not contain control characters other than newline, carriage return, or tab"
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_invalid_input(error: &StoreError) -> bool {
        matches!(error, StoreError::Io(cause) if cause.kind() == io::ErrorKind::InvalidInput)
    }

    #[test]
    fn orchestrator_rules_can_be_set_updated_cleared_and_validated() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        assert_eq!(
            store.orchestrator_settings().unwrap().orchestrator_rules,
            None
        );

        let set = |value: Option<&str>| SettingsPatch {
            orchestrator_rules: Some(value.map(str::to_owned)),
            ..SettingsPatch::default()
        };

        let saved = store
            .update_orchestrator_settings(&set(Some("Always delegate.")))
            .unwrap();
        assert_eq!(
            saved.orchestrator_rules.as_deref(),
            Some("Always delegate.")
        );

        let updated = store
            .update_orchestrator_settings(&set(Some("Prefer small PRs.")))
            .unwrap();
        assert_eq!(
            updated.orchestrator_rules.as_deref(),
            Some("Prefer small PRs.")
        );

        for bad in ["", "bad\0rule", &"x".repeat(4097)] {
            let error = store
                .update_orchestrator_settings(&set(Some(bad)))
                .unwrap_err();
            assert!(is_invalid_input(&error), "{bad:?}");
        }
        assert_eq!(
            store
                .orchestrator_settings()
                .unwrap()
                .orchestrator_rules
                .as_deref(),
            Some("Prefer small PRs.")
        );

        let cleared = store.update_orchestrator_settings(&set(None)).unwrap();
        assert_eq!(cleared.orchestrator_rules, None);
    }

    #[test]
    fn the_unattended_and_worker_settings_round_trip_and_refuse_bad_values() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.sqlite");
        let store = SqliteStore::new(&path).unwrap();
        let defaults = store.orchestrator_settings().unwrap();
        assert!(!defaults.unattended_pr_tasks && !defaults.unattended_full_permission);
        assert!(!defaults.auto_create_pull_requests);
        assert!(!defaults.work_paused);
        assert_eq!(defaults.default_task_permission, PermissionLevel::Auto);
        assert_eq!(defaults.worker_limits, WorkerLimits::default());

        let limits = WorkerLimits {
            max_concurrent_workers: 3,
            max_workers_per_project: 2,
        };
        store
            .update_orchestrator_settings(&SettingsPatch {
                unattended_pr_tasks: Some(true),
                unattended_full_permission: Some(true),
                default_task_permission: Some(PermissionLevel::Full),
                worker_limits: Some(limits),
                auto_create_pull_requests: Some(true),
                work_paused: Some(true),
                ..SettingsPatch::default()
            })
            .unwrap();
        // A fresh connection reads what was written, so the saved values are what is checked.
        let saved = SqliteStore::new(&path)
            .unwrap()
            .orchestrator_settings()
            .unwrap();
        assert!(saved.unattended_pr_tasks && saved.unattended_full_permission);
        assert!(saved.auto_create_pull_requests);
        assert!(saved.work_paused);
        assert_eq!(saved.default_task_permission, PermissionLevel::Full);
        assert_eq!(saved.worker_limits, limits);
        assert_eq!(
            saved.unattended_task_policy(),
            UnattendedTaskPolicy {
                allow_pull_request: true,
                allow_full_permission: true,
                default_permission: PermissionLevel::Full,
            }
        );

        // Extended is never a default, and a worker limit outside 1 to 64 is refused, not clipped.
        let refused = |patch: SettingsPatch| store.update_orchestrator_settings(&patch).is_err();
        assert!(refused(SettingsPatch {
            default_task_permission: Some(PermissionLevel::Extended),
            ..SettingsPatch::default()
        }));
        for value in [0, 65] {
            assert!(refused(SettingsPatch {
                worker_limits: Some(WorkerLimits {
                    max_concurrent_workers: value,
                    ..limits
                }),
                ..SettingsPatch::default()
            }));
            assert!(refused(SettingsPatch {
                worker_limits: Some(WorkerLimits {
                    max_workers_per_project: value,
                    ..limits
                }),
                ..SettingsPatch::default()
            }));
        }
        // The database refuses the same values when they are written past the store.
        let direct_write = |sql: &'static str| {
            store
                .call(move |pool| async move {
                    Ok(sqlx::query(sql).execute(&pool).await.map(|_| ()))
                })
                .unwrap()
        };
        assert!(direct_write(
            "UPDATE orchestrator_settings SET default_task_permission = 'extended'"
        )
        .is_err());
        assert!(
            direct_write("UPDATE orchestrator_settings SET max_concurrent_workers = 0").is_err()
        );
        let after = store.orchestrator_settings().unwrap();
        assert_eq!(after.default_task_permission, PermissionLevel::Full);
        assert_eq!(after.worker_limits, limits);
    }

    #[test]
    fn pull_request_resume_caps_default_to_three_and_ten_and_refuse_values_outside_one_to_fifty() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.sqlite");
        let store = SqliteStore::new(&path).unwrap();
        let defaults = store.orchestrator_settings().unwrap();
        assert_eq!(
            (
                defaults.pr_resume_max_per_check,
                defaults.pr_resume_max_per_pr
            ),
            (3, 10)
        );

        store
            .update_orchestrator_settings(&SettingsPatch {
                pr_resume_max_per_check: Some(5),
                pr_resume_max_per_pr: Some(20),
                ..SettingsPatch::default()
            })
            .unwrap();
        let saved = SqliteStore::new(&path)
            .unwrap()
            .orchestrator_settings()
            .unwrap();
        assert_eq!(
            (saved.pr_resume_max_per_check, saved.pr_resume_max_per_pr),
            (5, 20)
        );

        for value in [0, 51] {
            assert!(store
                .update_orchestrator_settings(&SettingsPatch {
                    pr_resume_max_per_check: Some(value),
                    ..SettingsPatch::default()
                })
                .is_err());
            assert!(store
                .update_orchestrator_settings(&SettingsPatch {
                    pr_resume_max_per_pr: Some(value),
                    ..SettingsPatch::default()
                })
                .is_err());
        }
        let direct_write = store
            .call(|pool| async move {
                Ok(
                    sqlx::query("UPDATE orchestrator_settings SET pr_resume_max_per_pr = 0")
                        .execute(&pool)
                        .await
                        .map(|_| ()),
                )
            })
            .unwrap();
        assert!(direct_write.is_err());
        let after = store.orchestrator_settings().unwrap();
        assert_eq!(
            (after.pr_resume_max_per_check, after.pr_resume_max_per_pr),
            (5, 20)
        );
    }

    #[test]
    fn the_heartbeat_intervals_default_to_fifteen_and_sixty_minutes_and_take_one_to_1440() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let before = store.orchestrator_settings().unwrap().supervision;
        assert_eq!(
            (before.open_work_check_minutes, before.idle_check_minutes),
            (15, 60)
        );

        let set = |open_work: u32, idle: u32| SettingsPatch {
            supervision: SupervisionPatch {
                open_work_check_minutes: Some(open_work),
                idle_check_minutes: Some(idle),
                ..SupervisionPatch::default()
            },
            ..SettingsPatch::default()
        };
        for (open_work, idle) in [(0, 60), (15, 1441)] {
            let error = store
                .update_orchestrator_settings(&set(open_work, idle))
                .unwrap_err();
            assert!(is_invalid_input(&error), "{open_work} {idle}");
        }
        let after = store
            .update_orchestrator_settings(&set(5, 1440))
            .unwrap()
            .supervision;
        assert_eq!(
            (after.open_work_check_minutes, after.idle_check_minutes),
            (5, 1440)
        );
    }

    fn choice(agent: &str, model: Option<&str>) -> AgentChoice {
        AgentChoice {
            agent: agent.to_owned(),
            selection: ModelSelection {
                model: model.map(str::to_owned),
                effort: None,
            },
        }
    }

    fn implementation_default() -> DispatchDefaults {
        DispatchDefaults {
            default_agent: Some("codex".to_owned()),
            providers: BTreeMap::from([(
                "codex".to_owned(),
                ModelSelection {
                    model: Some("gpt-5".to_owned()),
                    effort: None,
                },
            )]),
            ..DispatchDefaults::default()
        }
    }

    #[test]
    fn a_document_saved_before_role_choices_reads_with_none_and_stays_valid() {
        let legacy = r#"{"default_agent":"codex","providers":{"codex":{"model":"gpt-5"}}}"#;
        let defaults: DispatchDefaults = serde_json::from_str(legacy).unwrap();
        assert_eq!(defaults.implementation_backup, None);
        assert_eq!(defaults.scout, RoleChoices::default());
        assert_eq!(defaults.sub_orchestrator, RoleChoices::default());
        assert!(defaults.validate().is_ok());
    }

    #[test]
    fn a_backup_must_use_a_different_provider_from_its_primary() {
        let base = implementation_default();
        let with_backup = |backup: AgentChoice| DispatchDefaults {
            implementation_backup: Some(backup),
            ..base.clone()
        };
        assert!(with_backup(choice("claude-code", None)).validate().is_ok());
        assert!(with_backup(choice("codex", Some("gpt-4")))
            .validate()
            .is_err());
        assert!(with_backup(choice("codex", Some("gpt-5")))
            .validate()
            .is_err());
        let scout_matches_implementation = DispatchDefaults {
            scout: RoleChoices {
                primary: None,
                backup: Some(choice("codex", Some("gpt-5"))),
            },
            ..base.clone()
        };
        assert!(scout_matches_implementation.validate().is_err());
        let sub_orchestrator_same = DispatchDefaults {
            sub_orchestrator: RoleChoices {
                primary: Some(choice("claude-code", Some("haiku"))),
                backup: Some(choice("claude-code", Some("haiku"))),
            },
            ..base.clone()
        };
        assert!(sub_orchestrator_same.validate().is_err());
        // The Global default is not in the document, so the settings path checks this backup instead.
        let sub_orchestrator_inherited = DispatchDefaults {
            sub_orchestrator: RoleChoices {
                primary: None,
                backup: Some(choice("codex", None)),
            },
            ..base
        };
        assert!(sub_orchestrator_inherited.validate().is_ok());
    }

    #[test]
    fn a_role_choice_names_a_canonical_agent_and_a_valid_selection_or_none() {
        let scout = |agent: &str, model: Option<&str>| DispatchDefaults {
            scout: RoleChoices {
                primary: Some(choice(agent, model)),
                backup: None,
            },
            ..DispatchDefaults::default()
        };
        assert!(scout("Codex", None).validate().is_err());
        assert!(scout("claude code", None).validate().is_err());
        assert!(scout("codex", Some("--flag")).validate().is_err());
        assert!(scout("claude-code", None).validate().is_ok());
        let provider_default = DispatchDefaults {
            scout: RoleChoices {
                primary: Some(AgentChoice {
                    agent: "codex".to_owned(),
                    selection: ModelSelection::default(),
                }),
                backup: None,
            },
            ..DispatchDefaults::default()
        };
        assert!(provider_default.validate().is_ok());
    }

    #[test]
    fn role_choices_are_saved_and_read_back_unchanged_and_survive_normalization() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let defaults = DispatchDefaults {
            implementation_backup: Some(choice("claude-code", Some("haiku"))),
            scout: RoleChoices {
                primary: Some(choice("claude-code", None)),
                backup: Some(choice("codex", None)),
            },
            sub_orchestrator: RoleChoices {
                primary: None,
                backup: Some(choice("github-copilot", None)),
            },
            ..implementation_default()
        };
        store
            .update_orchestrator_settings(&SettingsPatch {
                dispatch_defaults: Some(defaults.clone()),
                ..SettingsPatch::default()
            })
            .unwrap();
        let stored = store.orchestrator_settings().unwrap().dispatch_defaults;
        assert_eq!(stored, defaults);
        let (normalized, _) = stored.normalized_for_omp();
        assert_eq!(normalized.default_agent.as_deref(), Some("omp"));
        assert_eq!(
            normalized.providers,
            BTreeMap::from([(
                "omp".to_owned(),
                ModelSelection {
                    model: Some("openai-codex/gpt-5".to_owned()),
                    effort: None,
                },
            )])
        );
        assert_eq!(
            normalized.implementation_backup,
            defaults.implementation_backup
        );
        assert_eq!(normalized.scout, defaults.scout);
        assert_eq!(normalized.sub_orchestrator, defaults.sub_orchestrator);
    }

    /// One row per posture setting that changed, in the order the journal reads the settings, and
    /// no row for a repeat write (DPES-739).
    #[test]
    fn a_posture_change_journals_one_row_per_changed_setting_and_a_repeat_write_none() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let before = store.orchestrator_settings().unwrap();
        let patch = SettingsPatch {
            unattended_pr_tasks: Some(true),
            worker_limits: Some(WorkerLimits {
                max_concurrent_workers: 4,
                max_workers_per_project: 2,
            }),
            ..SettingsPatch::default()
        };
        store.update_orchestrator_settings(&patch).unwrap();
        let rows = store.process_audit_rows().unwrap();
        assert!(
            rows.iter().all(|row| row.kind == "settings.changed"),
            "{rows:?}"
        );
        let payloads: Vec<Value> = rows
            .iter()
            .map(|row| serde_json::from_str(&row.payload).unwrap())
            .collect();
        let by = crate::audit_identity::LOCAL_USER;
        assert_eq!(
            payloads,
            [
                json!({"setting": "unattended_pr_tasks", "previous_value": before.unattended_pr_tasks,
                    "new_value": true, "by": by, "actor_kind": "user"}),
                json!({"setting": "max_concurrent_workers",
                    "previous_value": before.worker_limits.max_concurrent_workers,
                    "new_value": 4, "by": by, "actor_kind": "user"}),
                json!({"setting": "max_workers_per_project",
                    "previous_value": before.worker_limits.max_workers_per_project,
                    "new_value": 2, "by": by, "actor_kind": "user"}),
            ]
        );
        store.update_orchestrator_settings(&patch).unwrap();
        assert_eq!(
            store.process_audit_rows().unwrap().len(),
            3,
            "a repeat write journals nothing"
        );
    }

    /// A setting and its journal row commit together: a refused row takes the setting with it,
    /// and a refused setting write leaves no row (DPES-739).
    #[test]
    fn a_setting_and_its_journal_row_commit_or_roll_back_together() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let direct_write = |sql: &'static str| {
            store
                .call(move |pool| async move {
                    Ok(sqlx::query(sql).execute(&pool).await.map(|_| ()))
                })
                .unwrap()
        };
        let patch = SettingsPatch {
            unattended_pr_tasks: Some(true),
            ..SettingsPatch::default()
        };
        direct_write(
            "CREATE TRIGGER refuse_journal_row BEFORE INSERT ON process_audit \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .unwrap();
        assert!(store.update_orchestrator_settings(&patch).is_err());
        assert!(!store.orchestrator_settings().unwrap().unattended_pr_tasks);
        direct_write("DROP TRIGGER refuse_journal_row").unwrap();

        direct_write(
            "CREATE TRIGGER refuse_setting_write BEFORE UPDATE ON orchestrator_settings \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .unwrap();
        assert!(store.update_orchestrator_settings(&patch).is_err());
        assert!(store.process_audit_rows().unwrap().is_empty());
    }

    /// A monitoring-mode change journals one row, and a repeat of the same mode journals none.
    #[test]
    fn a_monitoring_mode_change_journals_one_row_and_a_repeat_writes_none() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let before = store.orchestrator_settings().unwrap().mode;
        let target = if before == MonitoringMode::Off {
            MonitoringMode::On
        } else {
            MonitoringMode::Off
        };
        store.set_monitoring_mode(target, 1).unwrap();
        store.set_monitoring_mode(target, 2).unwrap();
        let rows = store.process_audit_rows().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].kind, "settings.changed");
        let payload: Value = serde_json::from_str(&rows[0].payload).unwrap();
        assert_eq!(payload["setting"], "monitoring_mode");
        assert_eq!(payload["previous_value"], before.as_str());
        assert_eq!(payload["new_value"], target.as_str());
    }
}
