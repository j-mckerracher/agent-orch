//! SQLite persistence for direct MCP server definitions (migration 0126).
//!
//! A row is created once with its name, scope and transport. Only `enabled` and `updated_at_ms`
//! change afterwards, and a removed row is gone. The store reads no clock: callers pass `now_ms`.

use std::fmt;
use std::io;

use orchestrator_core::mcp_server::{
    McpServerRecord, McpServerRefusal, McpServerScope, McpServerSpec, McpTransport,
};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::sqlite_conversations::corrupt;
use crate::{SqliteStore, StoreError};

const COLUMNS: &str =
    "id, name, scope_kind, project_code, config_json, enabled, created_at_ms, updated_at_ms";

/// Why the store refused an MCP server operation. Carried inside `StoreError::Io`
/// (`InvalidInput`); [`McpServerStoreError::of`] extracts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpServerStoreError {
    Invalid(McpServerRefusal),
    BadInput,
    DuplicateName,
    IdInUse,
    NotFound,
}

impl fmt::Display for McpServerStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "mcp server refused: {}", reason.code()),
            Self::BadInput => f.write_str("mcp server id or timestamp is malformed"),
            Self::DuplicateName => f.write_str("this name already exists in this scope"),
            Self::IdInUse => f.write_str("this id has a different mcp server definition"),
            Self::NotFound => f.write_str("no mcp server has this id"),
        }
    }
}

impl std::error::Error for McpServerStoreError {}

