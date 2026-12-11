//! Per-project defaults (DPES-1105 phase 4b, migration 0043).
//!
//! Unsaved repositories inherit the machine policy and allow cloud tasks in a pull request mode.
//! Reading these defaults never writes a row. The mode is stored as its wire name
//! (`local-only`, `direct-pr`, `no-mistakes`); [`ProjectDefaultsRow::typed`] converts it.
//! The database bounds each text column and refuses
//! control characters; the store checks the same rules first, so bad input is a
//! [`ProjectDefaultsError`] and never a raw constraint message. The Git ref rules for a branch
//! name are the daemon's
//! (`is_safe_branch_name`), not repeated here.
//!
//! A row is replaced, never deleted: the delete gate in the migration refuses it.
//! [`SqliteStore::reset_project_defaults`] writes the defaults back instead.

use std::fmt;
use std::io;

use orchestrator_core::project_mode::{MergeMethod, ProjectDefaults, ProjectMode};
use orchestrator_core::rules::validate_rules;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};

use crate::sqlite_conversations::corrupt;
use crate::{SqliteStore, StoreError};

const MODES: [&str; 3] = ["local-only", "direct-pr", "no-mistakes"];
const MERGE_METHODS: [&str; 3] = ["merge", "squash", "rebase"];
const MAX_CHECKS: usize = 8;
const MAX_ARGS: usize = 16;
const MAX_ARG_BYTES: usize = 256;
const MAX_CHECKS_JSON_BYTES: usize = 4096;

const COLUMNS: &str =
    "project_id, mode, base_branch, branch_prefix, checks_json, merge_method, agent, rules, \
     cloud_execution, updated_at";

/// One project's defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectDefaultsRow {
    pub project_id: String,
    /// `local-only`, `direct-pr` or `no-mistakes`.
    pub mode: String,
    /// `None` means HEAD of the primary checkout.
    pub base_branch: Option<String>,
    /// `None` means the machine-wide prefix.
    pub branch_prefix: Option<String>,
    /// Argument arrays; empty means no checks.
    pub checks: Vec<Vec<String>>,
    /// Checks marked focused: a `small` task runs only these. Each is also in `checks`.
    pub focused_checks: Vec<Vec<String>>,
    /// `merge`, `squash` or `rebase`.
    pub merge_method: String,
    /// Whether implementation tasks of this project may run in the cloud.
    pub cloud_execution: bool,
    /// Canonical agent id; `None` inherits the machine's dispatch default agent.
    pub agent: Option<String>,
    /// Per-project user rules injected into orchestrator turns; `None` means unset.
    pub rules: Option<String>,
    /// Empty for a project with no row.
    pub updated_at: String,
}

impl ProjectDefaultsRow {
    /// Local-only settings, without any saved overrides.
    pub fn local(project_id: &str) -> Self {
        Self {
            project_id: project_id.to_owned(),
            mode: "local-only".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            cloud_execution: false,
            agent: None,
            rules: None,
            updated_at: String::new(),
        }
    }

    /// The typed defaults of this row. The table refuses an unknown mode or method, so the
    /// fallbacks only name the least authority.
    pub fn typed(&self) -> ProjectDefaults {
        ProjectDefaults {
            mode: ProjectMode::parse(&self.mode).unwrap_or(ProjectMode::LocalOnly),
            base_branch: self.base_branch.clone(),
            branch_prefix: self.branch_prefix.clone(),
            checks: self.checks.clone(),
            merge_method: MergeMethod::parse(&self.merge_method).unwrap_or_default(),
            cloud_execution: self.cloud_execution,
        }
    }
}

/// A change to one project's defaults. A field that is not named stays as it is. For the two
/// branch fields, `Some(None)` clears the value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectDefaultsPatch {
    pub mode: Option<String>,
    pub base_branch: Option<Option<String>>,
    pub branch_prefix: Option<Option<String>>,
    pub checks: Option<Vec<Vec<String>>>,
    pub merge_method: Option<String>,
    pub rules: Option<Option<String>>,
}

/// Why the store refused a default. Carried inside a `StoreError::Io` of kind `InvalidInput`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectDefaultsError {
    UnknownMode,
    UnknownMergeMethod,
    BaseBranch,
    BranchPrefix,
    Checks,
    FocusedChecks,
    Rules,
    CloudNeedsPullRequestMode,
}

