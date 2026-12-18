use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;
use time::OffsetDateTime;
use zip::ZipArchive;

use super::{export_debug_logs_to_dir, export_debug_logs_with_timestamp, task_diagnostics};

#[test]
fn task_snapshot_contains_only_diagnostic_fields() {
    let tasks = serde_json::json!([{
        "contract": { "id": "task-1", "objective": "private objective" },
        "request_text": "private request",
        "state": "Running",
        "attempts": [{ "command": "private command" }],
        "version": 4,
        "future_field": "private data"
    }]);
    assert_eq!(
        task_diagnostics(tasks),
        serde_json::json!([{
            "id": "task-1", "state": "Running", "attempt_count": 1, "version": 4
        }])
    );
}

fn read_zip_entries(zip_path: &Path) -> BTreeMap<String, String> {
    let file = fs::File::open(zip_path).expect("open exported zip");
    let mut archive = ZipArchive::new(file).expect("read exported zip");
    let mut entries = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).expect("zip entry");
        let mut content = String::new();
        entry.read_to_string(&mut content).expect("utf-8 entry");
        let name = entry.name().expect("entry name").into_owned();
        entries.insert(name, content);
    }
    entries
}

#[test]
fn exports_allowlisted_logs_status_config_and_manifest() {
    let data_dir = TempDir::new().unwrap();
    let config_dir = TempDir::new().unwrap();
    let out_dir = TempDir::new().unwrap();

    fs::write(data_dir.path().join("daemon.log"), "line 1\nline 2\n").unwrap();
    fs::write(data_dir.path().join("daemon.log.1"), "old log\n").unwrap();
    fs::create_dir_all(data_dir.path().join("task-status/task-a/1")).unwrap();
    fs::create_dir_all(data_dir.path().join("task-status/task-b/2")).unwrap();
    fs::write(
        data_dir.path().join("task-status/task-a/1/status"),
        r#"{"id":"a"}"#,
    )
    .unwrap();
    fs::write(
        data_dir.path().join("task-status/task-b/2/status"),
        "running",
    )
    .unwrap();
    fs::write(
        data_dir.path().join("agent-catalog-cache.json"),
        r#"{"agents":[]}"#,
    )
    .unwrap();
    fs::write(
        data_dir.path().join("usage-token-warnings.json"),
        r#"{"warned":false}"#,
    )
    .unwrap();
    fs::write(
        data_dir.path().join("work-classes.json"),
        r#"{"classes":[]}"#,
    )
    .unwrap();
    fs::write(
        config_dir.path().join("decision-notifications.json"),
        r#"{"enabled":true}"#,
    )
    .unwrap();

    let result = export_debug_logs_to_dir(
        Some(data_dir.path()),
        Some(config_dir.path()),
        out_dir.path(),
        "0.1.139",
    )
    .expect("export succeeds");
    assert!(result.filename.starts_with("mcao-debug-logs-"));
    assert!(result.filename.ends_with(".zip"));

    let entries = read_zip_entries(Path::new(&result.path));
    assert_eq!(result.entry_count, entries.len());
    assert_eq!(entries.get("logs/daemon.log").unwrap(), "line 1\nline 2");
    assert_eq!(entries.get("logs/daemon.log.1").unwrap(), "old log");
    assert_eq!(
        entries.get("task-status/task-a/1/status").unwrap(),
        r#"{"id":"a"}"#
    );
    assert_eq!(
        entries.get("task-status/task-b/2/status").unwrap(),
        "running"
    );
    assert!(entries.contains_key("config/agent-catalog-cache.json"));
    assert!(entries.contains_key("config/usage-token-warnings.json"));
    assert!(entries.contains_key("config/work-classes.json"));
    assert!(entries.contains_key("config/decision-notifications.json"));

    let manifest: Value =
        serde_json::from_str(entries.get("manifest.json").expect("manifest.json")).unwrap();
    assert_eq!(manifest["app_version"], "0.1.139");
    assert_eq!(manifest["data_dir_present"], true);
    assert_eq!(manifest["included"].as_array().unwrap().len(), 8);
}

