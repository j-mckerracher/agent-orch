//! SQLite connection lifecycle for [`SqliteStore`].
//!
//! `SqliteStore::new` opens one SQLx pool connection, configures WAL, foreign
//! keys, and a five-second busy timeout, then applies embedded migrations.
//! Write calls run on one Tokio worker per handle. Read-only calls run on a separate
//! read-only WAL pool, so they never queue behind writes and can overlap them. SQLite
//! process transactions do not establish a power-loss durability guarantee.
//! Updated: 2026-12-10T08:46:39-08:00.

use std::future::Future;
use std::path::Path;
use std::sync::atomic::AtomicI64;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

use crate::StoreError;
use sqlx::migrate::Migrator;
use sqlx::{ConnectOptions, Connection};

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

type DbJob = Box<dyn FnOnce(&tokio::runtime::Runtime, &SqlitePool) + Send + 'static>;

/// A SQLite database that implements the synchronous [`crate::Store`] contract.
///
/// Register each task's project and any parent or dependency tasks before
/// creating that task. Foreign keys reject missing references.
///
/// Write calls on one handle run in order on its worker thread. Read-only calls run
/// concurrently on the handle's read-only pool. Separate handles use separate SQLite
/// connections and rely on SQLite's busy timeout to serialize writers. Dropping the
/// last handle closes its pools and joins its worker.
///
/// Updated: 2026-12-10T08:46:39-08:00.
pub struct SqliteStore {
    sender: Option<SyncSender<DbJob>>,
    worker: Option<JoinHandle<()>>,
    /// Runs read-only queries on `read_pool`. `drop` takes it to shut it down without blocking.
    read_runtime: Option<tokio::runtime::Runtime>,
    read_pool: SqlitePool,
    /// Where the next request-row sweep resumes (`release_finished_cloud_requests`). Kept in memory: after a restart
    /// the sweep starts from the first row.
    pub(crate) cloud_sweep_cursor: AtomicI64,
    /// The rowid boundary of the sweep pass in progress, or 0 when no pass is in progress.
    pub(crate) cloud_sweep_pass_end: AtomicI64,
}

impl SqliteStore {
    /// Opens a database file, creates its parent if needed, and applies migrations.
    ///
    /// A new parent directory is owner-only and so are the database, `-wal`
    /// and `-shm` files (0700/0600 on Unix, a protected owner-only DACL on
    /// Windows); existing files lose other users' access.
    pub fn new(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            if !parent.exists() {
                orchestrator_private_fs::create_private_dir(parent)?;
            }
        }
        // SQLite gives `-wal` and `-shm` the main file's mode, so the file must
        // be private before the first connection creates them.
        orchestrator_private_fs::create_private_file(path)?;

        let (sender, receiver) = mpsc::sync_channel(0);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let sidecars = [sidecar_path(path, "-wal"), sidecar_path(path, "-shm")];
        let write_path = path.to_path_buf();
        let worker = thread::Builder::new()
            .name("orchestrator-sqlite".to_owned())
            .spawn(move || run_worker(write_path, receiver, ready_sender))?;

