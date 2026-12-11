//! `settings.get` and `settings.set`: the machine load limits and the live state of
//! the load gate (DPES-1105 phase 2c).
//!
//! Contract (plan: `plan-2.md` 11.5):
//! - Capability `settings`. `settings.get` takes no parameters and is open to any
//!   session with the capability. `settings.set` is user-only: the transport refuses
//!   a session that did not prove the approver secret before this handler runs, so
//!   the handler has no check of its own.
//! - `settings.set` takes `{idempotency_key, load: {cpu_percent?, memory_percent?,
//!   disk_percent?}}`. Every present value is an integer from 50 to 100 (100 turns
//!   that meter off); an unknown field or an empty `load` is `InvalidParams`.
//! - Both answer `{load, gate: {state, hold, meters}, feed, supervision, wake_limits}`. A
//!   new limit applies from the next sample, with no restart. No path and no id appears in
//!   the result, except the home directory below, which is a path the user typed.
//! - Phase 3 (DPES-1105) adds two groups to the same methods. `supervision` is
//!   `{base_interval_secs, min_interval_secs, attempt_wall_minutes}` and `wake_limits` is
//!   `{hourly_cap, daily_cap, daily_token_budget}`; in `wake_limits` a JSON `null` means
//!   unlimited and an absent field means unchanged. A patch names at least one group and each
//!   present group names at least one field. `settings.set` never sets the monitoring mode:
//!   only `monitoring.set` does. The wake scheduler reads the settings on every pass, so a
//!   change applies at its next tick.
//! - Phase 4b (DPES-1105) adds `chat_pr_delivery`, a boolean in both answers and an optional
//!   field of `settings.set` (off by default). `settings.set` stays user-only. A `report_relay_auto`
//!   setting does not exist.
//! - Phase 6b (DPES-1105) adds `mcp: {enabled}`, always present in both answers (on by
//!   default for every install, migration 0077) and an optional group of `settings.set`: the
//!   read-only task tools for the orchestrator chat. `enabled` is a JSON boolean; an `mcp` group with no field is
//!   `InvalidParams`. No new method: `settings.set` stays user-only, so a token-only session
//!   cannot turn it on.
//! - DPES-1108 phase 5 adds `autonomous_actions`, a boolean in both answers (on by default) and
//!   an optional field of `settings.set`: off makes every orchestrator action a card again.
//! - `home_directory` is a string or `null` in both answers (`null` while none is set) and an
//!   optional field of `settings.set`: the directory a task runs in when it is not clear which
//!   project it belongs to. A string is a path (`~` is the user's home) that must name an
//!   existing directory, otherwise `InvalidParams`; the answer holds the canonical path. A
//!   JSON `null` clears it and an absent field leaves it. Setting it registers the directory as
//!   an in-place project unless it is already a project (see `api_home_directory.rs`). The log
//!   line says the setting was set or cleared, never where.
//! - DPES-1220 adds `retention`, the stored cleanup settings (`RetentionSettings`). It is always
//!   present in both answers, and an optional group of `settings.set` that replaces every field. A
//!   value out of range is `InvalidParams`, and nothing is written.
//! - DPES-1296 adds `cloud_overflow`, always present in both answers: `{enabled, after_seconds, agent,
//!   model, thinking}`. `agent`, `model` and `thinking` are read-only: they name the standing cloud
//!   consent a placed task runs under. `settings.set` takes an optional `cloud_overflow` group with
//!   `enabled` (a JSON boolean) and `after_seconds` (an integer of at least 30), or the flat keys
//!   `cloud_overflow_enabled` and `cloud_overflow_after_seconds`. A group with no field, or a value
//!   below 30, is `InvalidParams`.

use std::time::Instant;

use orchestrator_core::battery::{BatteryReading, LowBatteryThreshold};
use orchestrator_core::contract::{
    CloudOverflowConsent, CLOUD_HARNESSES, CLOUD_MODELS, CLOUD_THINKING_LEVELS,
};
use orchestrator_core::load_gate::{
    LoadLimits, LoadMeter, LoadStatus, Reading, Unknown, MIN_LIMIT, OFF,
};
use orchestrator_core::orchestrator_action::UnattendedTaskPolicy;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::policy_layers::PolicyDefaults;
use orchestrator_core::question::QuestionStance;
use orchestrator_core::retention::RetentionSettings;
use orchestrator_store::{
    DispatchDefaults, LoadPatch, McpPatch, OrchestratorSettings, SettingsPatch, SupervisionPatch,
    WakeLimitsPatch, WorkerLimits,
};
use serde::Deserializer;

use super::load::LoadReading;
use super::*;

const LOG: &str = "settings";

