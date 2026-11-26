//! Disk use of task worktrees, and removal of their git-ignored dependency and build folders.
//!
//! A task worktree is a treehouse slot that an agent can write to, so nothing here follows a
//! symlink or junction, and a folder is removed only when Git ignores it and no file under it is
//! tracked. Git runs with the slot guard, so a hook or fsmonitor an agent wrote never runs.

use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::Error;
use crate::git::slot_git;

/// Folders a package manager or build tool recreates. Only an ignored, untracked copy is removed.
const DEP_DIR_NAMES: [&str; 3] = ["node_modules", "target", ".venv"];

/// What [`remove_dep_dirs`] removed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DepCleanupResult {
    /// The removed folders, sorted, each under the worktree root.
    pub removed_dirs: Vec<PathBuf>,
    /// Apparent bytes the removed folders held, measured before each one was removed.
    pub freed_bytes: u64,
}

/// Disk use of one task worktree, for the storage report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorktreeDiskUsage {
    /// Apparent bytes of the whole worktree, dependency folders included.
    pub total_bytes: u64,
    /// Apparent bytes that [`remove_dep_dirs`] would remove.
    pub deps_bytes: u64,
}

/// Apparent size of the tree at `path`: the lengths of the files under it. Symlinks and junctions
/// are never followed, and a link counts as its own length, not its target's.
pub fn dir_size_bytes(path: &Path) -> io::Result<u64> {
    let meta = std::fs::symlink_metadata(path)?;
    if !is_real_dir(&meta) {
        return Ok(meta.len());
    }
    let mut total = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if is_real_dir(&meta) {
                pending.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    Ok(total)
}

/// The git-ignored dependency and build folders under `worktree_root` that hold no tracked file,
/// sorted. A matched folder is not searched further, `.git` is skipped, and no symlink or junction
/// is entered. Each path is `worktree_root` joined with the folder's relative path.
pub fn find_removable_dep_dirs(worktree_root: &Path) -> Result<Vec<PathBuf>, Error> {
    if !is_real_dir(&std::fs::symlink_metadata(worktree_root)?) {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative_dir) = pending.pop() {
        for entry in std::fs::read_dir(worktree_root.join(&relative_dir))? {
            let entry = entry?;
            if !is_real_dir(&entry.metadata()?) {
                continue;
            }
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let relative = relative_dir.join(&name);
            if DEP_DIR_NAMES.iter().any(|dep| name == *dep) {
                if is_removable(worktree_root, &relative)? {
                    found.push(worktree_root.join(&relative));
                }
            } else {
                pending.push(relative);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Whether the folder at `relative` under `worktree_root` is safe to remove: Git ignores it and no
/// file under it is tracked. `ls-files` reads the index, so a tracked file the working tree has
/// lost still keeps the folder. Any Git failure other than "not ignored" is returned as an error.
fn is_removable(worktree_root: &Path, relative: &Path) -> Result<bool, Error> {
    let ignored = match slot_git(
        "check ignored folder",
        worktree_root,
        [
            OsStr::new("check-ignore"),
            OsStr::new("-q"),
            OsStr::new("--"),
            relative.as_os_str(),
        ],
    ) {
        Ok(_) => true,
        // `check-ignore` exits 1 for a path that is not ignored.
        Err(Error::Git { status, .. }) if status.code() == Some(1) => false,
        Err(error) => return Err(error),
    };
    if !ignored {
        return Ok(false);
    }
    let tracked = slot_git(
        "list tracked files",
        worktree_root,
        [
            OsStr::new("--literal-pathspecs"),
            OsStr::new("ls-files"),
            OsStr::new("--"),
            relative.as_os_str(),
        ],
    )?;
    Ok(tracked.is_empty())
}

/// Removes the folders [`find_removable_dep_dirs`] reports, and nothing else. A failure stops the
/// cleanup and is returned; folders removed before it stay removed.
pub fn remove_dep_dirs(worktree_root: &Path) -> Result<DepCleanupResult, Error> {
    let mut result = DepCleanupResult::default();
    for dir in find_removable_dep_dirs(worktree_root)? {
        result.freed_bytes += dir_size_bytes(&dir)?;
        std::fs::remove_dir_all(&dir)?;
        result.removed_dirs.push(dir);
    }
    Ok(result)
}

/// Measures the worktree at `worktree_root`: all of it, and the part [`remove_dep_dirs`] removes.
pub fn measure_worktree_usage(worktree_root: &Path) -> Result<WorktreeDiskUsage, Error> {
    let total_bytes = dir_size_bytes(worktree_root)?;
    let mut deps_bytes = 0;
    for dir in find_removable_dep_dirs(worktree_root)? {
        deps_bytes += dir_size_bytes(&dir)?;
    }
    Ok(WorktreeDiskUsage {
        total_bytes,
        deps_bytes,
    })
}

/// A real directory: not a symlink, and on Windows not a junction either.
fn is_real_dir(meta: &Metadata) -> bool {
    meta.is_dir() && !is_link(meta)
}

#[cfg(windows)]
fn is_link(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::run_git;
    use tempfile::TempDir;

    /// Writes `bytes` to `path`, creating its parent folders.
    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// A repository whose `.gitignore` is `ignore`, with `base.txt` committed.
    fn repo_ignoring(ignore: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        run_git(root, &["init", "-q", "-b", "main"]);
        run_git(root, &["config", "user.email", "t@example.com"]);
        run_git(root, &["config", "user.name", "T"]);
        write(&root.join(".gitignore"), ignore.as_bytes());
        write(&root.join("base.txt"), b"base\n");
        run_git(root, &["add", ".gitignore", "base.txt"]);
        run_git(root, &["commit", "-q", "-m", "initial"]);
        dir
    }

    #[test]
    fn ignored_dependency_folders_are_removed_and_their_bytes_reported() {
        let repo = repo_ignoring("node_modules/\ntarget/\n.venv/\n");
        let root = repo.path();
        write(&root.join("node_modules/pkg/index.js"), &[b'x'; 100]);
        write(
            &root.join("apps/desktop/node_modules/dep/a.js"),
            &[b'x'; 50],
        );
        write(&root.join("target/debug/bin"), &[b'x'; 70]);
        write(&root.join(".venv/lib/mod.py"), &[b'x'; 30]);
        let expected = vec![
            root.join(".venv"),
            root.join("apps/desktop/node_modules"),
            root.join("node_modules"),
            root.join("target"),
        ];

        assert_eq!(find_removable_dep_dirs(root).unwrap(), expected);
        assert_eq!(
            remove_dep_dirs(root).unwrap(),
            DepCleanupResult {
                removed_dirs: expected.clone(),
                freed_bytes: 250,
            }
        );
        for dir in &expected {
            assert!(!dir.exists(), "{dir:?} should be removed");
        }
        assert!(root.join("base.txt").exists());
    }

    #[test]
    fn a_dependency_folder_inside_a_matched_one_is_not_reported_on_its_own() {
        let repo = repo_ignoring("node_modules/\n");
        let root = repo.path();
        write(
            &root.join("node_modules/pkg/node_modules/inner/z.js"),
            &[b'x'; 40],
        );

        assert_eq!(
            find_removable_dep_dirs(root).unwrap(),
            vec![root.join("node_modules")]
        );
        let result = remove_dep_dirs(root).unwrap();
        assert_eq!(result.removed_dirs, vec![root.join("node_modules")]);
        assert_eq!(result.freed_bytes, 40);
    }

    #[test]
    fn a_folder_holding_a_tracked_file_is_kept_whole() {
        let repo = repo_ignoring("target/\n");
        let root = repo.path();
        write(&root.join("target/keep.bin"), b"tracked");
        run_git(root, &["add", "-f", "target/keep.bin"]);
        run_git(root, &["commit", "-q", "-m", "track a build output"]);
        write(&root.join("target/debug/untracked.o"), &[b'x'; 25]);

        assert!(find_removable_dep_dirs(root).unwrap().is_empty());
        assert_eq!(remove_dep_dirs(root).unwrap(), DepCleanupResult::default());
        assert!(root.join("target/keep.bin").exists());
        assert!(root.join("target/debug/untracked.o").exists());
    }

    #[test]
    fn a_dependency_folder_git_does_not_ignore_is_kept() {
        let repo = repo_ignoring("*.log\n");
        let root = repo.path();
        write(&root.join("node_modules/pkg/index.js"), b"x");

        assert!(find_removable_dep_dirs(root).unwrap().is_empty());
        assert!(root.join("node_modules/pkg/index.js").exists());
    }

    #[test]
    fn a_folder_outside_git_is_refused_rather_than_removed() {
        let dir = TempDir::new().unwrap();
        write(&dir.path().join("node_modules/pkg/index.js"), b"x");

        assert!(remove_dep_dirs(dir.path()).is_err());
        assert!(dir.path().join("node_modules/pkg/index.js").exists());
    }

    #[test]
    fn measure_splits_the_whole_worktree_from_its_removable_folders() {
        let repo = repo_ignoring("node_modules/\n");
        let root = repo.path();
        write(&root.join("node_modules/pkg/index.js"), &[b'x'; 100]);
        write(&root.join("target/keep.bin"), &[b'x'; 40]);
        run_git(root, &["add", "target/keep.bin"]);
        run_git(root, &["commit", "-q", "-m", "track target"]);

        assert_eq!(
            measure_worktree_usage(root).unwrap(),
            WorktreeDiskUsage {
                total_bytes: dir_size_bytes(root).unwrap(),
                deps_bytes: 100,
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn dir_size_bytes_does_not_follow_symlinks() {
        let base = TempDir::new().unwrap();
        let folder = base.path().join("folder");
        let outside = base.path().join("outside");
        write(&folder.join("a.txt"), &[b'a'; 10]);
        write(&outside.join("big.bin"), &[b'b'; 1000]);
        let link = folder.join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let link_len = std::fs::symlink_metadata(&link).unwrap().len();

        assert_eq!(dir_size_bytes(&folder).unwrap(), 10 + link_len);
        assert_eq!(dir_size_bytes(&link).unwrap(), link_len);
        assert_eq!(dir_size_bytes(&outside).unwrap(), 1000);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_worktree_is_never_followed() {
        let repo = repo_ignoring("node_modules/\n");
        let root = repo.path();
        write(&root.join("node_modules/pkg/index.js"), &[b'x'; 100]);
        let outside = TempDir::new().unwrap();
        write(&outside.path().join("node_modules/keep.js"), &[b'k'; 20]);
        write(&outside.path().join("keep.txt"), &[b'k'; 10]);
        std::fs::create_dir_all(root.join("apps")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("apps/linked")).unwrap();

        assert_eq!(
            find_removable_dep_dirs(root).unwrap(),
            vec![root.join("node_modules")]
        );
        let result = remove_dep_dirs(root).unwrap();
        assert_eq!(result.removed_dirs, vec![root.join("node_modules")]);
        assert!(outside.path().join("node_modules/keep.js").exists());
        assert!(outside.path().join("keep.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_named_like_a_dependency_folder_is_left_alone() {
        let repo = repo_ignoring("node_modules/\n");
        let root = repo.path();
        let outside = TempDir::new().unwrap();
        write(&outside.path().join("keep.js"), &[b'k'; 20]);
        std::os::unix::fs::symlink(outside.path(), root.join("node_modules")).unwrap();

        assert!(find_removable_dep_dirs(root).unwrap().is_empty());
        assert_eq!(remove_dep_dirs(root).unwrap(), DepCleanupResult::default());
        assert!(std::fs::symlink_metadata(root.join("node_modules"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(outside.path().join("keep.js").exists());
    }

    #[cfg(unix)]
    #[test]
    fn removing_a_dependency_folder_never_follows_a_link_inside_it() {
        let repo = repo_ignoring("node_modules/\n");
        let root = repo.path();
        write(&root.join("node_modules/pkg/index.js"), &[b'x'; 100]);
        let outside = TempDir::new().unwrap();
        write(&outside.path().join("keep.js"), &[b'k'; 20]);
        let link = root.join("node_modules/out");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        let link_len = std::fs::symlink_metadata(&link).unwrap().len();

        let result = remove_dep_dirs(root).unwrap();
        assert_eq!(result.removed_dirs, vec![root.join("node_modules")]);
        assert_eq!(result.freed_bytes, 100 + link_len);
        assert!(!root.join("node_modules").exists());
        assert!(outside.path().join("keep.js").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_worktree_root_is_not_walked() {
        let repo = repo_ignoring("node_modules/\n");
        let root = repo.path();
        write(&root.join("node_modules/pkg/index.js"), b"x");
        let alias_dir = TempDir::new().unwrap();
        let alias = alias_dir.path().join("alias");
        std::os::unix::fs::symlink(root, &alias).unwrap();

        assert!(find_removable_dep_dirs(&alias).unwrap().is_empty());
        assert_eq!(
            find_removable_dep_dirs(root).unwrap(),
            vec![root.join("node_modules")]
        );
    }
}
