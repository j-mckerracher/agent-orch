//! Exports an allowlisted, redacted debug-log zip archive to the user's Desktop.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use orchestrator_diagnostics::{redact, tail_redacted};
use orchestrator_ipc::{Capability, Client};
use serde::Serialize;
use tauri::{AppHandle, Manager};
use tempfile::NamedTempFile;
use time::OffsetDateTime;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::launch;

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;
const DAEMON_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_COLLISION_SUFFIX: u32 = 99;
const COMPRESSION: CompressionMethod = CompressionMethod::Deflated;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugLogsExport {
    pub filename: String,
    pub path: String,
    pub entry_count: usize,
    pub skipped_count: usize,
}

enum LogSource {
    File {
        zip_path: &'static str,
        rel_path: &'static str,
        max_bytes: usize,
    },
    Directory {
        zip_prefix: &'static str,
        rel_path: &'static str,
        max_files: usize,
        max_bytes_per_file: usize,
    },
}

#[derive(Debug, Serialize)]
struct BundleManifest {
    created_at_utc: String,
    app_version: String,
    os: &'static str,
    arch: &'static str,
    data_dir_present: bool,
    included: Vec<BundleEntry>,
    skipped: Vec<SkippedEntry>,
}

#[derive(Debug, Serialize)]
struct BundleEntry {
    zip_path: String,
    original_bytes: u64,
    written_bytes: usize,
    truncated: bool,
}

#[derive(Debug, Serialize)]
struct SkippedEntry {
    zip_path: String,
    reason: String,
}

/// Explicit allowlist of diagnostic files under `<data_dir>`. Sensitive files
/// (`daemon.token`, `local-identity.key`, `siem-export.json`, `store.sqlite*`,
/// `worktrees/`, `conversation-scratch/`, `attachments/`) are never read.
const SOURCES: &[LogSource] = &[
    LogSource::File {
        zip_path: "logs/daemon.log",
        rel_path: launch::DAEMON_LOG,
        max_bytes: 8 * MIB,
    },
    LogSource::File {
        zip_path: "logs/daemon.log.1",
        rel_path: launch::DAEMON_LOG_ROTATED,
        max_bytes: 8 * MIB,
    },
    LogSource::Directory {
        zip_prefix: "task-status",
        rel_path: "task-status",
        max_files: 100,
        max_bytes_per_file: 256 * KIB,
    },
    LogSource::File {
        zip_path: "config/agent-catalog-cache.json",
        rel_path: "agent-catalog-cache.json",
        max_bytes: 2 * MIB,
    },
    LogSource::File {
        zip_path: "config/usage-token-warnings.json",
        rel_path: "usage-token-warnings.json",
        max_bytes: 256 * KIB,
    },
    LogSource::File {
        zip_path: "config/work-classes.json",
        rel_path: "work-classes.json",
        max_bytes: 256 * KIB,
    },
];

#[tauri::command]
pub(crate) async fn desktop_export_debug_logs(app: AppHandle) -> Result<DebugLogsExport, String> {
    let desktop_dir = app
        .path()
        .desktop_dir()
        .map_err(|_| "Could not locate the Desktop folder.".to_owned())?;
    let data_dir = launch::data_dir();
    let config_dir = app.path().app_config_dir().ok();
    let app_version = app.package_info().version.to_string();

    tauri::async_runtime::spawn_blocking(move || {
        export_debug_logs_to_dir(
            data_dir.as_deref(),
            config_dir.as_deref(),
            &desktop_dir,
            &app_version,
        )
    })
    .await
    .map_err(|_| "Debug log export task failed unexpectedly.".to_owned())?
}

pub(crate) fn export_debug_logs_to_dir(
    data_dir: Option<&Path>,
    config_dir: Option<&Path>,
    output_dir: &Path,
    app_version: &str,
) -> Result<DebugLogsExport, String> {
    export_debug_logs_with_timestamp(
        data_dir,
        config_dir,
        output_dir,
        app_version,
        OffsetDateTime::now_utc(),
    )
}