/// The agents a workstream or project conversation may run as. OMP is refused, as it is for the
/// Global default.
const SUB_ORCHESTRATOR_AGENTS: [&str; 3] = [
    super::conversation_agent::CODEX,
    super::conversation_agent::CLAUDE,
    super::conversation_agent::GITHUB_COPILOT,
];

/// Present-null versus absent: `Some(None)` is a JSON `null`, `None` is an absent field.
fn present_null<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    load: Option<LoadParams>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supervision: Option<SupervisionParams>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wake_limits: Option<WakeLimitsParams>,
    /// Lets chat propose a task that ends in a pull request (DPES-1105 phase 4b). Off by
    /// default. A loosening, so only this user-only method sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat_pr_delivery: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_first: Option<bool>,
    /// DPES-1296: the daemon-wide cloud overflow switch (flat form). Set by the user only; off stops new placements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_overflow_enabled: Option<bool>,
    /// DPES-1296: how long a machine hold lasts before a held task may overflow to the cloud (flat form). At least 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_overflow_after_seconds: Option<u32>,
    /// DPES-1296: nested partial update matching `settings.get`'s `cloud_overflow: {enabled, after_seconds}` group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_overflow: Option<CloudOverflowParams>,
    /// The read-only MCP tools for the orchestrator chat (phase 6b). On by default for every
    /// install (migration 0077); only the user-only method changes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp: Option<McpParams>,
    /// The directory a task runs in when it is not clear which project it belongs to (a path;
    /// `~` is the user's home). A JSON `null` clears it and an absent field leaves it.
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    home_directory: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispatch_defaults: Option<DispatchDefaults>,
    /// The machine-wide task policy (DPES-692): what a task gets when neither it nor its project
    /// chose. A loosening, so only this user-only method sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy_defaults: Option<PolicyDefaults>,
    /// The orchestrator runs autonomous-class actions on its own (DPES-1108 phase 5). On by
    /// default; off makes every action a card. User-only, like every field of this method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    autonomous_actions: Option<bool>,
    /// Global user rules injected into every orchestrator turn. A JSON `null` or empty/whitespace
    /// string clears it and an absent field leaves it unchanged.
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    orchestrator_rules: Option<Option<String>>,
    /// The retention settings (DPES-1220). The group replaces every field, so it names them all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retention: Option<RetentionParams>,
    /// Migration 0101: a standing grant may run a pull-request task unattended. Off by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unattended_pr_tasks: Option<bool>,
    /// Migration 0101: a standing grant may run a Full-permission task unattended. Off by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unattended_full_permission: Option<bool>,
    /// Migration 0101: the level a task takes when its request names none: `restricted`, `auto` or
    /// `full`. `extended` is refused, so no default can start a task at a level the user did not name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_task_permission: Option<String>,
    /// Migration 0101: the most workers running at once, machine-wide and per project. Each 1 to 64.
    /// The group names both fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_limits: Option<WorkerLimitsParams>,
    /// Migration 0101: a local task on a pull-request project opens its pull request when it succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_create_pull_requests: Option<bool>,
    /// Migration 0105 (DPES-1220): stops all orchestrators from assigning work to agents when true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_paused: Option<bool>,
    /// Migration 0126 (DPES-1273): the battery percent below which new dispatch pauses on battery power. `null` turns it off.
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    low_battery_threshold_percent: Option<Option<u8>>,
    /// How orchestrators handle worker questions (from always deciding and logging to always asking the user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    question_stance: Option<QuestionStance>,
    /// Migration 0111: the most resumes in a row one failing check may cause before the watch asks. 1 to 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pr_resume_max_per_check: Option<u32>,
    /// Migration 0111: the most resumes a pull request may cause in all before the watch asks. 1 to 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pr_resume_max_per_pr: Option<u32>,
    /// Cloud agent default model and effort (`null` clears to protocol default; omitted is unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_defaults: Option<CloudDefaultsParams>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CloudDefaultsParams {
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    model: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    effort: Option<Option<String>>,
}

impl CloudDefaultsParams {
    fn validate(&self) -> Result<(), RpcError> {
        if self.model.is_none() && self.effort.is_none() {
            return Err(RpcError::InvalidParams);
        }
        if let Some(Some(model)) = &self.model {
            if !CLOUD_MODELS.contains(&model.as_str()) {
                return Err(RpcError::InvalidParams);
            }
        }
        if let Some(Some(effort)) = &self.effort {
            if !CLOUD_THINKING_LEVELS.contains(&effort.as_str()) {
                return Err(RpcError::InvalidParams);
            }
        }
        Ok(())
    }

    fn apply_to(&self, current: Option<&ModelSelection>) -> ModelSelection {
        ModelSelection {
            model: match &self.model {
                Some(next) => next.clone(),
                None => current.and_then(|selection| selection.model.clone()),
            },
            effort: match &self.effort {
                Some(next) => next.clone(),
                None => current.and_then(|selection| selection.effort.clone()),
            },
        }
    }
}