        match ready_receiver
            .recv()
            .map_err(|_| StoreError::WorkerStopped)?
        {
            Ok(()) => {
                for sidecar in &sidecars {
                    orchestrator_private_fs::restrict_to_owner(sidecar)?;
                }
                let mut store = Self::open_read_only(path)?;
                store.sender = Some(sender);
                store.worker = Some(worker);
                Ok(store)
            }
            Err(error) => {
                drop(sender);
                let _ = worker.join();
                Err(error)
            }
        }
    }

    /// Opens an existing database without creating the file, migrating it, or starting a writer.
    /// SQLite still participates in WAL coordination so reads include committed live changes.
    pub fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .busy_timeout(Duration::from_secs(5));
        let read_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("orchestrator-sqlite-read")
            .enable_all()
            .build()?;
        let connect = async move {
            SqlitePoolOptions::new()
                .max_connections(4)
                .connect_with(options)
                .await
                .map_err(StoreError::Database)
        };
        let read_pool = match run_on_read_runtime(&read_runtime, connect) {
            Ok(pool) => pool,
            Err(error) => {
                read_runtime.shutdown_background();
                return Err(error);
            }
        };
        Ok(Self {
            sender: None,
            worker: None,
            read_runtime: Some(read_runtime),
            read_pool,
            cloud_sweep_cursor: AtomicI64::new(0),
            cloud_sweep_pass_end: AtomicI64::new(0),
        })
    }

    /// Identifies a live MCAO store by its successful initial migration, without applying migrations.
    ///
    /// A valid SQLite database with no matching migration is not a reset target. Open or query
    /// errors are returned so the caller refuses reset rather than assuming a file is safe to erase.
    pub fn is_factory_reset_store(path: &Path) -> Result<bool, StoreError> {
        let initial = MIGRATOR
            .iter()
            .find(|migration| migration.version == 1)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "embedded initial store migration is missing",
                )
            })?;
        thread::scope(|scope| {
            thread::Builder::new()
                .spawn_scoped(scope, || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?
                        .block_on(async {
                            let mut connection = SqliteConnectOptions::new()
                                .filename(path)
                                .read_only(true)
                                .pragma("trusted_schema", "OFF")
                                .connect()
                                .await?;
                            let has_migrations: bool = sqlx::query_scalar(
                                "SELECT EXISTS (SELECT 1 FROM sqlite_schema \
                                 WHERE type = 'table' AND name = '_sqlx_migrations')",
                            )
                            .fetch_one(&mut connection)
                            .await?;
                            let is_store: bool = if has_migrations {
                                sqlx::query_scalar(
                                    "SELECT EXISTS (SELECT 1 FROM _sqlx_migrations \
                                     WHERE version = 1 AND success = 1 AND checksum = ?)",
                                )
                                .bind(initial.checksum.as_ref())
                                .fetch_one(&mut connection)
                                .await?
                            } else {
                                false
                            };
                            connection.close().await?;
                            Ok(is_store)
                        })
                })?
                .join()
                .map_err(|_| StoreError::WorkerStopped)?
        })
    }

    pub(crate) fn call<T, F, Fut>(&self, operation: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, StoreError>> + Send + 'static,
    {
        let (response_sender, response_receiver) = mpsc::sync_channel(1);
        let job = Box::new(
            move |runtime: &tokio::runtime::Runtime, pool: &SqlitePool| {
                let result = runtime.block_on(operation(pool.clone()));
                let _ = response_sender.send(result);
            },
        );
        self.sender
            .as_ref()
            .ok_or(StoreError::WorkerStopped)?
            .send(job)
            .map_err(|_| StoreError::WorkerStopped)?;
        response_receiver
            .recv()
            .map_err(|_| StoreError::WorkerStopped)?
    }

    /// Runs one read-only operation on the read pool. Reads run concurrently in WAL mode and
    /// never queue behind the write worker.
    pub(crate) fn call_read<T, F, Fut>(&self, operation: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, StoreError>> + Send + 'static,
    {
        let runtime = self
            .read_runtime
            .as_ref()
            .ok_or(StoreError::WorkerStopped)?;
        run_on_read_runtime(runtime, operation(self.read_pool.clone()))
    }
}

impl Drop for SqliteStore {
    fn drop(&mut self) {
        if let Some(runtime) = self.read_runtime.take() {
            let pool = self.read_pool.clone();
            let _ = run_on_read_runtime(&runtime, async move {
                pool.close().await;
                Ok(())
            });
            runtime.shutdown_background();
        }
        drop(self.sender.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn sidecar_path(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Runs `future` on the read runtime and waits for its result. The wait is a channel receive,
/// not `block_on`: callers can already be inside a Tokio runtime (the CLI runs its commands
/// under `block_on`), and `block_on` panics there.
fn run_on_read_runtime<T, Fut>(
    runtime: &tokio::runtime::Runtime,
    future: Fut,
) -> Result<T, StoreError>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, StoreError>> + Send + 'static,
{
    let (response_sender, response_receiver) = mpsc::sync_channel(1);
    runtime.spawn(async move {
        let _ = response_sender.send(future.await);
    });
    response_receiver
        .recv()
        .map_err(|_| StoreError::WorkerStopped)?
}

/// An exclusive, cross-process lock on a sidecar file, serializing the opening
/// of one store file. sqlx's SQLite migrator takes no lock of its own (its
/// `lock` is a no-op), so without this two openers of a fresh file both apply
/// the same migration and one fails with "already exists". The OS releases the
/// lock when the file closes, including when the process dies.
struct OpenLock {
    /// Held open for the lock's lifetime; closing it releases the lock.
    _file: std::fs::File,
}

impl OpenLock {
    fn acquire(database: &Path) -> std::io::Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let path = sidecar_path(database, "-open-lock");
        let file = options.open(&path)?;
        // Owner-only and protected, like the store file: a new file otherwise
        // inherits the directory's ACL, and p12-windows-checks rejects that.
        orchestrator_private_fs::restrict_to_owner(&path)?;
        file.lock()?;
        Ok(Self { _file: file })
    }
}

fn run_worker(
    path: std::path::PathBuf,
    receiver: mpsc::Receiver<DbJob>,
    ready_sender: SyncSender<Result<(), StoreError>>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready_sender.send(Err(StoreError::Io(error)));
            return;
        }
    };
    // Held from connect through migration: a second opener of a fresh file waits
    // here and then finds every migration applied, instead of re-running one.
    let open_lock = match OpenLock::acquire(&path) {
        Ok(lock) => lock,
        Err(error) => {
            let _ = ready_sender.send(Err(StoreError::Io(error)));
            return;
        }
    };
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        // Deleted rows are overwritten with zeros, not left in free pages. A history
        // clear (DPES-1105) deletes message text, so the text must not survive there.
        .pragma("secure_delete", "ON")
        // Every transaction that writes starts with `BEGIN IMMEDIATE`. A deferred
        // transaction that reads and then writes fails at once with
        // SQLITE_BUSY_SNAPSHOT when another process commits in between, and
        // the busy timeout does not apply. Taking the write lock up front makes
        // concurrent run owners and the daemon queue for it instead. Read-only
        // transactions stay deferred so lock-free readers never queue behind
        // writers and still work on a read-only database.
        .busy_timeout(Duration::from_secs(5));
    let pool = match runtime.block_on(
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options),
    ) {
        Ok(pool) => pool,
        Err(error) => {
            let _ = ready_sender.send(Err(StoreError::Database(error)));
            return;
        }
    };
    let migrated: Result<(), StoreError> = runtime.block_on(async {
        let mut connection = pool.acquire().await?;
        // SQLite parent-table rebuilds require foreign keys off outside a transaction.
        // Keep this connection until enforcement and integrity are restored.
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *connection)
            .await?;
        MIGRATOR
            .run(&mut *connection)
            .await
            .map_err(StoreError::Migration)?;
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *connection)
            .await?;
        if sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(&mut *connection)
            .await?
            .is_some()
        {
            return Err(StoreError::Corrupt {
                task_id: String::new(),
                detail: "foreign key check failed after migration".to_owned(),
            });
        }
        Ok(())
    });
    drop(open_lock);
    if let Err(error) = migrated {
        let _ = ready_sender.send(Err(error));
        runtime.block_on(pool.close());
        return;
    }
    // Migration 0034 rewrites idempotency results that held message text. The old
    // page images still sit in the write-ahead log until it is checkpointed.
    if let Err(error) = runtime.block_on(crate::sqlite_history::checkpoint_wal(&pool)) {
        let _ = ready_sender.send(Err(StoreError::Database(error)));
        runtime.block_on(pool.close());
        return;
    }
    if ready_sender.send(Ok(())).is_err() {
        runtime.block_on(pool.close());
        return;
    }

    while let Ok(job) = receiver.recv() {
        job(&runtime, &pool);
    }
    runtime.block_on(pool.close());
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Row;
    use std::sync::Arc;

    fn migration_versions(store: &SqliteStore) -> Result<Vec<i64>, StoreError> {
        store.call(|pool| async move {
            let table_exists = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations')",
            )
            .fetch_one(&pool)
            .await?;
            if table_exists == 0 {
                return Ok(Vec::new());
            }
            Ok(sqlx::query("SELECT version FROM _sqlx_migrations WHERE success = 1 ORDER BY version")
                .fetch_all(&pool)
                .await?
                .iter()
                .map(|row| row.get::<i64, _>("version"))
                .collect())
        })
    }

    #[test]
    fn opening_applies_embedded_migrations_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.sqlite");
        let expected: Vec<_> = MIGRATOR.iter().map(|migration| migration.version).collect();

        let store = SqliteStore::new(&path).unwrap();
        assert_eq!(migration_versions(&store).unwrap(), expected);
        drop(store);

        let reopened = SqliteStore::new(&path).unwrap();
        assert_eq!(migration_versions(&reopened).unwrap(), expected);
    }

    #[test]
    fn new_database_uses_wal_mode() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let mode = store
            .call(|pool| async move {
                Ok(sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
                    .fetch_one(&pool)
                    .await?)
            })
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
    }

    #[test]
    fn foreign_keys_reject_orphan_attempts_on_each_handle() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.sqlite");
        let first = SqliteStore::new(&path).unwrap();
        let second = SqliteStore::new(&path).unwrap();

        for (store, suffix) in [(&first, "first"), (&second, "second")] {
            let (foreign_keys, rejected) = store
                .call(move |pool| async move {
                    let foreign_keys =
                        sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
                            .fetch_one(&pool)
                            .await?;
                    let error = sqlx::query(
                        "INSERT INTO attempts (id, task_id, attempt_number, state) VALUES (?, ?, 1, ?)",
                    )
                    .bind(format!("orphan-{suffix}"))
                    .bind(format!("missing-{suffix}"))
                    .bind("Pending")
                    .execute(&pool)
                    .await
                    .unwrap_err();
                    let rejected = matches!(
                        error,
                        sqlx::Error::Database(database)
                            if database.message().contains("FOREIGN KEY constraint failed")
                    );
                    Ok((foreign_keys, rejected))
                })
                .unwrap();
            assert_eq!(foreign_keys, 1);
            assert!(rejected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn database_files_are_owner_only_new_or_existing() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let widen = |path: &Path| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap()
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/store.sqlite");
        let wal = sidecar_path(&path, "-wal");
        let shm = sidecar_path(&path, "-shm");

        let store = SqliteStore::new(&path).unwrap();
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        for file in [&path, &wal, &shm] {
            assert_eq!(mode(file), 0o600, "{}", file.display());
        }
        // Keep the handle open so the sidecars exist while they are widened.
        for file in [&path, &wal, &shm] {
            widen(file);
        }
        let reopened = SqliteStore::new(&path).unwrap();
        for file in [&path, &wal, &shm] {
            assert_eq!(mode(file), 0o600, "{}", file.display());
        }
        drop((store, reopened));
    }

    #[test]
    fn call_read_does_not_block_behind_write_worker() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteStore::new(&directory.path().join("store.sqlite")).unwrap());
        let (entered_sender, entered_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel::<()>();
        let writer = {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                store.call(move |_pool| async move {
                    entered_sender.send(()).unwrap();
                    release_receiver.recv().unwrap();
                    Ok(())
                })
            })
        };
        entered_receiver.recv().unwrap();
        let (read_sender, read_receiver) = mpsc::channel();
        let reader = {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                let value = store.call_read(|pool| async move {
                    Ok(sqlx::query_scalar::<_, i64>("SELECT 1")
                        .fetch_one(&pool)
                        .await?)
                });
                let _ = read_sender.send(value);
            })
        };
        let value = read_receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("call_read waited behind the held write worker")
            .unwrap();
        assert_eq!(value, 1);
        release_sender.send(()).unwrap();
        writer.join().unwrap().unwrap();
        reader.join().unwrap();
    }

    #[test]
    fn open_read_only_observes_existing_epoch_without_creating_a_store() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.sqlite");
        assert!(SqliteStore::open_read_only(&path).is_err());
        assert!(!path.exists());

        let existing = SqliteStore::new(&path).unwrap();
        let reader = SqliteStore::open_read_only(&path).unwrap();
        assert_eq!(reader.store_epoch().unwrap(), existing.store_epoch().unwrap());
    }

    #[test]
    fn call_read_rejects_writes() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let result = store.call_read(|pool| async move {
            sqlx::query("CREATE TABLE read_only_probe (id INTEGER)")
                .execute(&pool)
                .await?;
            Ok(())
        });
        assert!(result.is_err());
    }

    #[test]
    fn call_read_observes_committed_write() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        store
            .call(|pool| async move {
                sqlx::query("CREATE TABLE read_probe (value TEXT NOT NULL)")
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO read_probe (value) VALUES (?)")
                    .bind("committed")
                    .execute(&pool)
                    .await?;
                Ok(())
            })
            .unwrap();
        let value = store
            .call_read(|pool| async move {
                Ok(
                    sqlx::query_scalar::<_, String>("SELECT value FROM read_probe")
                        .fetch_one(&pool)
                        .await?,
                )
            })
            .unwrap();
        assert_eq!(value, "committed");
    }
}