#[test]
fn redacts_secrets_and_tokens_inside_zip_entries() {
    let data_dir = TempDir::new().unwrap();
    let out_dir = TempDir::new().unwrap();

    let ipc_token = ["0123456789abcdef"; 4].concat();
    let github_token = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
    fs::write(data_dir.path().join("daemon.token"), &ipc_token).unwrap();
    fs::write(
        data_dir.path().join("daemon.log"),
        format!(
            "Authorization: Bearer super-secret-bearer\nurl=https://user:my-pass@example.com/repo\ntoken={github_token}\nipc={ipc_token}\n"
        ),
    )
    .unwrap();
    fs::create_dir_all(data_dir.path().join("task-status/task-a/1")).unwrap();
    fs::write(
        data_dir.path().join("task-status/task-a/1/status"),
        format!(r#"{{"api_key":"sk-secret-value-1234567890","gh":"{github_token}"}}"#),
    )
    .unwrap();

    let result = export_debug_logs_to_dir(Some(data_dir.path()), None, out_dir.path(), "0.1.139")
        .expect("export succeeds");
    let entries = read_zip_entries(Path::new(&result.path));

    let log = entries.get("logs/daemon.log").unwrap();
    assert!(!log.contains("super-secret-bearer"));
    assert!(!log.contains("my-pass"));
    assert!(!log.contains(github_token));
    assert!(!log.contains(&ipc_token));
    assert!(log.contains("[REDACTED]"));

    let status = entries.get("task-status/task-a/1/status").unwrap();
    assert!(!status.contains("sk-secret-value-1234567890"));
    assert!(!status.contains(github_token));
    assert!(status.contains("[REDACTED]"));
}

#[test]
fn task_status_excludes_staged_files_without_exhausting_file_cap() {
    let data_dir = TempDir::new().unwrap();
    let out_dir = TempDir::new().unwrap();
    let attempt = data_dir.path().join("task-status/task-a/1");
    for folder in ["inputs", "knowledge", "plugin"] {
        fs::create_dir_all(attempt.join(folder)).unwrap();
        for n in 0..101 {
            fs::write(attempt.join(folder).join(n.to_string()), "private").unwrap();
        }
    }
    fs::write(attempt.join("status"), "working").unwrap();
    let result = export_debug_logs_to_dir(Some(data_dir.path()), None, out_dir.path(), "0.1.139")
        .expect("export succeeds");
    let entries = read_zip_entries(Path::new(&result.path));
    assert_eq!(
        entries.get("task-status/task-a/1/status").unwrap(),
        "working"
    );
    assert!(entries.keys().all(|name| !name.contains("/inputs/")
        && !name.contains("/knowledge/")
        && !name.contains("/plugin/")));
}

#[test]
fn excludes_forbidden_sensitive_files_and_directories() {
    let data_dir = TempDir::new().unwrap();
    let out_dir = TempDir::new().unwrap();

    fs::write(data_dir.path().join("daemon.log"), "ok\n").unwrap();
    fs::write(data_dir.path().join("daemon.token"), "secret-daemon-token").unwrap();
    fs::write(
        data_dir.path().join("local-identity.key"),
        "private-key-material",
    )
    .unwrap();
    fs::write(
        data_dir.path().join("siem-export.json"),
        r#"{"secret":"siem"}"#,
    )
    .unwrap();
    fs::write(data_dir.path().join("store.sqlite"), "sqlite-bytes").unwrap();
    fs::write(data_dir.path().join("store.sqlite-wal"), "wal-bytes").unwrap();
    fs::create_dir_all(data_dir.path().join("worktrees/repo-1")).unwrap();
    fs::write(data_dir.path().join("worktrees/repo-1/file.txt"), "code").unwrap();
    fs::create_dir_all(data_dir.path().join("conversation-scratch")).unwrap();
    fs::write(
        data_dir.path().join("conversation-scratch/note.txt"),
        "chat",
    )
    .unwrap();
    fs::create_dir_all(data_dir.path().join("attachments")).unwrap();
    fs::write(data_dir.path().join("attachments/doc.bin"), "attachment").unwrap();

    let result = export_debug_logs_to_dir(Some(data_dir.path()), None, out_dir.path(), "0.1.139")
        .expect("export succeeds");
    let entries = read_zip_entries(Path::new(&result.path));

    let forbidden = [
        "daemon.token",
        "local-identity.key",
        "siem-export.json",
        "store.sqlite",
        "worktrees",
        "conversation-scratch",
        "attachments",
    ];
    for name in entries.keys() {
        for bad in forbidden {
            assert!(
                !name.contains(bad),
                "unexpected sensitive entry {name:?} matched {bad:?}"
            );
        }
    }
    assert!(entries.contains_key("logs/daemon.log"));
    assert!(entries.contains_key("manifest.json"));
}

#[test]
fn missing_or_empty_data_dir_still_produces_valid_zip_with_manifest() {
    let out_dir = TempDir::new().unwrap();
    let missing_data_dir = out_dir.path().join("does-not-exist");

    let missing_res =
        export_debug_logs_to_dir(Some(&missing_data_dir), None, out_dir.path(), "0.1.139")
            .expect("missing data_dir succeeds");
    let missing_entries = read_zip_entries(Path::new(&missing_res.path));
    assert_eq!(missing_entries.len(), 1);
    let manifest: Value =
        serde_json::from_str(missing_entries.get("manifest.json").unwrap()).unwrap();
    assert_eq!(manifest["data_dir_present"], false);
    assert!(missing_res.skipped_count >= 1);

    let empty_data_dir = TempDir::new().unwrap();
    let empty_out_dir = TempDir::new().unwrap();
    let empty_res = export_debug_logs_to_dir(
        Some(empty_data_dir.path()),
        None,
        empty_out_dir.path(),
        "0.1.139",
    )
    .expect("empty data_dir succeeds");
    let empty_entries = read_zip_entries(Path::new(&empty_res.path));
    assert_eq!(empty_entries.len(), 1);
    let empty_manifest: Value =
        serde_json::from_str(empty_entries.get("manifest.json").unwrap()).unwrap();
    assert_eq!(empty_manifest["data_dir_present"], true);
    assert_eq!(empty_manifest["included"].as_array().unwrap().len(), 0);
    assert!(empty_res.skipped_count >= 1);
}

#[test]
fn filename_collision_creates_distinct_file_without_overwriting() {
    let data_dir = TempDir::new().unwrap();
    let out_dir = TempDir::new().unwrap();
    fs::write(data_dir.path().join("daemon.log"), "first\n").unwrap();

    let fixed_now = OffsetDateTime::from_unix_timestamp(1_765_972_800).unwrap();
    let first = export_debug_logs_with_timestamp(
        Some(data_dir.path()),
        None,
        out_dir.path(),
        "0.1.139",
        fixed_now,
    )
    .expect("first export");

    fs::write(data_dir.path().join("daemon.log"), "second\n").unwrap();
    let second = export_debug_logs_with_timestamp(
        Some(data_dir.path()),
        None,
        out_dir.path(),
        "0.1.139",
        fixed_now,
    )
    .expect("second export");

    assert_ne!(first.filename, second.filename);
    assert_ne!(first.path, second.path);
    assert!(second.filename.ends_with("-1.zip"));

    let first_entries = read_zip_entries(Path::new(&first.path));
    let second_entries = read_zip_entries(Path::new(&second.path));
    assert_eq!(first_entries.get("logs/daemon.log").unwrap(), "first");
    assert_eq!(second_entries.get("logs/daemon.log").unwrap(), "second");
}
