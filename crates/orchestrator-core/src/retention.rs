//! Retention settings and the storage reports (DPES-1220). Pure: the store applies the settings
//! and fills the reports, and the desktop shows them.
//!
//! A `None` day count means forever, and for the database cap it means off. The serde defaults
//! let a settings row written by an older build (fewer fields) read as the defaults, and an
//! unknown field from a newer build is ignored.

use serde::{Deserialize, Serialize};

/// One day in milliseconds.
pub const DAY_MS: u64 = 86_400_000;

const TRANSCRIPT_DAYS: &[Option<u32>] = &[
    Some(7),
    Some(14),
    Some(30),
    Some(90),
    Some(180),
    Some(365),
    None,
];
const ACTIVITY_DAYS: &[u32] = &[7, 14, 30, 90];
const DECISION_LOG_DAYS: &[Option<u32>] = &[Some(30), Some(90), Some(180), Some(365), None];
const HANDOFFS_KEEP: &[u32] = &[1, 5, 20];
const BRIEF_VERSIONS_KEEP: &[u32] = &[1, 10, 50];
const FINISHED_TASK_DAYS: &[Option<u32>] = &[Some(30), Some(90), Some(180), Some(365), None];
const IDLE_DEPS_DAYS: &[Option<u32>] = &[Some(1), Some(7), Some(30), None];
const IDLE_WORKTREE_DAYS: &[Option<u32>] = &[Some(7), Some(30), Some(90), None];

/// How long each kind of record is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionSettings {
    /// Days a conversation's messages and replies are kept.
    pub transcript_days: Option<u32>,
    /// Days agent activity (thinking and tool calls) is kept.
    pub activity_days: u32,
    /// Days the decision log is kept, unless its task or workstream is still open.
    pub decision_log_days: Option<u32>,
    /// Session handoffs kept per scope, newest first. Never zero.
    pub session_handoffs_keep: u32,
    /// Archived versions of a standing brief kept per scope, newest first.
    pub brief_versions_keep: u32,
    /// Days an archived finished task keeps its activity before the activity is pruned.
    pub finished_task_days: Option<u32>,
    /// Days an idle worktree's dependency directories are kept before they are removed.
    pub idle_deps_days: Option<u32>,
    /// Days an idle worktree slot is kept before it is removed.
    pub idle_worktree_days: Option<u32>,
    /// The database size cap in megabytes. `None` is off.
    pub database_cap_mb: Option<u32>,
    /// Task sessions the orchestrator keeps live at once.
    pub max_live_sessions: u32,
    /// Minutes a session may sit idle before it is handed off.
    pub session_idle_minutes: u32,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            transcript_days: Some(90),
            activity_days: 14,
            decision_log_days: Some(180),
            session_handoffs_keep: 5,
            brief_versions_keep: 10,
            finished_task_days: Some(90),
            idle_deps_days: Some(7),
            idle_worktree_days: Some(30),
            database_cap_mb: Some(250),
            max_live_sessions: 4,
            session_idle_minutes: 30,
        }
    }
}

impl RetentionSettings {
    /// Checks every field against its allowed choices or range. On failure returns the name of
    /// the first field out of range.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !TRANSCRIPT_DAYS.contains(&self.transcript_days) {
            return Err("transcript_days");
        }
        if !ACTIVITY_DAYS.contains(&self.activity_days) {
            return Err("activity_days");
        }
        if !DECISION_LOG_DAYS.contains(&self.decision_log_days) {
            return Err("decision_log_days");
        }
        if !HANDOFFS_KEEP.contains(&self.session_handoffs_keep) {
            return Err("session_handoffs_keep");
        }
        if !BRIEF_VERSIONS_KEEP.contains(&self.brief_versions_keep) {
            return Err("brief_versions_keep");
        }
        if !FINISHED_TASK_DAYS.contains(&self.finished_task_days) {
            return Err("finished_task_days");
        }
        if !IDLE_DEPS_DAYS.contains(&self.idle_deps_days) {
            return Err("idle_deps_days");
        }
        if !IDLE_WORKTREE_DAYS.contains(&self.idle_worktree_days) {
            return Err("idle_worktree_days");
        }
        if !self
            .database_cap_mb
            .is_none_or(|megabytes| (1..=1_000_000).contains(&megabytes))
        {
            return Err("database_cap_mb");
        }
        if !(1..=16).contains(&self.max_live_sessions) {
            return Err("max_live_sessions");
        }
        if !(5..=1440).contains(&self.session_idle_minutes) {
            return Err("session_idle_minutes");
        }
        Ok(())
    }
}

/// Bytes and rows one kind of record takes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageRecordKindUsage {
    /// `conversation_entries`, `session_activity`, `decision_log`, `session_handoffs`,
    /// `memory`, `tasks` or `other`.
    pub kind: String,
    pub label: String,
    pub bytes: u64,
    pub rows: u64,
}

/// Bytes and entries of one orchestrator's conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageOrchestratorUsage {
    /// `global`, `workstream` or `project`.
    pub target_kind: String,
    pub target_id: Option<String>,
    pub label: String,
    pub bytes: u64,
    pub entries: u64,
}

/// Worktree space of one project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageWorktreeRepoUsage {
    pub project_id: String,
    pub project_name: String,
    pub total_bytes: u64,
    /// The dependency directories inside the worktrees (`node_modules`, `target`).
    pub deps_bytes: u64,
    pub slot_count: u64,
    /// Slots returned to the pool and not in use.
    pub idle_slot_count: u64,
}

