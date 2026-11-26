//! SQLite persistence for time-bound CLI permissions (migration 0083).
//!
//! A grant row is created once and never edited; only `revoked_at_ms` may be set once,
//! enforced by triggers. The store reads no clock: callers pass `now_ms`.

use std::fmt;
use std::io;

use orchestrator_core::cli_permission::{
    CliDuration, CliGrant, CliGrantRefusal, CliGrantScope, CliGrantTerms,
};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::sqlite_conversations::corrupt;
use crate::{SqliteStore, StoreError};

const COLUMNS: &str =
    "id, cli, scope_kind, project_code, duration, created_at_ms, expires_at_ms, revoked_at_ms";

/// Why the store refused a CLI permission operation. Carried inside `StoreError::Io`
/// (`InvalidInput`); [`CliPermissionStoreError::of`] extracts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliPermissionStoreError {
    Invalid(CliGrantRefusal),
    BadInput,
    IdInUse,
    NotFound,
}

impl fmt::Display for CliPermissionStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "cli permission terms refused: {}", reason.code()),
            Self::BadInput => f.write_str("cli permission id or timestamp is malformed"),
            Self::IdInUse => f.write_str("a cli permission with this id has different terms"),
            Self::NotFound => f.write_str("no cli permission has this id"),
        }
    }
}

impl std::error::Error for CliPermissionStoreError {}

impl From<CliPermissionStoreError> for StoreError {
    fn from(error: CliPermissionStoreError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

impl CliPermissionStoreError {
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
    /// Validates `terms` and inserts a CLI grant. Idempotent when `id` already exists with
    /// matching terms; returns [`CliPermissionStoreError::IdInUse`] if `id` exists with
    /// different terms.
    pub fn create_cli_grant(
        &self,
        id: &str,
        terms: &CliGrantTerms,
        now_ms: u64,
    ) -> Result<CliGrant, StoreError> {
        terms
            .validate_terms()
            .map_err(CliPermissionStoreError::Invalid)?;
        if !(1..=120).contains(&id.chars().count()) {
            return Err(StoreError::from(CliPermissionStoreError::BadInput));
        }
        let created = to_i64(now_ms)?;
        let expires = terms.expires_at_ms(now_ms).map(to_i64).transpose()?;
        let id = id.to_owned();
        let terms = terms.clone();
        self.call(move |pool| async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            if let Some(stored) = read_cli_grant(&mut tx, &id).await? {
                if same_terms(&stored, &terms) {
                    return Ok(stored);
                }
                return Err(StoreError::from(CliPermissionStoreError::IdInUse));
            }
            sqlx::query(
                "INSERT INTO cli_permissions (id, cli, scope_kind, project_code, duration, \
                 created_at_ms, expires_at_ms) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(&terms.cli)
            .bind(terms.scope.kind_str())
            .bind(terms.scope.project_code())
            .bind(terms.duration.as_str())
            .bind(created)
            .bind(expires)
            .execute(&mut *tx)
            .await?;
            let saved = read_cli_grant(&mut tx, &id)
                .await?
                .ok_or_else(|| corrupt("the cli permission just written is missing".to_owned()))?;
            tx.commit().await?;
            Ok(saved)
        })
    }

    /// Revokes a CLI grant once at `now_ms`. Returns `Ok(None)` when no grant has `id`.
    /// Idempotent if already revoked (returns the existing row unchanged).
    pub fn revoke_cli_grant(&self, id: &str, now_ms: u64) -> Result<Option<CliGrant>, StoreError> {
        let at = to_i64(now_ms)?;
        let id = id.to_owned();
        self.call(move |pool| async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(stored) = read_cli_grant(&mut tx, &id).await? else {
                return Ok(None);
            };
            if stored.revoked_at_ms.is_some() {
                return Ok(Some(stored));
            }
            // Clamp to created_at_ms so a lagging caller clock still satisfies the CHECK constraint.
            let revoked_at = at.max(to_i64(stored.created_at_ms)?);
            sqlx::query(
                "UPDATE cli_permissions SET revoked_at_ms = ? WHERE id = ? AND revoked_at_ms IS NULL",
            )
            .bind(revoked_at)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            let saved = read_cli_grant(&mut tx, &id)
                .await?
                .ok_or_else(|| corrupt("the cli permission just revoked is missing".to_owned()))?;
            tx.commit().await?;
            Ok(Some(saved))
        })
    }

    /// Lists CLI grants newest-first, up to `limit`. When `include_ended` is false, returns only
    /// grants that are not revoked and not expired at `now_ms`.
    pub fn list_cli_grants(
        &self,
        include_ended: bool,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<CliGrant>, StoreError> {
        let now = to_i64(now_ms)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let filter = if include_ended {
                ""
            } else {
                "WHERE revoked_at_ms IS NULL AND (expires_at_ms IS NULL OR expires_at_ms > ?) "
            };
            let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM cli_permissions {filter}\
                 ORDER BY created_at_ms DESC, rowid DESC LIMIT ?"
            )));
            if !include_ended {
                query = query.bind(now);
            }
            let rows = query.bind(limit).fetch_all(&pool).await?;
            rows.iter().map(cli_grant_from_row).collect()
        })
    }

    /// Active CLI grants covering a launch context at `now_ms`: all active machine-scoped grants
    /// plus, when `project_code` is `Some`, active grants scoped to that project.
    pub fn active_cli_grants_for(
        &self,
        project_code: Option<&str>,
        now_ms: u64,
    ) -> Result<Vec<CliGrant>, StoreError> {
        let now = to_i64(now_ms)?;
        let project_code = project_code.map(str::to_owned);
        self.call(move |pool| async move {
            let rows = match project_code {
                Some(code) => {
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "SELECT {COLUMNS} FROM cli_permissions \
                         WHERE revoked_at_ms IS NULL \
                           AND (expires_at_ms IS NULL OR expires_at_ms > ?) \
                           AND (scope_kind = 'machine' OR (scope_kind = 'project' AND project_code = ?)) \
                         ORDER BY created_at_ms DESC, rowid DESC"
                    )))
                    .bind(now)
                    .bind(code)
                    .fetch_all(&pool)
                    .await?
                }
                None => {
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "SELECT {COLUMNS} FROM cli_permissions \
                         WHERE revoked_at_ms IS NULL \
                           AND (expires_at_ms IS NULL OR expires_at_ms > ?) \
                           AND scope_kind = 'machine' \
                         ORDER BY created_at_ms DESC, rowid DESC"
                    )))
                    .bind(now)
                    .fetch_all(&pool)
                    .await?
                }
            };
            rows.iter().map(cli_grant_from_row).collect()
        })
    }
}