impl fmt::Display for ProjectDefaultsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::UnknownMode => "the project mode must be local-only, direct-pr or no-mistakes",
            Self::UnknownMergeMethod => "the merge method must be merge, squash or rebase",
            Self::BaseBranch => {
                "the base branch must be 1 to 100 characters with no control character"
            }
            Self::BranchPrefix => {
                "the branch prefix must be 2 to 64 characters with no control character"
            }
            Self::Checks => {
                "checks must be at most 8 commands of 1 to 16 arguments, \
                 each 1 to 256 bytes with no NUL, and at most 4096 bytes in all"
            }
            Self::FocusedChecks => "a focused check must be one of the checks",
            Self::Rules => {
                "project rules must be 1 to 4096 bytes with no control characters other than newline, carriage return, or tab"
            }
            Self::CloudNeedsPullRequestMode => {
                "cloud execution needs a direct-pr or no-mistakes project, not local-only"
            }
        })
    }
}

impl std::error::Error for ProjectDefaultsError {}

impl From<ProjectDefaultsError> for StoreError {
    fn from(error: ProjectDefaultsError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

fn valid_text(value: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    lengths.contains(&value.chars().count()) && !value.chars().any(char::is_control)
}

fn validate_checks(
    checks: &[Vec<String>],
    focused: &[Vec<String>],
) -> Result<(), ProjectDefaultsError> {
    let shaped = checks.len() <= MAX_CHECKS
        && checks.iter().all(|command| {
            (1..=MAX_ARGS).contains(&command.len())
                && command
                    .iter()
                    .all(|arg| (1..=MAX_ARG_BYTES).contains(&arg.len()) && !arg.contains('\0'))
        });
    if !focused.iter().all(|check| checks.contains(check)) {
        return Err(ProjectDefaultsError::FocusedChecks);
    }
    match checks_json(checks, focused) {
        Some(json) if shaped && json.len() <= MAX_CHECKS_JSON_BYTES => Ok(()),
        _ => Err(ProjectDefaultsError::Checks),
    }
}

/// The stored `checks_json`. A row without focus marks holds the plain command list that every
/// earlier row holds; a focused row holds both lists.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StoredChecks {
    Plain(Vec<Vec<String>>),
    Focused {
        checks: Vec<Vec<String>>,
        focused: Vec<Vec<String>>,
    },
}

fn checks_json(checks: &[Vec<String>], focused: &[Vec<String>]) -> Option<String> {
    let stored = if focused.is_empty() {
        StoredChecks::Plain(checks.to_vec())
    } else {
        StoredChecks::Focused {
            checks: checks.to_vec(),
            focused: focused.to_vec(),
        }
    };
    serde_json::to_string(&stored).ok()
}

fn validate(row: &ProjectDefaultsRow) -> Result<(), ProjectDefaultsError> {
    if !MODES.contains(&row.mode.as_str()) {
        return Err(ProjectDefaultsError::UnknownMode);
    }
    if row.cloud_execution && ProjectMode::parse(&row.mode) == Some(ProjectMode::LocalOnly) {
        return Err(ProjectDefaultsError::CloudNeedsPullRequestMode);
    }
    if !MERGE_METHODS.contains(&row.merge_method.as_str()) {
        return Err(ProjectDefaultsError::UnknownMergeMethod);
    }
    if matches!(&row.base_branch, Some(value) if !valid_text(value, 1..=100)) {
        return Err(ProjectDefaultsError::BaseBranch);
    }
    if matches!(&row.branch_prefix, Some(value) if !valid_text(value, 2..=64)) {
        return Err(ProjectDefaultsError::BranchPrefix);
    }
    if matches!(&row.rules, Some(value) if validate_rules(value).is_err()) {
        return Err(ProjectDefaultsError::Rules);
    }
    validate_checks(&row.checks, &row.focused_checks)
}

impl SqliteStore {
    /// The stored defaults of a project, or `None` when the user has set none. Writes nothing.
    pub fn project_defaults(
        &self,
        project_id: &str,
    ) -> Result<Option<ProjectDefaultsRow>, StoreError> {
        let project_id = project_id.to_owned();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            read_row(&mut connection, &project_id).await
        })
    }

    /// Reads saved defaults, falling back to local-only settings rather than effective defaults.
    pub fn project_defaults_or_local(
        &self,
        project_id: &str,
    ) -> Result<ProjectDefaultsRow, StoreError> {
        Ok(self
            .project_defaults(project_id)?
            .unwrap_or_else(|| ProjectDefaultsRow::local(project_id)))
    }

    /// Effective defaults, including unsaved repositories, in project identifier order.
    pub fn list_project_defaults(&self) -> Result<Vec<ProjectDefaultsRow>, StoreError> {
        self.call(|pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe to assert: a constant list of column names.
                "SELECT {COLUMNS} FROM effective_project_defaults \
                 WHERE updated_at != '' OR mode != 'local-only' ORDER BY project_id"
            )))
            .fetch_all(&pool)
            .await?;
            rows.iter().map(decode_row).collect()
        })
    }

    /// The defaults of a registered project, including the defaults for an unsaved repository.
    pub fn effective_project_defaults(
        &self,
        project_id: &str,
    ) -> Result<Option<ProjectDefaultsRow>, StoreError> {
        let project_id = project_id.to_owned();
        self.call_read(move |pool| async move {
            let mut connection = pool.acquire().await?;
            read_effective_row(&mut connection, &project_id).await
        })
    }

    /// Writes the whole row, creating it or replacing it, and bumps `updated_at`. A project
    /// that is not registered fails with `RecordNotFound`; a bad value fails with an
    /// `InvalidInput` I/O error carrying a [`ProjectDefaultsError`], before anything is written.
    pub fn set_project_defaults(&self, row: &ProjectDefaultsRow) -> Result<(), StoreError> {
        validate(row)?;
        let checks =
            checks_json(&row.checks, &row.focused_checks).ok_or(ProjectDefaultsError::Checks)?;
        let row = row.clone();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_project(&mut transaction, &row.project_id).await?;
            sqlx::query(
                "INSERT INTO project_defaults \
                 (project_id, mode, base_branch, branch_prefix, checks_json, merge_method, agent, rules, cloud_execution) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(project_id) DO UPDATE SET mode = excluded.mode, \
                 base_branch = excluded.base_branch, branch_prefix = excluded.branch_prefix, \
                 checks_json = excluded.checks_json, merge_method = excluded.merge_method, \
                 agent = excluded.agent, cloud_execution = excluded.cloud_execution, \
                 rules = excluded.rules, updated_at = CURRENT_TIMESTAMP",
            )
            .bind(&row.project_id)
            .bind(&row.mode)
            .bind(&row.base_branch)
            .bind(&row.branch_prefix)
            .bind(checks)
            .bind(&row.merge_method)
            .bind(&row.agent)
            .bind(&row.rules)
            .bind(row.cloud_execution)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Changes only the defaults named in `patch`, building on the effective defaults if
    /// no row has been saved. An empty patch writes nothing.
    pub fn update_project_defaults(
        &self,
        project_id: &str,
        patch: &ProjectDefaultsPatch,
    ) -> Result<ProjectDefaultsRow, StoreError> {
        if *patch == ProjectDefaultsPatch::default() {
            return Ok(self
                .effective_project_defaults(project_id)?
                .unwrap_or_else(|| ProjectDefaultsRow::local(project_id)));
        }
        let project_id = project_id.to_owned();
        let patch = patch.clone();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_project(&mut transaction, &project_id).await?;
            let mut merged = read_effective_row(&mut transaction, &project_id)
                .await?
                .ok_or_else(|| corrupt("the effective project defaults are missing".to_owned()))?;
            let mut named: Vec<(&'static str, Option<String>)> = Vec::new();
            if let Some(mode) = patch.mode {
                merged.mode.clone_from(&mode);
                if merged.updated_at.is_empty() && mode == ProjectMode::LocalOnly.as_str() {
                    merged.cloud_execution = false;
                }
                named.push(("mode", Some(mode)));
            }
            if let Some(base_branch) = patch.base_branch {
                merged.base_branch.clone_from(&base_branch);
                named.push(("base_branch", base_branch));
            }
            if let Some(branch_prefix) = patch.branch_prefix {
                merged.branch_prefix.clone_from(&branch_prefix);
                named.push(("branch_prefix", branch_prefix));
            }
            if let Some(checks) = patch.checks {
                merged
                    .focused_checks
                    .retain(|focused| checks.contains(focused));
                let json = checks_json(&checks, &merged.focused_checks)
                    .ok_or(ProjectDefaultsError::Checks)?;
                merged.checks = checks;
                named.push(("checks_json", Some(json)));
            }
            if let Some(method) = patch.merge_method {
                merged.merge_method.clone_from(&method);
                named.push(("merge_method", Some(method)));
            }
            if let Some(rules) = patch.rules {
                merged.rules.clone_from(&rules);
                named.push(("rules", rules));
            }
            validate(&merged)?;

            // The row exists with its defaults before the named columns are set.
            sqlx::query(
                "INSERT INTO project_defaults (project_id, mode, cloud_execution, checks_json) \
                 SELECT project_id, ?, ?, checks_json FROM effective_project_defaults \
                 WHERE project_id = ? ON CONFLICT DO NOTHING",
            )
            .bind(&merged.mode)
            .bind(merged.cloud_execution)
            .bind(&project_id)
            .execute(&mut *transaction)
            .await?;
            let assignments = named
                .iter()
                .map(|(column, _)| format!("{column} = ?"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "UPDATE project_defaults SET {assignments}, updated_at = CURRENT_TIMESTAMP \
                 WHERE project_id = ?"
            );
            // Safe to assert: `assignments` is built only from the fixed column names above, and
            // every value is bound.
            let mut update = sqlx::query(sqlx::AssertSqlSafe(sql));
            for (_, value) in &named {
                update = update.bind(value.clone());
            }
            update.bind(&project_id).execute(&mut *transaction).await?;
            let saved = read_row(&mut transaction, &project_id)
                .await?
                .ok_or_else(|| corrupt("the project defaults row is missing".to_owned()))?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// Puts a project's defaults back to the local defaults. The row stays, because a row is
    /// never deleted. A project with no row is left with none.
    pub fn reset_project_defaults(&self, project_id: &str) -> Result<(), StoreError> {
        let project_id = project_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "UPDATE project_defaults SET mode = 'local-only', base_branch = NULL, \
                 branch_prefix = NULL, checks_json = '[]', merge_method = 'squash', cloud_execution = 0, \
                 cloud_overflow = 1, \
                 rules = NULL, updated_at = CURRENT_TIMESTAMP WHERE project_id = ?",
            )
            .bind(&project_id)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Sets whether a project consents to cloud overflow (DPES-1296). The cloud grant (`cloud_execution`) still decides
    /// whether any of its tasks may be placed on the cloud; this consent is separate.
    pub fn set_cloud_overflow(&self, project_id: &str, enabled: bool) -> Result<(), StoreError> {
        let project_id = project_id.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_project(&mut transaction, &project_id).await?;
            sqlx::query(
                "INSERT INTO project_defaults (project_id, mode, cloud_execution, checks_json) \
                 SELECT project_id, mode, cloud_execution, checks_json FROM effective_project_defaults \
                 WHERE project_id = ? ON CONFLICT DO NOTHING",
            )
            .bind(&project_id)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "UPDATE project_defaults SET cloud_overflow = ?, updated_at = CURRENT_TIMESTAMP WHERE project_id = ?",
            )
            .bind(i64::from(enabled))
            .bind(&project_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Reads whether a project consents to cloud overflow (DPES-1296). Defaults to `true` when the project has no row.
    pub fn cloud_overflow(&self, project_id: &str) -> Result<bool, StoreError> {
        let project_id = project_id.to_owned();
        self.call(move |pool| async move {
            let value: Option<i64> = sqlx::query_scalar(
                "SELECT cloud_overflow FROM project_defaults WHERE project_id = ?",
            )
            .bind(&project_id)
            .fetch_optional(&pool)
            .await?;
            Ok(value.map_or(true, |flag| flag != 0))
        })
    }
}

async fn require_project(
    connection: &mut SqliteConnection,
    project_id: &str,
) -> Result<(), StoreError> {
    let found = sqlx::query_scalar::<_, i64>("SELECT 1 FROM projects WHERE id = ?")
        .bind(project_id)
        .fetch_optional(connection)
        .await?;
    match found {
        Some(_) => Ok(()),
        None => Err(StoreError::RecordNotFound {
            entity: "project",
            id: project_id.to_owned(),
        }),
    }
}

async fn read_row(
    connection: &mut SqliteConnection,
    project_id: &str,
) -> Result<Option<ProjectDefaultsRow>, StoreError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        // Safe to assert: a constant list of column names.
        "SELECT {COLUMNS} FROM project_defaults WHERE project_id = ?"
    )))
    .bind(project_id)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(decode_row).transpose()
}