fn export_debug_logs_with_timestamp(
    data_dir: Option<&Path>,
    config_dir: Option<&Path>,
    output_dir: &Path,
    app_version: &str,
    now: OffsetDateTime,
) -> Result<DebugLogsExport, String> {
    fs::create_dir_all(output_dir).map_err(|err| {
        format!(
            "Could not prepare output folder: {}",
            redact(&err.to_string())
        )
    })?;

    let data_dir_present = data_dir.is_some_and(Path::is_dir);
    let mut manifest = BundleManifest {
        created_at_utc: format_rfc3339_utc(now),
        app_version: app_version.to_owned(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        data_dir_present,
        included: Vec::new(),
        skipped: Vec::new(),
    };

    let temp_file = NamedTempFile::new_in(output_dir).map_err(|err| {
        format!(
            "Could not create temporary zip file: {}",
            redact(&err.to_string())
        )
    })?;
    let mut zip = ZipWriter::new(temp_file);

    if let Some(dir) = data_dir.filter(|path| path.is_dir()) {
        // Register the daemon token (if present) so redact() masks its exact value.
        launch::watch_token(dir);
        for source in SOURCES {
            match source {
                LogSource::File {
                    zip_path,
                    rel_path,
                    max_bytes,
                } => add_allowlisted_file(
                    &mut zip,
                    &mut manifest,
                    &dir.join(rel_path),
                    zip_path,
                    *max_bytes,
                )?,
                LogSource::Directory {
                    zip_prefix,
                    rel_path,
                    max_files,
                    max_bytes_per_file,
                } => add_allowlisted_dir(
                    &mut zip,
                    &mut manifest,
                    &dir.join(rel_path),
                    zip_prefix,
                    *max_files,
                    *max_bytes_per_file,
                )?,
            }
        }
        probe_live_daemon(dir, &mut zip, &mut manifest)?;
    } else {
        manifest.skipped.push(SkippedEntry {
            zip_path: "data_dir/".to_owned(),
            reason: "data directory not found".to_owned(),
        });
    }

    if let Some(dir) = config_dir {
        add_allowlisted_file(
            &mut zip,
            &mut manifest,
            &dir.join("decision-notifications.json"),
            "config/decision-notifications.json",
            256 * KIB,
        )?;
    } else {
        manifest.skipped.push(SkippedEntry {
            zip_path: "config/decision-notifications.json".to_owned(),
            reason: "application config directory unavailable".to_owned(),
        });
    }

    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|err| format!("Could not serialize manifest: {}", redact(&err.to_string())))?;
    write_zip_entry(&mut zip, "manifest.json", redact(&manifest_json).as_bytes())?;

    let temp_file = zip.finish().map_err(|err| {
        format!(
            "Could not finalize zip archive: {}",
            redact(&err.to_string())
        )
    })?;

    let stem = format_filename_stem(now);
    let final_path = persist_unique_zip(temp_file, output_dir, &stem)?;
    let filename = final_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{stem}.zip"));

    Ok(DebugLogsExport {
        filename,
        path: final_path.to_string_lossy().into_owned(),
        entry_count: manifest.included.len() + 1,
        skipped_count: manifest.skipped.len(),
    })
}

fn add_allowlisted_file<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    manifest: &mut BundleManifest,
    path: &Path,
    zip_path: &str,
    max_bytes: usize,
) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            manifest.skipped.push(SkippedEntry {
                zip_path: zip_path.to_owned(),
                reason: "not found".to_owned(),
            });
            return Ok(());
        }
        Err(err) => {
            manifest.skipped.push(SkippedEntry {
                zip_path: zip_path.to_owned(),
                reason: redact(&err.to_string()),
            });
            return Ok(());
        }
    };

    if meta.file_type().is_symlink() {
        manifest.skipped.push(SkippedEntry {
            zip_path: zip_path.to_owned(),
            reason: "symlink skipped".to_owned(),
        });
        return Ok(());
    }
    if !meta.file_type().is_file() {
        manifest.skipped.push(SkippedEntry {
            zip_path: zip_path.to_owned(),
            reason: "not a regular file".to_owned(),
        });
        return Ok(());
    }

    let original_bytes = meta.len();
    let redacted = match tail_redacted(path, max_bytes as u64) {
        Ok(text) => text,
        Err(err) => {
            manifest.skipped.push(SkippedEntry {
                zip_path: zip_path.to_owned(),
                reason: redact(&err.to_string()),
            });
            return Ok(());
        }
    };

    write_zip_entry(zip, zip_path, redacted.as_bytes())?;
    manifest.included.push(BundleEntry {
        zip_path: zip_path.to_owned(),
        original_bytes,
        written_bytes: redacted.len(),
        truncated: original_bytes > max_bytes as u64,
    });
    Ok(())
}

