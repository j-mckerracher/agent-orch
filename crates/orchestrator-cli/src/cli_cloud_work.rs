use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::Subcommand;
use orchestrator_ipc::{ApproverSecret, Capability, Client, CloudWorkOperation, IpcError};
use serde_json::{json, Value};

#[derive(Debug, Subcommand)]
pub(super) enum Command {
    /// Measure the input files before sending anything to the cloud.
    Preview {
        /// Draft JSON with task, kind, input_policy, inputs and outputs.
        #[arg(long)]
        draft: PathBuf,
    },
    /// Send the exact draft reviewed in the preview.
    Submit {
        #[arg(long)]
        draft: PathBuf,
        #[arg(long)]
        preview: PathBuf,
        /// Attest that the task and measured files match the draft's synthetic or approved policy.
        #[arg(long, required = true)]
        attest: bool,
    },
    /// Refresh the status of a run from its saved submission receipt.
    Status {
        #[arg(long)]
        receipt: PathBuf,
    },
    /// Inspect the verified report and the names and digests of its files.
    Result {
        #[arg(long)]
        receipt: PathBuf,
    },
    /// Save one verified file in an existing directory, without replacing anything.
    Save {
        #[arg(long)]
        receipt: PathBuf,
        /// Package SHA-256 printed by the result command.
        #[arg(long)]
        package_sha256: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        directory: PathBuf,
    },
}

pub(super) fn execute(data_dir: &Path, command: Command) -> Result<i32, String> {
    let (operation, params) = match command {
        Command::Preview { draft } => (CloudWorkOperation::Preview, read_json(&draft)?),
        Command::Submit {
            draft,
            preview,
            attest,
        } => {
            if !attest {
                return Err("review the preview and pass --attest to submit".to_owned());
            }
            (
                CloudWorkOperation::Submit,
                json!({"draft": read_json(&draft)?, "approval": field(&preview, "approval")?}),
            )
        }
        Command::Status { receipt } => (
            CloudWorkOperation::Status,
            json!({"reference": field(&receipt, "reference")?}),
        ),
        Command::Result { receipt } => (
            CloudWorkOperation::Result,
            json!({"reference": field(&receipt, "reference")?}),
        ),
        Command::Save {
            receipt,
            package_sha256,
            name,
            directory,
        } => (
            CloudWorkOperation::Save,
            json!({
                "reference": field(&receipt, "reference")?, "package_sha256": package_sha256, "name": name, "directory": directory,
            }),
        ),
    };
    if io::stdin().is_terminal() {
        return Err("pipe the owner approver secret to stdin from a private source".to_owned());
    }
    let secret = ApproverSecret::read_from(&mut io::stdin().lock())
        .map_err(|_| "cloud work requires the owner approver secret on stdin".to_owned())?;
    let mut client = Client::connect_with_approver(
        data_dir,
        &[Capability::Cloud],
        Duration::from_secs(3600),
        Some(Arc::new(secret)),
    )
    .map_err(|error| error.to_string())?;
    if !client.is_approver() {
        return Err("the daemon did not accept the owner approver secret".to_owned());
    }
    let response = client.cloud_work(operation, params);
    write_response(response, io::stdout().lock(), io::stderr().lock())
}

fn write_response(
    response: Result<Value, IpcError>,
    mut stdout: impl Write,
    mut stderr: impl Write,
) -> Result<i32, String> {
    const RETRY_HINT: &str = "If retrying, use the same draft and preview, not a new preview.";
    let result = response.map_err(|error| {
        if matches!(error, IpcError::CloudWorkSubmissionUnconfirmed) {
            let _ = writeln!(stderr, "{RETRY_HINT}");
        }
        error.to_string()
    })?;
    serde_json::to_writer_pretty(&mut stdout, &result)
        .map_err(|_| "could not print the cloud work response".to_owned())?;
    writeln!(stdout).map_err(|_| "could not print the cloud work response".to_owned())?;
    Ok(match result["status"].as_str() {
        Some("submission_unconfirmed" | "unknown") => {
            let _ = writeln!(stderr, "{RETRY_HINT}");
            2
        }
        Some("start_not_accepted") => 1,
        _ => 0,
    })
}

fn field(path: &Path, key: &str) -> Result<Value, String> {
    read_json(path)?
        .as_object_mut()
        .and_then(|value| value.remove(key))
        .ok_or_else(|| format!("the cloud work JSON is missing {key}"))
}

fn read_json(path: &Path) -> Result<Value, String> {
    const MAX_JSON_BYTES: u64 = 1024 * 1024;
    let cannot_read = |_| "could not read the cloud work JSON file".to_owned();
    if !path.metadata().map_err(cannot_read)?.is_file() {
        return Err("cloud work JSON must be a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_JSON_BYTES + 1).read_to_end(&mut bytes))
        .map_err(cannot_read)?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err("the cloud work JSON file exceeds 1 MiB".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|_| "the cloud work JSON file is invalid".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_advises_same_preview_only_when_the_outcome_is_unknown() {
        for (response, expected_exit, expected_detail, expects_hint) in [
            (
                Ok(json!({"status": "submission_unconfirmed", "reference": {"run_id": "run_1"}})),
                Ok(2),
                None,
                true,
            ),
            (
                Ok(json!({"status": "start_not_accepted"})),
                Ok(1),
                None,
                false,
            ),
            (Ok(json!({"status": "queued"})), Ok(0), None, false),
            (
                Err(IpcError::CloudWorkSubmissionUnconfirmed),
                Err(()),
                Some("unknown"),
                true,
            ),
            (
                Err(IpcError::CloudWorkRefusal("cloud_work_idempotency_expired")),
                Err(()),
                Some("cloud_work_idempotency_expired"),
                false,
            ),
            (
                Err(IpcError::CloudWorkRefusal(
                    "work changed after preview; review the inputs again",
                )),
                Err(()),
                Some("review the inputs again"),
                false,
            ),
            (
                Err(IpcError::Forbidden),
                Err(()),
                Some("not authorized"),
                false,
            ),
        ] {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let result = write_response(response, &mut stdout, &mut stderr);
            assert_eq!(result.as_ref().copied().map_err(|_| ()), expected_exit);
            let error = result.err().unwrap_or_default();
            if let Some(detail) = expected_detail {
                assert!(error.contains(detail), "{error}");
            }
            let hint = String::from_utf8(stderr).unwrap();
            assert_eq!(hint.contains("same draft and preview"), expects_hint);
            if expected_exit == Ok(2) {
                let receipt: Value = serde_json::from_slice(&stdout).unwrap();
                assert_eq!(receipt["reference"]["run_id"], "run_1");
            }
        }
    }
}
