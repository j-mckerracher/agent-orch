//! The task's inputs, copied into a trial's evidence when the trial starts. Grading reads only that copy, so a regrade
//! sees the same hidden tests and fixture that the run did. Also the fixture digest and the rebuilt starting tree.

use crate::manifest::FixtureRef;
use crate::model::{layout, Error, Result, TaskInputs};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

/// The copies' directory names under `inputs/`.
const TASK_COPY: &str = "task";
const FIXTURE_COPY: &str = "fixture";
/// Records which task the copies belong to.
const INPUTS_JSON: &str = "inputs.json";
/// Directories that copies, digests and walks all leave out.
pub(crate) const SKIPPED: [&str; 3] = [".git", "node_modules", "target"];

#[derive(Serialize, Deserialize)]
struct InputsRecord {
    task_id: String,
}

impl TaskInputs {
    /// Copies `source`, a task's or a workflow scenario's directory, and the base fixture into `trial_dir/inputs/`.
    pub fn snapshot_dir(
        evals_dir: &Path,
        source: &Path,
        fixture: FixtureRef,
        task_id: &str,
        trial_dir: &Path,
    ) -> Result<Self> {
        let fixture_src = evals_dir.join("fixtures").join(fixture_name(fixture));
        let inputs_dir = trial_dir.join(layout::INPUTS_DIR);
        let task_dir = inputs_dir.join(TASK_COPY);
        let fixture_dir = inputs_dir.join(FIXTURE_COPY);
        copy_tree(source, &task_dir)?;
        copy_tree(&fixture_src, &fixture_dir)?;
        let record = InputsRecord {
            task_id: task_id.to_owned(),
        };
        fs::write(
            inputs_dir.join(INPUTS_JSON),
            serde_json::to_vec_pretty(&record)?,
        )?;
        let fixture_sha256 = fixture_digest(&fixture_dir, &task_dir)?;
        Ok(Self {
            task_id: task_id.to_owned(),
            task_dir,
            fixture_dir,
            fixture_sha256,
        })
    }

    /// Reads the copies that `snapshot_dir` wrote. `None` when the trial has none.
    pub fn read(trial_dir: &Path) -> Result<Option<Self>> {
        let inputs_dir = trial_dir.join(layout::INPUTS_DIR);
        let record_path = inputs_dir.join(INPUTS_JSON);
        if !record_path.is_file() {
            return Ok(None);
        }
        let record: InputsRecord = serde_json::from_slice(&fs::read(&record_path)?)?;
        let task_dir = inputs_dir.join(TASK_COPY);
        let fixture_dir = inputs_dir.join(FIXTURE_COPY);
        let fixture_sha256 = fixture_digest(&fixture_dir, &task_dir)?;
        Ok(Some(Self {
            task_id: record.task_id,
            task_dir,
            fixture_dir,
            fixture_sha256,
        }))
    }
}

/// The directory name under `evals/fixtures/`.
pub(crate) fn fixture_name(fixture: FixtureRef) -> &'static str {
    match fixture {
        FixtureRef::Tinyqueue => "tinyqueue",
        FixtureRef::Rustfixture => "rustfixture",
    }
}

/// SHA-256 over the base fixture, its `repo/` overlay and its `dirty/` files. Each file enters by its path and its own
/// digest, so the result changes with any file's content, name or overlay.
pub fn fixture_digest(fixture_dir: &Path, overlay_dir: &Path) -> Result<String> {
    let mut files = BTreeMap::new();
    file_digests(fixture_dir, "", &mut files)?;
    file_digests(&overlay_dir.join("repo"), "", &mut files)?;
    file_digests(&overlay_dir.join("dirty"), "dirty:", &mut files)?;
    let mut hasher = Sha256::new();
    for (path, digest) in &files {
        hasher.update(path.as_bytes());
        hasher.update([0]);
        hasher.update(digest.as_bytes());
        hasher.update([b'\n']);
    }
    Ok(hex(&hasher.finalize()))
}

/// Builds the starting tree in `dir`: the base fixture, then `repo/`, then `patch` when it is not empty. `dir` must not
/// exist yet.
pub(crate) fn rebuild(inputs: &TaskInputs, patch: &str, dir: &Path) -> Result<()> {
    copy_tree(&inputs.fixture_dir, dir)?;
    let overlay = inputs.task_dir.join("repo");
    if overlay.is_dir() {
        copy_tree(&overlay, dir)?;
    }
    if !patch.trim().is_empty() {
        git_apply(dir, patch, false)?;
    }
    Ok(())
}

/// Applies `patch` in `dir`, or only checks that it applies when `check_only` is set.
pub(crate) fn git_apply(dir: &Path, patch: &str, check_only: bool) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(patch.as_bytes())?;
    let mut command = Command::new("git");
    command.current_dir(dir).arg("apply");
    if check_only {
        command.arg("--check");
    }
    command.arg(file.path());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(Error::Message(format!(
            "git apply failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Copies a directory tree. Git and build directories stay behind.
pub(crate) fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIPPED.contains(&name.as_str()) {
            continue;
        }
        let target = to.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        } else {
            return Err(Error::Message(format!(
                "{} is neither a file nor a directory",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// Visits every regular file under `root` with its `/`-separated path relative to `root`.
pub(crate) fn walk_files(
    root: &Path,
    visit: &mut dyn FnMut(&str, &Path) -> Result<()>,
) -> Result<()> {
    fn walk(
        dir: &Path,
        relative: &str,
        visit: &mut dyn FnMut(&str, &Path) -> Result<()>,
    ) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIPPED.contains(&name.as_str()) {
                continue;
            }
            let child = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            let kind = entry.file_type()?;
            if kind.is_dir() {
                walk(&entry.path(), &child, &mut *visit)?;
            } else if kind.is_file() {
                visit(&child, &entry.path())?;
            }
        }
        Ok(())
    }
    if root.is_dir() {
        walk(root, "", visit)?;
    }
    Ok(())
}

/// Adds the digest of each file under `root` to `out`, keyed by `prefix` and the file's relative path.
fn file_digests(root: &Path, prefix: &str, out: &mut BTreeMap<String, String>) -> Result<()> {
    walk_files(root, &mut |relative: &str, path: &Path| {
        let digest = hex(&Sha256::digest(fs::read(path)?));
        out.insert(format!("{prefix}{relative}"), digest);
        Ok(())
    })
}

/// Lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_changes_with_overlay_content() {
        let root = tempfile::tempdir().unwrap();
        let (fixture, task) = (root.path().join("fixture"), root.path().join("task"));
        fs::create_dir_all(fixture.join("src")).unwrap();
        fs::write(fixture.join("src/lib.txt"), "base").unwrap();
        let before = fixture_digest(&fixture, &task).unwrap();
        fs::create_dir_all(task.join("repo/src")).unwrap();
        fs::write(task.join("repo/src/lib.txt"), "overlay").unwrap();
        let overlaid = fixture_digest(&fixture, &task).unwrap();
        assert_ne!(before, overlaid);
        fs::create_dir_all(task.join("dirty")).unwrap();
        fs::write(task.join("dirty/notes.txt"), "uncommitted").unwrap();
        assert_ne!(overlaid, fixture_digest(&fixture, &task).unwrap());
    }
}