fn add_allowlisted_dir<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    manifest: &mut BundleManifest,
    root: &Path,
    zip_prefix: &str,
    max_files: usize,
    max_bytes_per_file: usize,
) -> Result<(), String> {
    let meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            manifest.skipped.push(SkippedEntry {
                zip_path: format!("{zip_prefix}/"),
                reason: "not found".to_owned(),
            });
            return Ok(());
        }
        Err(err) => {
            manifest.skipped.push(SkippedEntry {
                zip_path: format!("{zip_prefix}/"),
                reason: redact(&err.to_string()),
            });
            return Ok(());
        }
    };

    if meta.file_type().is_symlink() {
        manifest.skipped.push(SkippedEntry {
            zip_path: format!("{zip_prefix}/"),
            reason: "symlink skipped".to_owned(),
        });
        return Ok(());
    }
    if !meta.file_type().is_dir() {
        manifest.skipped.push(SkippedEntry {
            zip_path: format!("{zip_prefix}/"),
            reason: "not a directory".to_owned(),
        });
        return Ok(());
    }

    let mut file_count = 0usize;
    let mut cap_recorded = false;
    walk_dir(
        zip,
        manifest,
        root,
        "",
        zip_prefix,
        max_files,
        max_bytes_per_file,
        &mut file_count,
        &mut cap_recorded,
    )
}

#[allow(clippy::too_many_arguments)]
fn walk_dir<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    manifest: &mut BundleManifest,
    dir: &Path,
    rel_prefix: &str,
    zip_prefix: &str,
    max_files: usize,
    max_bytes_per_file: usize,
    file_count: &mut usize,
    cap_recorded: &mut bool,
) -> Result<(), String> {
    let read_dir = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            manifest.skipped.push(SkippedEntry {
                zip_path: if rel_prefix.is_empty() {
                    format!("{zip_prefix}/")
                } else {
                    format!("{zip_prefix}/{rel_prefix}/")
                },
                reason: redact(&err.to_string()),
            });
            return Ok(());
        }
    };

    let mut entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        if *cap_recorded {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let depth = if rel_prefix.is_empty() {
            0
        } else {
            rel_prefix.split('/').count()
        };
        if depth > 2 || (depth == 2 && name != "status") {
            continue;
        }
        let rel = if rel_prefix.is_empty() {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        let zip_path = format!("{zip_prefix}/{rel}");

        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) => {
                manifest.skipped.push(SkippedEntry {
                    zip_path,
                    reason: redact(&err.to_string()),
                });
                continue;
            }
        };

        if meta.file_type().is_symlink() {
            manifest.skipped.push(SkippedEntry {
                zip_path,
                reason: "symlink skipped".to_owned(),
            });
            continue;
        }

        if meta.file_type().is_dir() && depth < 2 {
            walk_dir(
                zip,
                manifest,
                &path,
                &rel,
                zip_prefix,
                max_files,
                max_bytes_per_file,
                file_count,
                cap_recorded,
            )?;
            continue;
        }

        if depth != 2 || !meta.file_type().is_file() {
            manifest.skipped.push(SkippedEntry {
                zip_path,
                reason: "not a regular file".to_owned(),
            });
            continue;
        }

        if *file_count >= max_files {
            manifest.skipped.push(SkippedEntry {
                zip_path: format!("{zip_prefix}/"),
                reason: format!("exceeded max_files limit ({max_files})"),
            });
            *cap_recorded = true;
            break;
        }

        *file_count += 1;
        add_allowlisted_file(zip, manifest, &path, &zip_path, max_bytes_per_file)?;
    }

    Ok(())
}