impl From<McpServerStoreError> for StoreError {
    fn from(error: McpServerStoreError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

impl McpServerStoreError {
    pub fn of(error: &StoreError) -> Option<Self> {
        match error {
            StoreError::Io(cause) if cause.kind() == io::ErrorKind::InvalidInput => cause
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<Self>())
                .copied(),
            _ => None,
        }
    }
}

impl SqliteStore {
    /// Validates `spec` and stores it under `id`. Returns the stored record and whether this call
    /// created it. Replaying `id` with the same name, scope and transport returns the stored record
    /// unchanged: `enabled` changes through [`Self::set_mcp_server_enabled`], so it is not part of
    /// the definition. A different definition under a used `id` is `IdInUse`; another id already
    /// holding the name in this scope is `DuplicateName`.
    pub fn create_mcp_server(
        &self,
        id: &str,
        spec: &McpServerSpec,
        now_ms: u64,
    ) -> Result<(McpServerRecord, bool), StoreError> {
        spec.validate().map_err(McpServerStoreError::Invalid)?;
        if !(1..=120).contains(&id.chars().count()) {
            return Err(McpServerStoreError::BadInput.into());
        }
        let now = to_i64(now_ms)?;
        let config_json = serde_json::to_string(&spec.transport)?;
        let id = id.to_owned();
        let spec = spec.clone();
        self.call(move |pool| async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            if let Some(stored) = read_mcp_server(&mut tx, &id).await? {
                if same_definition(&stored, &spec) {
                    return Ok((stored, false));
                }
                return Err(McpServerStoreError::IdInUse.into());
            }
            let taken: Option<String> = sqlx::query_scalar(
                "SELECT id FROM mcp_servers WHERE name = ? AND scope_kind = ? AND project_code = ?",
            )
            .bind(&spec.name)
            .bind(spec.scope.kind_str())
            .bind(spec.scope.project_code().unwrap_or_default())
            .fetch_optional(&mut *tx)
            .await?;
            if taken.is_some() {
                return Err(McpServerStoreError::DuplicateName.into());
            }
            sqlx::query(
                "INSERT INTO mcp_servers (id, name, scope_kind, project_code, transport_kind, \
                 config_json, enabled, created_at_ms, updated_at_ms) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(&spec.name)
            .bind(spec.scope.kind_str())
            .bind(spec.scope.project_code().unwrap_or_default())
            .bind(spec.transport.kind_str())
            .bind(&config_json)
            .bind(spec.enabled)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            let record = McpServerRecord {
                id,
                name: spec.name,
                transport: spec.transport,
                scope: spec.scope,
                enabled: spec.enabled,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            Ok((record, true))
        })
    }

    /// Every MCP server, oldest first and then by name.
    pub fn list_mcp_servers(&self) -> Result<Vec<McpServerRecord>, StoreError> {
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM mcp_servers ORDER BY created_at_ms ASC, name ASC"
            )))
            .fetch_all(&pool)
            .await?;
            rows.iter().map(mcp_server_from_row).collect()
        })
    }

    /// The servers a launch for `project_code` runs (`None` for no project): enabled machine
    /// servers, plus enabled servers of that project. An enabled project server replaces the
    /// machine server of the same name; a disabled one does not. Ordered by name.
    pub fn active_mcp_servers_for(
        &self,
        project_code: Option<&str>,
    ) -> Result<Vec<McpServerRecord>, StoreError> {
        // No project has an empty code, so a launch without a project matches machine servers only.
        let project = project_code.unwrap_or_default().to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM mcp_servers AS server \
                 WHERE server.enabled = 1 \
                   AND ((server.scope_kind = 'project' AND server.project_code = ?) \
                        OR (server.scope_kind = 'machine' AND NOT EXISTS ( \
                            SELECT 1 FROM mcp_servers AS other \
                            WHERE other.enabled = 1 AND other.scope_kind = 'project' \
                              AND other.project_code = ? AND other.name = server.name))) \
                 ORDER BY server.name ASC"
            )))
            .bind(&project)
            .bind(&project)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(mcp_server_from_row).collect()
        })
    }

    /// Turns a stored MCP server on or off. `NotFound` if no server has `id`.
    pub fn set_mcp_server_enabled(
        &self,
        id: &str,
        enabled: bool,
        now_ms: u64,
    ) -> Result<McpServerRecord, StoreError> {
        let at = to_i64(now_ms)?;
        let id = id.to_owned();
        self.call(move |pool| async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let mut stored = read_mcp_server(&mut tx, &id)
                .await?
                .ok_or(McpServerStoreError::NotFound)?;
            sqlx::query("UPDATE mcp_servers SET enabled = ?, updated_at_ms = ? WHERE id = ?")
                .bind(enabled)
                .bind(at)
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            stored.enabled = enabled;
            stored.updated_at_ms = now_ms;
            Ok(stored)
        })
    }

    /// Deletes a stored MCP server. Returns `false` if no server has `id`.
    pub fn remove_mcp_server(&self, id: &str) -> Result<bool, StoreError> {
        let id = id.to_owned();
        self.call(move |pool| async move {
            let removed = sqlx::query("DELETE FROM mcp_servers WHERE id = ?")
                .bind(&id)
                .execute(&pool)
                .await?
                .rows_affected();
            Ok(removed > 0)
        })
    }
}

fn to_i64(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| McpServerStoreError::BadInput.into())
}

fn to_u64(row: &SqliteRow, column: &str) -> Result<u64, StoreError> {
    let raw: i64 = row.try_get(column)?;
    u64::try_from(raw).map_err(|_| corrupt(format!("mcp server {column} is negative")))
}

fn same_definition(stored: &McpServerRecord, spec: &McpServerSpec) -> bool {
    stored.name == spec.name && stored.scope == spec.scope && stored.transport == spec.transport
}

async fn read_mcp_server(
    connection: &mut SqliteConnection,
    id: &str,
) -> Result<Option<McpServerRecord>, StoreError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM mcp_servers WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(&mut *connection)
    .await?;
    row.as_ref().map(mcp_server_from_row).transpose()
}