fn to_i64(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| CliPermissionStoreError::BadInput.into())
}

fn to_u64(row: &SqliteRow, column: &str) -> Result<u64, StoreError> {
    let raw: i64 = row.try_get(column)?;
    u64::try_from(raw).map_err(|_| corrupt(format!("cli permission {column} is negative")))
}

fn same_terms(stored: &CliGrant, terms: &CliGrantTerms) -> bool {
    stored.cli == terms.cli && stored.scope == terms.scope && stored.duration == terms.duration
}

async fn read_cli_grant(
    connection: &mut SqliteConnection,
    id: &str,
) -> Result<Option<CliGrant>, StoreError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM cli_permissions WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(&mut *connection)
    .await?;
    row.as_ref().map(cli_grant_from_row).transpose()
}

fn cli_grant_from_row(row: &SqliteRow) -> Result<CliGrant, StoreError> {
    let scope_kind: String = row.try_get("scope_kind")?;
    let project_code: Option<String> = row.try_get("project_code")?;
    let scope = CliGrantScope::from_parts(&scope_kind, project_code.as_deref())
        .ok_or_else(|| corrupt(format!("invalid cli permission scope {scope_kind:?}")))?;
    let duration_str: String = row.try_get("duration")?;
    let duration = CliDuration::parse(&duration_str)
        .ok_or_else(|| corrupt(format!("unknown cli permission duration {duration_str:?}")))?;
    let expires: Option<i64> = row.try_get("expires_at_ms")?;
    let revoked: Option<i64> = row.try_get("revoked_at_ms")?;
    Ok(CliGrant {
        id: row.try_get("id")?,
        cli: row.try_get("cli")?,
        scope,
        duration,
        created_at_ms: to_u64(row, "created_at_ms")?,
        expires_at_ms: expires
            .map(|v| {
                u64::try_from(v)
                    .map_err(|_| corrupt("cli permission expires_at_ms is negative".to_owned()))
            })
            .transpose()?,
        revoked_at_ms: revoked
            .map(|v| {
                u64::try_from(v)
                    .map_err(|_| corrupt("cli permission revoked_at_ms is negative".to_owned()))
            })
            .transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::cli_permission::CliGrantStatus;
    use tempfile::TempDir;

    fn store() -> (TempDir, SqliteStore) {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::new(&dir.path().join("state.sqlite")).unwrap();
        (dir, store)
    }

    #[test]
    fn create_timed_and_forever_grants_and_idempotency() {
        let (_dir, store) = store();
        let timed_terms = CliGrantTerms {
            cli: "gh".into(),
            scope: CliGrantScope::Machine,
            duration: CliDuration::OneHour,
        };
        let created = store
            .create_cli_grant("cli-1", &timed_terms, 1_000)
            .unwrap();
        assert_eq!(created.expires_at_ms, Some(1_000 + 3_600_000));
        assert_eq!(created.revoked_at_ms, None);

        // Repeat with same id + same terms is idempotent.
        let again = store
            .create_cli_grant("cli-1", &timed_terms, 2_000)
            .unwrap();
        assert_eq!(again, created);

        // Repeat with same id + different terms fails with IdInUse.
        let other = CliGrantTerms {
            cli: "aws".into(),
            scope: CliGrantScope::Machine,
            duration: CliDuration::OneHour,
        };
        let err = store.create_cli_grant("cli-1", &other, 2_000).unwrap_err();
        assert_eq!(
            CliPermissionStoreError::of(&err),
            Some(CliPermissionStoreError::IdInUse)
        );

        let forever_terms = CliGrantTerms {
            cli: "kubectl".into(),
            scope: CliGrantScope::Project {
                id: "p-12345678".into(),
            },
            duration: CliDuration::Forever,
        };
        let forever = store
            .create_cli_grant("cli-2", &forever_terms, 1_000)
            .unwrap();
        assert_eq!(forever.expires_at_ms, None);
    }

    #[test]
    fn active_filtering_by_scope_and_expiry_boundary() {
        let (_dir, store) = store();
        let start = 10_000;
        let exp = start + 3_600_000;

        store
            .create_cli_grant(
                "m-gh",
                &CliGrantTerms {
                    cli: "gh".into(),
                    scope: CliGrantScope::Machine,
                    duration: CliDuration::OneHour,
                },
                start,
            )
            .unwrap();
        store
            .create_cli_grant(
                "p1-aws",
                &CliGrantTerms {
                    cli: "aws".into(),
                    scope: CliGrantScope::Project {
                        id: "p-11111111".into(),
                    },
                    duration: CliDuration::Forever,
                },
                start,
            )
            .unwrap();
        store
            .create_cli_grant(
                "p2-az",
                &CliGrantTerms {
                    cli: "az".into(),
                    scope: CliGrantScope::Project {
                        id: "p-22222222".into(),
                    },
                    duration: CliDuration::Forever,
                },
                start,
            )
            .unwrap();

        // Just before expiry: machine + p1 active.
        let before = store
            .active_cli_grants_for(Some("p-11111111"), exp - 1)
            .unwrap();
        let ids: Vec<&str> = before.iter().map(|g| g.id.as_str()).collect();
        assert!(ids.contains(&"m-gh"));
        assert!(ids.contains(&"p1-aws"));
        assert!(!ids.contains(&"p2-az"));

        // Exactly at expiry: m-gh expired, only p1-aws remains.
        let at_exp = store
            .active_cli_grants_for(Some("p-11111111"), exp)
            .unwrap();
        let ids_at_exp: Vec<&str> = at_exp.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids_at_exp, vec!["p1-aws"]);

        // Without project_code: only machine-scoped active grants.
        let machine_only = store.active_cli_grants_for(None, exp - 1).unwrap();
        assert_eq!(machine_only.len(), 1);
        assert_eq!(machine_only[0].id, "m-gh");

        // list_cli_grants respects include_ended.
        let active_only = store.list_cli_grants(false, exp, 50).unwrap();
        assert_eq!(active_only.len(), 2);
        let all = store.list_cli_grants(true, exp, 50).unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn revoke_is_idempotent_and_triggers_enforce_immutability() {
        let (_dir, store) = store();
        assert_eq!(store.revoke_cli_grant("missing", 5_000).unwrap(), None);

        store
            .create_cli_grant(
                "cli-rev",
                &CliGrantTerms {
                    cli: "terraform".into(),
                    scope: CliGrantScope::Machine,
                    duration: CliDuration::OneDay,
                },
                1_000,
            )
            .unwrap();

        let revoked = store.revoke_cli_grant("cli-rev", 2_000).unwrap().unwrap();
        assert_eq!(revoked.revoked_at_ms, Some(2_000));
        assert_eq!(revoked.status(2_000), CliGrantStatus::Revoked);

        // Second revoke keeps original timestamp.
        let again = store.revoke_cli_grant("cli-rev", 9_000).unwrap().unwrap();
        assert_eq!(again.revoked_at_ms, Some(2_000));

        // Direct SQL attempts to mutate terms, re-revoke, or delete must fail via triggers.
        store
            .call(|pool| async move {
                assert!(
                    sqlx::query("UPDATE cli_permissions SET cli = 'gh' WHERE id = 'cli-rev'")
                        .execute(&pool)
                        .await
                        .is_err()
                );
                assert!(sqlx::query(
                    "UPDATE cli_permissions SET revoked_at_ms = NULL WHERE id = 'cli-rev'"
                )
                .execute(&pool)
                .await
                .is_err());
                assert!(
                    sqlx::query("DELETE FROM cli_permissions WHERE id = 'cli-rev'")
                        .execute(&pool)
                        .await
                        .is_err()
                );
                Ok(())
            })
            .unwrap();
    }
}
