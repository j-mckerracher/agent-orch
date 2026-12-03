//! A run record's trial evidence, packed into `evidence.tar.gz`. The run's `trials/` and `inputs/` trees go into the archive, and
//! the loose directories are removed. The archive is byte-deterministic: the same files give the same bytes, whenever they were
//! written and wherever they were packed. Regrade unpacks it to a temporary directory and grades from there.

use crate::model::{layout, Error, Result};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::UNIX_EPOCH;

/// The system tar. On macOS it is bsdtar, and the options in `pack` keep the archive free of metadata and timestamps.
const TAR: &str = "/usr/bin/tar";

/// Packs `run_dir/trials/` and `run_dir/inputs/` into `run_dir/evidence.tar.gz`, checks that the archive lists exactly the files
/// it packed, and removes the two directories. Each packed file's modification time is set to the epoch first, so the bytes do
/// not depend on when the files were written.
pub fn pack(run_dir: &Path) -> Result<()> {
    let files = packed_files(run_dir)?;
    for file in &files {
        fs::File::options()
            .read(true)
            .open(run_dir.join(file))?
            .set_modified(UNIX_EPOCH)?;
    }
    let mut list = tempfile::NamedTempFile::new()?;
    let names: String = files.iter().map(|file| format!("{file}\n")).collect();
    list.write_all(names.as_bytes())?;
    list.flush()?;
    let list_path = list.path().to_string_lossy().into_owned();
    tar(
        run_dir,
        &[
            "--format",
            "ustar",
            "--no-mac-metadata",
            "--no-xattrs",
            "--uid",
            "0",
            "--gid",
            "0",
            "--uname",
            "",
            "--gname",
            "",
            "--options",
            "gzip:!timestamp",
            "-czf",
            layout::EVIDENCE_TAR_GZ,
            "-T",
            &list_path,
        ],
    )?;
    let listed = tar(run_dir, &["-tzf", layout::EVIDENCE_TAR_GZ])?;
    let listed: Vec<String> = String::from_utf8_lossy(&listed)
        .lines()
        .map(str::to_owned)
        .collect();
    if listed != files {
        return Err(Error::Message(format!(
            "{} does not list the files it packed",
            layout::EVIDENCE_TAR_GZ
        )));
    }
    fs::remove_dir_all(run_dir.join(layout::TRIALS_DIR))?;
    fs::remove_dir_all(run_dir.join(layout::INPUTS_DIR))?;
    Ok(())
}

/// Unpacks `run_dir/evidence.tar.gz` into a new temporary directory, which then holds `trials/` and `inputs/` as the run had
/// them. The directory is removed when the returned guard drops.
pub fn unpack(run_dir: &Path) -> Result<tempfile::TempDir> {
    let archive = run_dir.join(layout::EVIDENCE_TAR_GZ);
    if !archive.is_file() {
        return Err(Error::Message(format!(
            "{} has no {}; pack the run first",
            run_dir.display(),
            layout::EVIDENCE_TAR_GZ
        )));
    }
    let archive = fs::canonicalize(archive)?.to_string_lossy().into_owned();
    let unpacked = tempfile::tempdir()?;
    tar(unpacked.path(), &["-xzf", &archive])?;
    Ok(unpacked)
}

/// The files under `trials/` and `inputs/`, as run-relative `/` paths in byte order. An empty directory, a symlink or any other
/// kind of entry is an error, because the archive could not hold it faithfully.
fn packed_files(run_dir: &Path) -> Result<Vec<String>> {
    let mut files = BTreeSet::new();
    for root in [layout::TRIALS_DIR, layout::INPUTS_DIR] {
        gather(&run_dir.join(root), root, &mut files)?;
    }
    Ok(files.into_iter().collect())
}

fn gather(dir: &Path, relative: &str, files: &mut BTreeSet<String>) -> Result<()> {
    let entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    if entries.is_empty() {
        return Err(Error::Message(format!(
            "{relative} is empty, and the archive cannot hold an empty directory"
        )));
    }
    for entry in entries {
        let child = format!("{relative}/{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            gather(&entry.path(), &child, files)?;
        } else if kind.is_file() {
            files.insert(child);
        } else {
            return Err(Error::Message(format!(
                "{child} is neither a file nor a directory"
            )));
        }
    }
    Ok(())
}

/// Runs the system tar in `cwd` and returns its standard output. A failed run is an error that carries tar's message.
fn tar(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new(TAR);
    command.current_dir(cwd).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(Error::Message(format!(
            "{TAR} failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}