fn mcp_server_from_row(row: &SqliteRow) -> Result<McpServerRecord, StoreError> {
    let scope_kind: String = row.try_get("scope_kind")?;
    let project_code: String = row.try_get("project_code")?;
    let scope = McpServerScope::from_parts(&scope_kind, &project_code)
        .ok_or_else(|| corrupt(format!("invalid mcp server scope {scope_kind:?}")))?;
    let config_json: String = row.try_get("config_json")?;
    let transport: McpTransport = serde_json::from_str(&config_json)?;
    Ok(McpServerRecord {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        transport,
        scope,
        enabled: row.try_get("enabled")?,
        created_at_ms: to_u64(row, "created_at_ms")?,
        updated_at_ms: to_u64(row, "updated_at_ms")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::mcp_server::McpKeyValue;
    use tempfile::TempDir;

    const PROJECT: &str = "p-12345678";

    fn store() -> (TempDir, SqliteStore) {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::new(&dir.path().join("state.sqlite")).unwrap();
        (dir, store)
    }

    fn spec(name: &str, scope: McpServerScope) -> McpServerSpec {
        McpServerSpec {
            name: name.to_owned(),
            transport: McpTransport::Http {
                url: "https://mcp.example.com/v1/mcp".to_owned(),
                headers: Vec::new(),
            },
            scope,
            enabled: true,
        }
    }

    fn machine(name: &str) -> McpServerSpec {
        spec(name, McpServerScope::Machine)
    }

    fn project(name: &str) -> McpServerSpec {
        spec(
            name,
            McpServerScope::Project {
                id: PROJECT.to_owned(),
            },
        )
    }

    #[test]
    fn create_replays_the_same_definition_and_refuses_another_under_the_same_id() {
        let (_dir, store) = store();
        let first = machine("atlassian");
        let (created, was_created) = store.create_mcp_server("mcp-1", &first, 1_000).unwrap();
        assert!(was_created);
        assert_eq!(
            (created.created_at_ms, created.updated_at_ms),
            (1_000, 1_000)
        );

        let mut replay = first.clone();
        replay.enabled = false;
        assert_eq!(
            store.create_mcp_server("mcp-1", &replay, 2_000).unwrap(),
            (created, false)
        );

        let mut other = first;
        other.transport = McpTransport::Sse {
            url: "https://mcp.example.com/sse".to_owned(),
            headers: Vec::new(),
        };
        let err = store.create_mcp_server("mcp-1", &other, 2_000).unwrap_err();
        assert_eq!(
            McpServerStoreError::of(&err),
            Some(McpServerStoreError::IdInUse)
        );
    }

    #[test]
    fn a_name_is_unique_within_its_scope_but_may_repeat_across_scopes() {
        let (_dir, store) = store();
        store
            .create_mcp_server("mcp-1", &machine("atlassian"), 1)
            .unwrap();
        let err = store
            .create_mcp_server("mcp-2", &machine("atlassian"), 2)
            .unwrap_err();
        assert_eq!(
            McpServerStoreError::of(&err),
            Some(McpServerStoreError::DuplicateName)
        );
        assert!(
            store
                .create_mcp_server("mcp-3", &project("atlassian"), 3)
                .unwrap()
                .1
        );
    }

    #[test]
    fn an_invalid_definition_is_refused_and_nothing_is_stored() {
        let (_dir, store) = store();
        let err = store
            .create_mcp_server("mcp-1", &machine("MCAO"), 1)
            .unwrap_err();
        assert_eq!(
            McpServerStoreError::of(&err),
            Some(McpServerStoreError::Invalid(McpServerRefusal::ReservedName))
        );
        assert!(store.list_mcp_servers().unwrap().is_empty());
    }

    #[test]
    fn list_is_oldest_first_then_by_name_and_keeps_launch_values() {
        let (_dir, store) = store();
        let mut local = machine("local");
        local.transport = McpTransport::Stdio {
            command: "npx".to_owned(),
            args: vec!["-y".to_owned(), "@example/server".to_owned()],
            env: vec![McpKeyValue {
                name: "API_TOKEN".to_owned(),
                value: "secret".to_owned(),
            }],
        };
        store
            .create_mcp_server("mcp-b", &machine("beta"), 5)
            .unwrap();
        store.create_mcp_server("mcp-c", &local, 1).unwrap();
        store
            .create_mcp_server("mcp-a", &machine("alpha"), 5)
            .unwrap();
        let listed = store.list_mcp_servers().unwrap();
        let names: Vec<&str> = listed.iter().map(|server| server.name.as_str()).collect();
        assert_eq!(names, ["local", "alpha", "beta"]);
        assert_eq!(listed[0].transport, local.transport);
    }

    #[test]
    fn active_servers_are_enabled_machine_servers_and_the_projects_own() {
        let (_dir, store) = store();
        let mut disabled = machine("off");
        disabled.enabled = false;
        store
            .create_mcp_server("mcp-1", &machine("shared"), 1)
            .unwrap();
        store
            .create_mcp_server("mcp-2", &project("shared"), 2)
            .unwrap();
        store.create_mcp_server("mcp-3", &disabled, 3).unwrap();
        store
            .create_mcp_server("mcp-4", &machine("global"), 4)
            .unwrap();
        let elsewhere = spec(
            "elsewhere",
            McpServerScope::Project {
                id: "p-87654321".to_owned(),
            },
        );
        store.create_mcp_server("mcp-5", &elsewhere, 5).unwrap();

        let active = |code: Option<&str>| -> Vec<(String, &'static str)> {
            store
                .active_mcp_servers_for(code)
                .unwrap()
                .into_iter()
                .map(|server| (server.name, server.scope.kind_str()))
                .collect()
        };
        let named = |name: &str, kind: &'static str| (name.to_owned(), kind);
        assert_eq!(
            active(Some(PROJECT)),
            [named("global", "machine"), named("shared", "project")]
        );
        assert_eq!(
            active(None),
            [named("global", "machine"), named("shared", "machine")]
        );
        assert_eq!(
            active(Some("p-87654321")),
            [
                named("elsewhere", "project"),
                named("global", "machine"),
                named("shared", "machine"),
            ]
        );
    }

    #[test]
    fn a_disabled_project_server_does_not_hide_the_machine_server_of_its_name() {
        let (_dir, store) = store();
        store
            .create_mcp_server("mcp-1", &machine("shared"), 1)
            .unwrap();
        store
            .create_mcp_server("mcp-2", &project("shared"), 2)
            .unwrap();
        store.set_mcp_server_enabled("mcp-2", false, 3).unwrap();
        let ids: Vec<String> = store
            .active_mcp_servers_for(Some(PROJECT))
            .unwrap()
            .into_iter()
            .map(|server| server.id)
            .collect();
        assert_eq!(ids, ["mcp-1"]);
    }

    #[test]
    fn set_enabled_changes_only_the_flag_and_timestamp_and_rejects_unknown_ids() {
        let (_dir, store) = store();
        let (created, _) = store
            .create_mcp_server("mcp-1", &machine("atlassian"), 1_000)
            .unwrap();
        let disabled = store.set_mcp_server_enabled("mcp-1", false, 2_000).unwrap();
        assert_eq!(
            disabled,
            McpServerRecord {
                enabled: false,
                updated_at_ms: 2_000,
                ..created
            }
        );
        assert_eq!(store.list_mcp_servers().unwrap(), vec![disabled]);
        let err = store
            .set_mcp_server_enabled("mcp-missing", true, 3_000)
            .unwrap_err();
        assert_eq!(
            McpServerStoreError::of(&err),
            Some(McpServerStoreError::NotFound)
        );
    }

    #[test]
    fn remove_reports_whether_a_server_was_deleted_and_frees_its_name() {
        let (_dir, store) = store();
        store
            .create_mcp_server("mcp-1", &machine("atlassian"), 1)
            .unwrap();
        assert!(store.remove_mcp_server("mcp-1").unwrap());
        assert!(!store.remove_mcp_server("mcp-1").unwrap());
        assert!(store.list_mcp_servers().unwrap().is_empty());
        assert!(
            store
                .create_mcp_server("mcp-2", &machine("atlassian"), 2)
                .unwrap()
                .1
        );
    }
}