/// The worker limits group of `settings.set` (migration 0101). It names both fields, so a partial
/// group cannot quietly reset the other. Each is 1 to 64; anything else is `InvalidParams`.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkerLimitsParams {
    max_concurrent_workers: u32,
    max_workers_per_project: u32,
}

impl WorkerLimitsParams {
    fn validated(self) -> Result<WorkerLimits, RpcError> {
        let in_range = |value: u32| (1..=64).contains(&value);
        if !in_range(self.max_concurrent_workers) || !in_range(self.max_workers_per_project) {
            return Err(RpcError::InvalidParams);
        }
        Ok(WorkerLimits {
            max_concurrent_workers: self.max_concurrent_workers,
            max_workers_per_project: self.max_workers_per_project,
        })
    }
}

/// RPC-boundary form of [`RetentionSettings`] requiring all eleven keys (including nullable ones)
/// so a partial payload cannot silently overwrite unlimited/disabled values with defaults.
/// Serde treats an absent `Option<T>` key as `None`, so each nullable key uses `Option<Option<u32>>`
/// with [`present_null`] and no `#[serde(default)]` to require the key to be present on the wire.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RetentionParams {
    #[serde(deserialize_with = "present_null")]
    transcript_days: Option<Option<u32>>,
    activity_days: u32,
    #[serde(deserialize_with = "present_null")]
    decision_log_days: Option<Option<u32>>,
    session_handoffs_keep: u32,
    brief_versions_keep: u32,
    #[serde(deserialize_with = "present_null")]
    finished_task_days: Option<Option<u32>>,
    #[serde(deserialize_with = "present_null")]
    idle_deps_days: Option<Option<u32>>,
    #[serde(deserialize_with = "present_null")]
    idle_worktree_days: Option<Option<u32>>,
    #[serde(deserialize_with = "present_null")]
    database_cap_mb: Option<Option<u32>>,
    max_live_sessions: u32,
    session_idle_minutes: u32,
}