fn probe_live_daemon<W: Write + std::io::Seek>(
    data_dir: &Path,
    zip: &mut ZipWriter<W>,
    manifest: &mut BundleManifest,
) -> Result<(), String> {
    let mut client = match Client::connect_with_timeout(
        data_dir,
        &[Capability::Health, Capability::Tasks],
        DAEMON_PROBE_TIMEOUT,
    ) {
        Ok(client) => client,
        Err(err) => {
            manifest.skipped.push(SkippedEntry {
                zip_path: "daemon/".to_owned(),
                reason: format!("daemon unavailable: {}", redact(&err.to_string())),
            });
            return Ok(());
        }
    };

    write_daemon_json(zip, manifest, "daemon/health.json", client.health())?;
    write_daemon_json(
        zip,
        manifest,
        "daemon/tasks.json",
        client.tasks_list().map(task_diagnostics),
    )?;
    Ok(())
}

fn task_diagnostics(tasks: serde_json::Value) -> serde_json::Value {
    let Some(tasks) = tasks.as_array() else {
        return serde_json::Value::Null;
    };
    let rows = tasks
        .iter()
        .map(|task| {
            serde_json::json!({
                "id": task.pointer("/contract/id").and_then(|v| v.as_str()),
                "state": task.get("state").and_then(|v| v.as_str()).filter(|state| matches!(
                    *state,
                    "Created" | "Queued" | "Running" | "Waiting" | "Verifying" |
                    "Succeeded" | "VerificationFailed" | "Failed" | "Cancelled"
                )),
                "attempt_count": task.get("attempts").and_then(|v| v.as_array()).map(Vec::len),
                "version": task.get("version").and_then(|v| v.as_u64()),
            })
        })
        .collect::<Vec<_>>();
    serde_json::Value::Array(rows)
}

fn write_daemon_json<W: Write + std::io::Seek, T: Serialize, E: std::fmt::Display>(
    zip: &mut ZipWriter<W>,
    manifest: &mut BundleManifest,
    zip_path: &str,
    result: Result<T, E>,
) -> Result<(), String> {
    match result {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(json) => {
                let original_bytes = json.len() as u64;
                let redacted = redact(&json);
                write_zip_entry(zip, zip_path, redacted.as_bytes())?;
                manifest.included.push(BundleEntry {
                    zip_path: zip_path.to_owned(),
                    original_bytes,
                    written_bytes: redacted.len(),
                    truncated: false,
                });
            }
            Err(err) => manifest.skipped.push(SkippedEntry {
                zip_path: zip_path.to_owned(),
                reason: redact(&err.to_string()),
            }),
        },
        Err(err) => manifest.skipped.push(SkippedEntry {
            zip_path: zip_path.to_owned(),
            reason: redact(&err.to_string()),
        }),
    }
    Ok(())
}

fn write_zip_entry<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    name: &str,
    bytes: &[u8],
) -> Result<(), String> {
    let options = SimpleFileOptions::default().compression_method(COMPRESSION);
    zip.start_file(name, options)
        .map_err(|err| format!("Could not start zip entry: {}", redact(&err.to_string())))?;
    zip.write_all(bytes)
        .map_err(|err| format!("Could not write zip entry: {}", redact(&err.to_string())))
}

fn persist_unique_zip(
    mut temp_file: NamedTempFile,
    output_dir: &Path,
    stem: &str,
) -> Result<PathBuf, String> {
    for suffix in 0..=MAX_COLLISION_SUFFIX {
        let candidate = if suffix == 0 {
            output_dir.join(format!("{stem}.zip"))
        } else {
            output_dir.join(format!("{stem}-{suffix}.zip"))
        };
        match temp_file.persist_noclobber(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                temp_file = err.file;
            }
            Err(err) => {
                return Err(format!(
                    "Could not save debug logs archive: {}",
                    redact(&err.error.to_string())
                ));
            }
        }
    }
    Err("Too many debug log archives exist for this second; try again.".to_owned())
}

fn format_rfc3339_utc(now: OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

fn format_filename_stem(now: OffsetDateTime) -> String {
    format!(
        "mcao-debug-logs-{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

#[cfg(test)]
#[path = "debug_logs_tests.rs"]
mod tests;