/// What the database and worktrees hold now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageUsageReport {
    pub measured_at_ms: u64,
    pub database_bytes: u64,
    pub task_status_bytes: u64,
    pub worktrees_bytes: u64,
    pub by_kind: Vec<StorageRecordKindUsage>,
    pub by_orchestrator: Vec<StorageOrchestratorUsage>,
    pub worktrees_by_repo: Vec<StorageWorktreeRepoUsage>,
    /// The cap in megabytes, or `None` when it is off.
    pub cap_mb: Option<u32>,
    /// The cap is exceeded and nothing left to remove is unprotected.
    pub cap_exceeded_protected_only: bool,
}

/// What one kind of record a cleanup would remove.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePreviewItem {
    pub kind: String,
    pub label: String,
    pub rows_to_remove: u64,
    pub estimated_bytes: u64,
    /// One sentence for the user, e.g. "This removes about 2 MB of messages older than 30 days."
    pub summary: String,
}

/// What a cleanup under some settings would remove, before it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePreviewReport {
    pub total_estimated_bytes: u64,
    pub items: Vec<StoragePreviewItem>,
}

/// What a cleanup removed. The worktree and status-file fields stay zero when the store ran
/// alone; the git layer adds its own removals.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageCleanupReport {
    pub ran_at_ms: u64,
    pub freed_database_bytes: u64,
    pub freed_task_status_bytes: u64,
    pub freed_worktree_bytes: u64,
    pub transcript_rows_removed: u64,
    pub activity_rows_removed: u64,
    pub decision_rows_removed: u64,
    pub handoffs_removed: u64,
    pub brief_versions_removed: u64,
    /// Replaced versions of workstream and repository knowledge documents beyond the newest kept
    /// per document.
    pub knowledge_versions_removed: u64,
    pub tasks_pruned: u64,
    pub deps_dirs_removed: u64,
    pub worktree_slots_removed: u64,
    pub vacuumed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_contract_values_and_they_validate() {
        let settings = RetentionSettings::default();
        assert_eq!(settings.transcript_days, Some(90));
        assert_eq!(settings.activity_days, 14);
        assert_eq!(settings.decision_log_days, Some(180));
        assert_eq!(settings.session_handoffs_keep, 5);
        assert_eq!(settings.brief_versions_keep, 10);
        assert_eq!(settings.finished_task_days, Some(90));
        assert_eq!(settings.idle_deps_days, Some(7));
        assert_eq!(settings.idle_worktree_days, Some(30));
        assert_eq!(settings.database_cap_mb, Some(250));
        assert_eq!(settings.max_live_sessions, 4);
        assert_eq!(settings.session_idle_minutes, 30);
        assert_eq!(settings.validate(), Ok(()));
    }

    #[test]
    fn every_listed_choice_validates_and_an_unlisted_one_is_refused_by_name() {
        let mut settings = RetentionSettings::default();
        for days in [Some(7), Some(365), None] {
            settings.transcript_days = days;
            assert_eq!(settings.validate(), Ok(()), "{days:?}");
        }
        settings.transcript_days = Some(45);
        assert_eq!(settings.validate(), Err("transcript_days"));

        settings = RetentionSettings {
            session_handoffs_keep: 0,
            ..RetentionSettings::default()
        };
        assert_eq!(settings.validate(), Err("session_handoffs_keep"));

        settings = RetentionSettings {
            idle_worktree_days: Some(14),
            ..RetentionSettings::default()
        };
        assert_eq!(settings.validate(), Err("idle_worktree_days"));
    }

    #[test]
    fn ranges_hold_for_the_cap_and_the_session_limits() {
        let with = |change: fn(&mut RetentionSettings)| {
            let mut settings = RetentionSettings::default();
            change(&mut settings);
            settings.validate()
        };
        assert_eq!(with(|s| s.database_cap_mb = None), Ok(()));
        assert_eq!(
            with(|s| s.database_cap_mb = Some(0)),
            Err("database_cap_mb")
        );
        assert_eq!(with(|s| s.max_live_sessions = 16), Ok(()));
        assert_eq!(with(|s| s.max_live_sessions = 17), Err("max_live_sessions"));
        assert_eq!(
            with(|s| s.session_idle_minutes = 4),
            Err("session_idle_minutes")
        );
        assert_eq!(with(|s| s.session_idle_minutes = 1440), Ok(()));
    }

    #[test]
    fn a_missing_field_reads_as_its_default_and_an_unknown_field_is_ignored() {
        let older: RetentionSettings =
            serde_json::from_str(r#"{"transcript_days": 30, "from_a_newer_build": true}"#).unwrap();
        assert_eq!(older.transcript_days, Some(30));
        assert_eq!(older.activity_days, 14);
        assert_eq!(older.database_cap_mb, Some(250));
        assert_eq!(
            serde_json::from_str::<RetentionSettings>("{}").unwrap(),
            RetentionSettings::default()
        );
    }

    #[test]
    fn an_explicit_null_means_forever_or_off() {
        let settings: RetentionSettings =
            serde_json::from_str(r#"{"transcript_days": null, "database_cap_mb": null}"#).unwrap();
        assert_eq!(settings.transcript_days, None);
        assert_eq!(settings.database_cap_mb, None);
        let text = serde_json::to_string(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<RetentionSettings>(&text).unwrap(),
            settings
        );
    }
}
