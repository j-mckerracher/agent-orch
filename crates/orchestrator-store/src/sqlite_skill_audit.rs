//! The record of skill installs and uninstalls (DPES-940, migration 0130). The table is
//! append-only: the schema refuses an update or a delete, and reads return the newest rows first.

use sqlx::sqlite::SqliteRow;
use sqlx::Row;

use crate::{SqliteStore, StoreError};

const COLUMNS: &str = "sequence, event, name, root_id, path, source_kind, source, commit_sha, \
    digest, replaced, root_created, at_ms";

/// One install or uninstall. `sequence` is assigned when a row is appended and read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillAuditRow {
    pub sequence: i64,
    /// `install` or `uninstall`.
    pub event: String,
    pub name: String,
    pub root_id: String,
    pub path: String,
    /// `folder` or `git`.
    pub source_kind: String,
    pub source: String,
    /// The full commit SHA of a git source.
    pub commit: Option<String>,
    pub digest: String,
    /// The install replaced a folder that was already there.
    pub replaced: bool,
    /// The install created its root folder, so the matching uninstall may remove it once empty.
    pub root_created: bool,
    pub at_ms: i64,
}

impl SqliteStore {
    /// Appends one row. The caller supplies `at_ms`; the store reads no clock.
    pub fn append_skill_audit(&self, row: &SkillAuditRow) -> Result<(), StoreError> {
        self.append_skill_audits(std::slice::from_ref(row))
    }

    /// Appends `rows` in one transaction, so either every row is recorded or none is.
    pub fn append_skill_audits(&self, rows: &[SkillAuditRow]) -> Result<(), StoreError> {
        let rows = rows.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            for row in rows {
                sqlx::query(
                    "INSERT INTO skill_audit (event, name, root_id, path, source_kind, source, \
                     commit_sha, digest, replaced, root_created, at_ms) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(row.event)
                .bind(row.name)
                .bind(row.root_id)
                .bind(row.path)
                .bind(row.source_kind)
                .bind(row.source)
                .bind(row.commit)
                .bind(row.digest)
                .bind(i64::from(row.replaced))
                .bind(i64::from(row.root_created))
                .bind(row.at_ms)
                .execute(&mut *transaction)
                .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The newest `limit` rows, newest first.
    pub fn skill_audit_history(&self, limit: usize) -> Result<Vec<SkillAuditRow>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM skill_audit ORDER BY sequence DESC LIMIT ?"
            )))
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            Ok(rows.iter().map(read_row).collect::<Result<_, _>>()?)
        })
    }

    /// The newest row of every path that has one.
    pub fn latest_skill_audit_by_path(&self) -> Result<Vec<SkillAuditRow>, StoreError> {
        self.call(|pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM skill_audit AS a WHERE sequence = \
                 (SELECT MAX(sequence) FROM skill_audit AS b WHERE b.path = a.path)"
            )))
            .fetch_all(&pool)
            .await?;
            Ok(rows.iter().map(read_row).collect::<Result<_, _>>()?)
        })
    }

    /// The newest row for `path`, when the path has one.
    pub fn latest_skill_audit_for_path(
        &self,
        path: &str,
    ) -> Result<Option<SkillAuditRow>, StoreError> {
        let path = path.to_owned();
        self.call(move |pool| async move {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM skill_audit WHERE path = ? ORDER BY sequence DESC LIMIT 1"
            )))
            .bind(path)
            .fetch_optional(&pool)
            .await?;
            Ok(row.as_ref().map(read_row).transpose()?)
        })
    }
}

fn read_row(row: &SqliteRow) -> Result<SkillAuditRow, sqlx::Error> {
    Ok(SkillAuditRow {
        sequence: row.try_get("sequence")?,
        event: row.try_get("event")?,
        name: row.try_get("name")?,
        root_id: row.try_get("root_id")?,
        path: row.try_get("path")?,
        source_kind: row.try_get("source_kind")?,
        source: row.try_get("source")?,
        commit: row.try_get("commit_sha")?,
        digest: row.try_get("digest")?,
        replaced: row.try_get::<i64, _>("replaced")? == 1,
        root_created: row.try_get::<i64, _>("root_created")? == 1,
        at_ms: row.try_get("at_ms")?,
    })
}