async fn read_effective_row(
    connection: &mut SqliteConnection,
    project_id: &str,
) -> Result<Option<ProjectDefaultsRow>, StoreError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM effective_project_defaults WHERE project_id = ?"
    )))
    .bind(project_id)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(decode_row).transpose()
}

fn decode_row(row: &sqlx::sqlite::SqliteRow) -> Result<ProjectDefaultsRow, StoreError> {
    let checks_text: String = row.try_get("checks_json")?;
    let stored: StoredChecks = serde_json::from_str(&checks_text)
        .map_err(|_| corrupt("the stored project checks are not valid".to_owned()))?;
    let (checks, focused_checks) = match stored {
        StoredChecks::Plain(checks) => (checks, Vec::new()),
        StoredChecks::Focused { checks, focused } => (checks, focused),
    };
    Ok(ProjectDefaultsRow {
        project_id: row.try_get("project_id")?,
        mode: row.try_get("mode")?,
        base_branch: row.try_get("base_branch")?,
        branch_prefix: row.try_get("branch_prefix")?,
        checks,
        focused_checks,
        merge_method: row.try_get("merge_method")?,
        cloud_execution: row.try_get("cloud_execution")?,
        agent: row.try_get("agent")?,
        rules: row.try_get("rules")?,
        updated_at: crate::instant::instant(&row, "updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::Project;

    fn refusal(error: &StoreError) -> Option<ProjectDefaultsError> {
        match error {
            StoreError::Io(cause) if cause.kind() == io::ErrorKind::InvalidInput => cause
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ProjectDefaultsError>())
                .copied(),
            _ => None,
        }
    }

    #[test]
    fn project_rules_can_be_set_cleared_and_validated() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        store
            .register_project(&Project {
                id: "p1".to_owned(),
                root_path: "/work/p1".to_owned(),
                settings: serde_json::json!({}),
            })
            .unwrap();

        assert_eq!(store.project_defaults_or_local("p1").unwrap().rules, None);

        let updated = store
            .update_project_defaults(
                "p1",
                &ProjectDefaultsPatch {
                    rules: Some(Some("Always run tests.".to_owned())),
                    ..ProjectDefaultsPatch::default()
                },
            )
            .unwrap();
        assert_eq!(updated.rules.as_deref(), Some("Always run tests."));

        for bad in ["", "bad\0rule", &"x".repeat(4097)] {
            let error = store
                .update_project_defaults(
                    "p1",
                    &ProjectDefaultsPatch {
                        rules: Some(Some(bad.to_owned())),
                        ..ProjectDefaultsPatch::default()
                    },
                )
                .unwrap_err();
            assert_eq!(refusal(&error), Some(ProjectDefaultsError::Rules));
        }
        assert_eq!(
            store
                .project_defaults("p1")
                .unwrap()
                .unwrap()
                .rules
                .as_deref(),
            Some("Always run tests.")
        );

        let cleared = store
            .update_project_defaults(
                "p1",
                &ProjectDefaultsPatch {
                    rules: Some(None),
                    ..ProjectDefaultsPatch::default()
                },
            )
            .unwrap();
        assert_eq!(cleared.rules, None);
    }

    #[test]
    fn cloud_execution_needs_a_pull_request_mode() {
        let mut row = ProjectDefaultsRow::local("p1");
        row.cloud_execution = true;
        assert_eq!(
            validate(&row),
            Err(ProjectDefaultsError::CloudNeedsPullRequestMode)
        );
        row.mode = "direct-pr".to_owned();
        assert_eq!(validate(&row), Ok(()));
    }
}