impl RetentionParams {
    pub(super) fn into_validated(self) -> Result<RetentionSettings, RpcError> {
        let settings = RetentionSettings {
            transcript_days: self.transcript_days.ok_or(RpcError::InvalidParams)?,
            activity_days: self.activity_days,
            decision_log_days: self.decision_log_days.ok_or(RpcError::InvalidParams)?,
            session_handoffs_keep: self.session_handoffs_keep,
            brief_versions_keep: self.brief_versions_keep,
            finished_task_days: self.finished_task_days.ok_or(RpcError::InvalidParams)?,
            idle_deps_days: self.idle_deps_days.ok_or(RpcError::InvalidParams)?,
            idle_worktree_days: self.idle_worktree_days.ok_or(RpcError::InvalidParams)?,
            database_cap_mb: self.database_cap_mb.ok_or(RpcError::InvalidParams)?,
            max_live_sessions: self.max_live_sessions,
            session_idle_minutes: self.session_idle_minutes,
        };
        settings.validate().map_err(|_| RpcError::InvalidParams)?;
        Ok(settings)
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct McpParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
}

impl McpParams {
    /// At least one field.
    fn validate(&self) -> Result<(), RpcError> {
        if self.enabled.is_none() {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }

    fn patch(&self) -> McpPatch {
        McpPatch {
            enabled: self.enabled,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SupervisionParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_interval_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_interval_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempt_wall_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    open_work_check_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idle_check_minutes: Option<u32>,
}

impl SupervisionParams {
    /// At least one field. Ranges are checked by the store on the merged row.
    fn validate(&self) -> Result<(), RpcError> {
        if self.base_interval_secs.is_none()
            && self.min_interval_secs.is_none()
            && self.attempt_wall_minutes.is_none()
            && self.open_work_check_minutes.is_none()
            && self.idle_check_minutes.is_none()
        {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }

    fn patch(&self) -> SupervisionPatch {
        SupervisionPatch {
            base_interval_secs: self.base_interval_secs,
            min_interval_secs: self.min_interval_secs,
            attempt_wall_minutes: self.attempt_wall_minutes,
            open_work_check_minutes: self.open_work_check_minutes,
            idle_check_minutes: self.idle_check_minutes,
        }
    }

    fn fields(&self) -> Vec<(&'static str, String)> {
        [
            ("base_interval_secs", self.base_interval_secs),
            ("min_interval_secs", self.min_interval_secs),
            ("attempt_wall_minutes", self.attempt_wall_minutes),
            ("open_work_check_minutes", self.open_work_check_minutes),
            ("idle_check_minutes", self.idle_check_minutes),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value.to_string())))
        .collect()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WakeLimitsParams {
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    hourly_cap: Option<Option<u32>>,
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    daily_cap: Option<Option<u32>>,
    #[serde(
        default,
        deserialize_with = "present_null",
        skip_serializing_if = "Option::is_none"
    )]
    daily_token_budget: Option<Option<u64>>,
}

impl WakeLimitsParams {
    fn validate(&self) -> Result<(), RpcError> {
        if self.hourly_cap.is_none()
            && self.daily_cap.is_none()
            && self.daily_token_budget.is_none()
        {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }

    fn patch(&self) -> WakeLimitsPatch {
        WakeLimitsPatch {
            hourly_cap: self.hourly_cap,
            daily_cap: self.daily_cap,
            daily_token_budget: self.daily_token_budget,
        }
    }

    fn fields(&self) -> Vec<(&'static str, String)> {
        let show = |value: Option<String>| value.unwrap_or_else(|| "unlimited".to_owned());
        let mut fields = Vec::new();
        if let Some(cap) = self.hourly_cap {
            fields.push(("hourly_cap", show(cap.map(|v| v.to_string()))));
        }
        if let Some(cap) = self.daily_cap {
            fields.push(("daily_cap", show(cap.map(|v| v.to_string()))));
        }
        if let Some(budget) = self.daily_token_budget {
            fields.push(("daily_token_budget", show(budget.map(|v| v.to_string()))));
        }
        fields
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CloudOverflowParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_seconds: Option<u32>,
}

impl CloudOverflowParams {
    fn validate(&self) -> Result<(), RpcError> {
        if self.enabled.is_none() && self.after_seconds.is_none() {
            return Err(RpcError::InvalidParams);
        }
        if self.after_seconds.is_some_and(|seconds| seconds < 30) {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LoadParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpu_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk_percent: Option<u8>,
}

impl LoadParams {
    fn named(&self) -> [(&'static str, Option<u8>); 3] {
        [
            ("cpu_percent", self.cpu_percent),
            ("memory_percent", self.memory_percent),
            ("disk_percent", self.disk_percent),
        ]
    }

    /// At least one limit, each from 50 to 100.
    fn validate(&self) -> Result<(), RpcError> {
        let values: Vec<u8> = self.named().into_iter().filter_map(|(_, v)| v).collect();
        if values.is_empty() || values.iter().any(|v| !(MIN_LIMIT..=OFF).contains(v)) {
            return Err(RpcError::InvalidParams);
        }
        Ok(())
    }

    fn patch(&self) -> LoadPatch {
        LoadPatch {
            cpu: self.cpu_percent,
            memory: self.memory_percent,
            disk: self.disk_percent,
        }
    }

    fn fields(&self) -> Vec<(&'static str, String)> {
        self.named()
            .into_iter()
            .filter_map(|(name, value)| value.map(|value| (name, value.to_string())))
            .collect()
    }
}

impl DaemonApi {
    pub(super) fn settings_get(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        self.settings_body()
    }

    /// What the saved settings let an unattended run start without a click (migration 0101). Read at
    /// each decision, so a change applies to the next one.
    pub(super) fn unattended_policy(&self) -> Result<UnattendedTaskPolicy, RpcError> {
        Ok(self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?
            .unattended_task_policy())
    }

    /// The level a task takes when its request names none (migration 0101).
    pub(super) fn default_task_permission(&self) -> Result<PermissionLevel, RpcError> {
        Ok(self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?
            .default_task_permission)
    }

    pub(super) fn settings_set(&self, params: Value) -> Result<Value, RpcError> {
        let request: SetParams = parse_params(params)?;
        if let Some(reply) = idempotency::replay(
            &self.store,
            "settings.set",
            &request.idempotency_key,
            &request,
        )? {
            return Ok(reply);
        }
        if request.load.is_none()
            && request.supervision.is_none()
            && request.wake_limits.is_none()
            && request.chat_pr_delivery.is_none()
            && request.cloud_first.is_none()
            && request.cloud_overflow_enabled.is_none()
            && request.cloud_overflow_after_seconds.is_none()
            && request.cloud_overflow.is_none()
            && request.mcp.is_none()
            && request.home_directory.is_none()
            && request.dispatch_defaults.is_none()
            && request.policy_defaults.is_none()
            && request.autonomous_actions.is_none()
            && request.orchestrator_rules.is_none()
            && request.retention.is_none()
            && request.unattended_pr_tasks.is_none()
            && request.unattended_full_permission.is_none()
            && request.default_task_permission.is_none()
            && request.worker_limits.is_none()
            && request.auto_create_pull_requests.is_none()
            && request.work_paused.is_none()
            && request.low_battery_threshold_percent.is_none()
            && request.question_stance.is_none()
            && request.pr_resume_max_per_check.is_none()
            && request.pr_resume_max_per_pr.is_none()
            && request.cloud_defaults.is_none()
        {
            return Err(RpcError::InvalidParams);
        }
        if let Some(cloud_defaults) = &request.cloud_defaults {
            cloud_defaults.validate()?;
        }
        if let Some(load) = &request.load {
            load.validate()?;
        }
        if let Some(overflow) = &request.cloud_overflow {
            overflow.validate()?;
        }
        if request
            .cloud_overflow_after_seconds
            .is_some_and(|seconds| seconds < 30)
        {
            return Err(RpcError::InvalidParams);
        }
        let cloud_overflow_enabled = request
            .cloud_overflow
            .as_ref()
            .and_then(|o| o.enabled)
            .or(request.cloud_overflow_enabled);
        let cloud_overflow_after_seconds = request
            .cloud_overflow
            .as_ref()
            .and_then(|o| o.after_seconds)
            .or(request.cloud_overflow_after_seconds);
        let low_battery_threshold = match request.low_battery_threshold_percent {
            None => None,
            Some(None) => Some(None),
            Some(Some(percent)) => Some(Some(
                LowBatteryThreshold::new(percent).ok_or(RpcError::InvalidParams)?,
            )),
        };
        if let Some(supervision) = &request.supervision {
            supervision.validate()?;
        }
        if let Some(wake_limits) = &request.wake_limits {
            wake_limits.validate()?;
        }
        if let Some(mcp) = &request.mcp {
            mcp.validate()?;
        }
        // Extended is never a default: the boundary refuses it before anything is written.
        let default_task_permission = match request.default_task_permission.as_deref() {
            None => None,
            Some(text) => match PermissionLevel::parse(text) {
                Some(level) if level != PermissionLevel::Extended => Some(level),
                _ => return Err(RpcError::InvalidParams),
            },
        };
        let worker_limits = request
            .worker_limits
            .map(WorkerLimitsParams::validated)
            .transpose()?;
        let retention = request
            .retention
            .map(RetentionParams::into_validated)
            .transpose()?;
        if let Some(defaults) = &request.dispatch_defaults {
            defaults.validate().map_err(settings_store_error)?;
            for agent in defaults
                .default_agent
                .iter()
                .chain(defaults.providers.keys())
            {
                if canonical_agent_id(agent) != Some(agent.as_str()) {
                    return Err(RpcError::InvalidParams);
                }
            }
            // Catalog probes must happen before the mutation gate is acquired.
            if let Some(agent) = defaults
                .default_agent
                .as_ref()
                .filter(|agent| !defaults.providers.contains_key(*agent))
            {
                self.check_selection(
                    None,
                    &self.catalog(agent),
                    &ModelSelection {
                        model: None,
                        effort: None,
                    },
                )?;
            }
            for (agent, selection) in &defaults.providers {
                self.check_selection(None, &self.catalog(agent), selection)?;
            }
            let roles = [
                &defaults.implementation_backup,
                &defaults.scout.primary,
                &defaults.scout.backup,
                &defaults.sub_orchestrator.primary,
                &defaults.sub_orchestrator.backup,
            ];
            for choice in roles.into_iter().flatten() {
                if canonical_agent_id(&choice.agent) != Some(choice.agent.as_str()) {
                    return Err(RpcError::InvalidParams);
                }
            }
            let sub_orchestrator = [
                &defaults.sub_orchestrator.primary,
                &defaults.sub_orchestrator.backup,
            ];
            for choice in sub_orchestrator.into_iter().flatten() {
                if !SUB_ORCHESTRATOR_AGENTS.contains(&choice.agent.as_str()) {
                    return Err(RpcError::InvalidParams);
                }
            }
            // A sub-orchestrator with no primary of its own runs the Global default, so its backup must use
            // a different provider from that default (DPES-1106).
            if let (None, Some(backup)) = (
                &defaults.sub_orchestrator.primary,
                &defaults.sub_orchestrator.backup,
            ) {
                if self
                    .conversations
                    .global_default()
                    .is_some_and(|global| global.agent == backup.agent)
                {
                    return Err(RpcError::InvalidParamsDetail(
                        "the sub-orchestrator backup uses the Global default's provider; choose a different provider, or set a sub-orchestrator primary"
                            .to_owned(),
                    ));
                }
            }
            for choice in roles.into_iter().flatten() {
                self.check_selection(None, &self.catalog(&choice.agent), &choice.selection)?;
            }
        }
        // Resolved before the key is claimed, so a path that does not exist yet does not
        // poison the key for a retry.
        let home_directory = match &request.home_directory {
            None => None,
            Some(None) => Some(None),
            Some(Some(typed)) => {
                let resolved = home_directory::resolve(typed)?;
                let text = resolved.to_str().ok_or(RpcError::InvalidParams)?.to_owned();
                Some(Some(text))
            }
        };
        let orchestrator_rules = match &request.orchestrator_rules {
            None => None,
            Some(None) => Some(None),
            Some(Some(raw)) => match orchestrator_core::rules::normalize_rules(raw) {
                None => Some(None),
                Some(norm) => {
                    orchestrator_core::rules::validate_rules(&norm)
                        .map_err(|_| RpcError::InvalidParams)?;
                    Some(Some(norm))
                }
            },
        };
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "settings.set",
            &key,
            &request,
            || {
                let patch = SettingsPatch {
                    load: request
                        .load
                        .as_ref()
                        .map(LoadParams::patch)
                        .unwrap_or_default(),
                    supervision: request
                        .supervision
                        .as_ref()
                        .map(SupervisionParams::patch)
                        .unwrap_or_default(),
                    wake_limits: request
                        .wake_limits
                        .as_ref()
                        .map(WakeLimitsParams::patch)
                        .unwrap_or_default(),
                    // `settings.set` never sets the mode.
                    mode: None,
                    chat_pr_delivery: request.chat_pr_delivery,
                    cloud_first: request.cloud_first,
                    cloud_overflow_enabled,
                    cloud_overflow_after_seconds,
                    mcp: request
                        .mcp
                        .as_ref()
                        .map(McpParams::patch)
                        .unwrap_or_default(),
                    home_directory: home_directory.clone(),
                    dispatch_defaults: request.dispatch_defaults.clone(),
                    cloud_defaults: match &request.cloud_defaults {
                        Some(cloud) => {
                            let current = self
                                .store
                                .orchestrator_settings()
                                .map_err(map_store_error)?;
                            Some(cloud.apply_to(current.dispatch_defaults.cloud.as_ref()))
                        }
                        None => None,
                    },
                    policy_defaults: request.policy_defaults.clone(),
                    autonomous_actions: request.autonomous_actions,
                    orchestrator_rules: orchestrator_rules.clone(),
                    retention,
                    unattended_pr_tasks: request.unattended_pr_tasks,
                    unattended_full_permission: request.unattended_full_permission,
                    default_task_permission,
                    worker_limits,
                    auto_create_pull_requests: request.auto_create_pull_requests,
                    work_paused: request.work_paused,
                    low_battery_threshold,
                    question_stance: request.question_stance,
                    pr_resume_max_per_check: request.pr_resume_max_per_check,
                    pr_resume_max_per_pr: request.pr_resume_max_per_pr,
                };
                let mut fields = Vec::new();
                fields.extend(request.load.iter().flat_map(LoadParams::fields));
                fields.extend(
                    request
                        .supervision
                        .iter()
                        .flat_map(SupervisionParams::fields),
                );
                fields.extend(
                    request
                        .wake_limits
                        .iter()
                        .flat_map(WakeLimitsParams::fields),
                );
                if let Some(value) = request.chat_pr_delivery {
                    fields.push(("chat_pr_delivery", value.to_string()));
                }
                if let Some(value) = request.cloud_first {
                    fields.push(("cloud_first", value.to_string()));
                }
                if let Some(value) = cloud_overflow_enabled {
                    fields.push(("cloud_overflow_enabled", value.to_string()));
                }
                if let Some(value) = cloud_overflow_after_seconds {
                    fields.push(("cloud_overflow_after_seconds", value.to_string()));
                }
                if let Some(value) = request.autonomous_actions {
                    fields.push(("autonomous_actions", value.to_string()));
                }
                if let Some(value) = request.question_stance {
                    fields.push(("question_stance", value.as_str().to_owned()));
                }
                if let Some(value) = request.mcp.as_ref().and_then(|mcp| mcp.enabled) {
                    fields.push(("mcp_enabled", value.to_string()));
                }
                // The log names the change, never the path.
                if let Some(directory) = &home_directory {
                    if let Some(root) = directory {
                        self.ensure_home_project(root)?;
                    }
                    let change = if directory.is_some() {
                        "set"
                    } else {
                        "cleared"
                    };
                    fields.push(("home_directory", change.to_owned()));
                }
                if request.dispatch_defaults.is_some() {
                    fields.push(("dispatch_defaults", "updated".to_owned()));
                }
                if request.cloud_defaults.is_some() {
                    fields.push(("cloud_defaults", "updated".to_owned()));
                }
                if request.policy_defaults.is_some() {
                    fields.push(("policy_defaults", "updated".to_owned()));
                }
                if request.retention.is_some() {
                    fields.push(("retention", "updated".to_owned()));
                }
                if let Some(value) = request.unattended_pr_tasks {
                    fields.push(("unattended_pr_tasks", value.to_string()));
                }
                if let Some(value) = request.unattended_full_permission {
                    fields.push(("unattended_full_permission", value.to_string()));
                }
                if let Some(value) = request.auto_create_pull_requests {
                    fields.push(("auto_create_pull_requests", value.to_string()));
                }
                if let Some(value) = request.work_paused {
                    fields.push(("work_paused", value.to_string()));
                }
                if let Some(value) = low_battery_threshold {
                    let text = value.map_or_else(
                        || "off".to_owned(),
                        |threshold| threshold.percent().to_string(),
                    );
                    fields.push(("low_battery_threshold_percent", text));
                }
                if let Some(value) = request.pr_resume_max_per_check {
                    fields.push(("pr_resume_max_per_check", value.to_string()));
                }
                if let Some(value) = request.pr_resume_max_per_pr {
                    fields.push(("pr_resume_max_per_pr", value.to_string()));
                }
                if let Some(level) = default_task_permission {
                    fields.push(("default_task_permission", level.as_str().to_owned()));
                }
                if let Some(limits) = worker_limits {
                    fields.push((
                        "max_concurrent_workers",
                        limits.max_concurrent_workers.to_string(),
                    ));
                    fields.push((
                        "max_workers_per_project",
                        limits.max_workers_per_project.to_string(),
                    ));
                }
                // The log names the change or byte length, never the raw user text.
                if let Some(rules) = &orchestrator_rules {
                    let change = match rules {
                        Some(text) => format!("{}B", text.len()),
                        None => "cleared".to_owned(),
                    };
                    fields.push(("orchestrator_rules", change));
                }
                let saved = {
                    let _pause = self
                        .config
                        .work_pause_gate
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    self.store.update_orchestrator_settings(&patch)
                };
                if request.question_stance
                    == Some(orchestrator_core::question::QuestionStance::AlwaysDecide)
                    && saved.is_ok()
                {
                    self.reroute_orchestrator_questions();
                }
                // The default agent may have changed: its cached selection goes, and a wake
                // pause on the old agent lifts.
                if saved.is_ok() && request.dispatch_defaults.is_some() {
                    self.conversations.settings_changed();
                    if let Some(wake) = &self.wake {
                        wake.settings_changed();
                    }
                }
                if saved.is_ok() && request.work_paused == Some(false) {
                    self.wake_executor();
                    self.poke_grant_matcher();
                }
                if saved.is_ok() && request.cloud_first.is_some() {
                    self.wake_executor();
                }
                self.finish(saved, request.load.is_some(), &fields)
            },
        )
    }

    /// Applies what the store saved. A failed write changes no limit.
    #[cfg(test)]
    pub(super) fn adopt(
        &self,
        saved: Result<OrchestratorSettings, StoreError>,
        load: &LoadParams,
    ) -> Result<Value, RpcError> {
        self.finish(saved, true, &load.fields())
    }

    /// Hands the saved load limits to the gate only when the request carried a `load` group,
    /// so a supervision-only change leaves the gate untouched.
    fn finish(
        &self,
        saved: Result<OrchestratorSettings, StoreError>,
        load_changed: bool,
        fields: &[(&'static str, String)],
    ) -> Result<Value, RpcError> {
        let saved = saved.map_err(settings_store_error)?;
        if load_changed {
            self.config.load.set_limits(saved.load);
        }
        // The store holds the limits; the scheduler reads the copy here, so a write that failed
        // above changes nothing (see `settings_set`).
        let limits = saved
            .worker_limits
            .scheduler_limits()
            .map_err(map_store_error)?;
        self.config.limits.set(limits);
        self.log_change(fields);
        self.settings_body()
    }

    /// One line: the names of the fields that changed and their new numbers.
    fn log_change(&self, fields: &[(&'static str, String)]) {
        let fields: Vec<(&str, &str)> = fields
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        self.config
            .diagnostics
            .info(LOG, "settings_changed", &fields);
    }

    /// The stored settings with the battery status for their threshold. Reporting takes no gate, so it never waits behind
    /// a launch that holds the work-pause gate while provisioning (DPES-1273).
    fn settings_and_battery(
        &self,
    ) -> Result<
        (
            orchestrator_store::OrchestratorSettings,
            BatteryReading,
            bool,
        ),
        RpcError,
    > {
        let settings = self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?;
        let (reading, paused) = self
            .executor
            .as_ref()
            .map_or((BatteryReading::Unavailable, false), |executor| {
                executor.low_battery_readout(settings.low_battery_threshold)
            });
        Ok((settings, reading, paused))
    }

    /// The limits, the live gate and the Phase 3 groups, as `settings.get` and `settings.set`
    /// answer.
    fn settings_body(&self) -> Result<Value, RpcError> {
        let (settings, reading, paused) = self.settings_and_battery()?;
        let LoadReading { limits, status } = self.config.load.read(Instant::now());
        Ok(json!({
            "load": limits_wire(limits),
            "gate": gate_wire(&status),
            "feed": if self.config.load_feed { "sampler" } else { "disabled_by_environment" },
            "supervision": {
                "base_interval_secs": settings.supervision.base_interval_secs,
                "min_interval_secs": settings.supervision.min_interval_secs,
                "attempt_wall_minutes": settings.supervision.attempt_wall_minutes,
                "open_work_check_minutes": settings.supervision.open_work_check_minutes,
                "idle_check_minutes": settings.supervision.idle_check_minutes,
            },
            "wake_limits": {
                "hourly_cap": settings.wake_limits.hourly,
                "daily_cap": settings.wake_limits.daily,
                "daily_token_budget": settings.wake_limits.daily_tokens,
            },
            "chat_pr_delivery": settings.chat_pr_delivery,
            "cloud_first": settings.cloud_first,
            "cloud_overflow": {
                "enabled": settings.cloud_overflow_enabled,
                "after_seconds": settings.cloud_overflow_after_seconds,
                "agent": orchestrator_core::contract::CloudOverflowConsent::standing().agent,
                "model": orchestrator_core::contract::CloudOverflowConsent::standing().model,
                "thinking": orchestrator_core::contract::CloudOverflowConsent::standing().thinking,
            },
            "mcp": { "enabled": settings.mcp.enabled },
            "home_directory": settings.home_directory,
            "dispatch_defaults": settings.dispatch_defaults,
            "cloud_defaults": {
                "harness": CLOUD_HARNESSES[0],
                "model": settings.dispatch_defaults.cloud.as_ref().and_then(|s| s.model.as_deref()),
                "effort": settings.dispatch_defaults.cloud.as_ref().and_then(|s| s.effort.as_deref()),
                "default_model": CLOUD_MODELS[0],
                "default_effort": CloudOverflowConsent::standing().thinking,
                "models": CLOUD_MODELS,
                "efforts": CLOUD_THINKING_LEVELS,
            },
            "policy_defaults": settings.policy_defaults,
            "autonomous_actions": settings.autonomous_actions,
            "orchestrator_rules": settings.orchestrator_rules,
            "retention": settings.retention,
            "unattended_pr_tasks": settings.unattended_pr_tasks,
            "unattended_full_permission": settings.unattended_full_permission,
            "default_task_permission": settings.default_task_permission.as_str(),
            "worker_limits": {
                "max_concurrent_workers": settings.worker_limits.max_concurrent_workers,
                "max_workers_per_project": settings.worker_limits.max_workers_per_project,
            },
            "auto_create_pull_requests": settings.auto_create_pull_requests,
            "work_paused": settings.work_paused,
            "low_battery_threshold_percent": settings.low_battery_threshold.map(LowBatteryThreshold::percent),
            "low_battery": crate::battery::status_wire(reading, paused),
            "question_stance": settings.question_stance.as_str(),
            "pr_resume_max_per_check": settings.pr_resume_max_per_check,
            "pr_resume_max_per_pr": settings.pr_resume_max_per_pr,
        }))
    }
}

/// A value the store refused as out of range (including a minimum above the merged base) is
/// the caller's mistake. Any other failure is ours.
fn settings_store_error(error: StoreError) -> RpcError {
    match error {
        StoreError::Io(io) if io.kind() == std::io::ErrorKind::InvalidInput => {
            RpcError::InvalidParams
        }
        other => map_store_error(other),
    }
}

fn limits_wire(limits: LoadLimits) -> Value {
    json!({
        "cpu_percent": limits.cpu,
        "memory_percent": limits.memory,
        "disk_percent": limits.disk,
    })
}

fn gate_wire(status: &LoadStatus) -> Value {
    let hold = status.hold.map_or(Value::Null, |hold| {
        json!({
            "meter": hold.meter.as_str(),
            "mean_percent": hold.mean_percent,
            "limit_percent": hold.limit_percent,
            "reopen_percent": hold.reopen_percent(),
        })
    });
    let meters: Vec<Value> = status
        .meters
        .iter()
        .map(|(meter, reading)| meter_wire(*meter, reading))
        .collect();
    json!({
        "state": if status.hold.is_some() { "closed" } else { "open" },
        "hold": hold,
        "meters": meters,
    })
}

fn meter_wire(meter: LoadMeter, reading: &Reading) -> Value {
    let name = meter.as_str();
    match reading {
        Reading::Off => json!({"meter": name, "state": "off"}),
        Reading::Unknown(Unknown::WarmingUp) => {
            json!({"meter": name, "state": "unknown", "reason": "warming_up"})
        }
        Reading::Unknown(Unknown::Unavailable) => {
            json!({"meter": name, "state": "unknown", "reason": "unavailable"})
        }
        Reading::Mean(_) => {
            json!({"meter": name, "state": "mean", "mean_percent": reading.mean_percent()})
        }
    }
}
