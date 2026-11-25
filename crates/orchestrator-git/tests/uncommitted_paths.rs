//! What `git status` reports beyond a candidate's commits: the classifier's input (DPES-765).

use orchestrator_git::Repository;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(path)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
        .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository with one committed file, so each test starts from a clean work tree.
fn worktree() -> (TempDir, PathBuf, Repository) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("worktree");
    fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-b", "main"]);
    git(&path, &["config", "user.email", "test@example.invalid"]);
    git(&path, &["config", "user.name", "Uncommitted Test"]);
    fs::write(path.join("tracked.txt"), "before\n").unwrap();
    git(&path, &["add", "tracked.txt"]);
    git(&path, &["commit", "-m", "base"]);
    let repository = Repository::new(&path).unwrap();
    (directory, path, repository)
}

fn uncommitted(repository: &Repository, path: &Path) -> Vec<String> {
    let mut paths = repository.uncommitted_paths(path).unwrap();
    paths.sort();
    paths
}

#[test]
fn a_clean_work_tree_has_no_uncommitted_paths() {
    let (_directory, path, repository) = worktree();
    assert!(uncommitted(&repository, &path).is_empty());
}

#[test]
fn an_untracked_code_file_in_a_new_directory_is_a_change() {
    let (_directory, path, repository) = worktree();
    fs::create_dir_all(path.join("crates/new/src")).unwrap();
    fs::write(path.join("crates/new/src/untracked.rs"), "fn main() {}\n").unwrap();
    assert_eq!(
        uncommitted(&repository, &path),
        ["crates/new/src/untracked.rs"]
    );
}

#[test]
fn an_edited_file_and_a_staged_new_file_are_changes() {
    let (_directory, path, repository) = worktree();
    fs::write(path.join("tracked.txt"), "after\n").unwrap();
    fs::write(path.join("staged.rs"), "pub fn staged() {}\n").unwrap();
    git(&path, &["add", "staged.rs"]);
    assert_eq!(
        uncommitted(&repository, &path),
        ["staged.rs", "tracked.txt"]
    );
}

#[test]
fn a_deleted_tracked_file_is_a_change() {
    let (_directory, path, repository) = worktree();
    fs::remove_file(path.join("tracked.txt")).unwrap();
    assert_eq!(uncommitted(&repository, &path), ["tracked.txt"]);
}

#[test]
fn a_rename_lists_both_names() {
    let (_directory, path, repository) = worktree();
    git(&path, &["mv", "tracked.txt", "renamed.rs"]);
    assert_eq!(
        uncommitted(&repository, &path),
        ["renamed.rs", "tracked.txt"]
    );
}

#[test]
fn ignored_files_are_not_changes() {
    let (_directory, path, repository) = worktree();
    fs::write(path.join(".gitignore"), "target/\n").unwrap();
    git(&path, &["add", ".gitignore"]);
    git(&path, &["commit", "-m", "ignore build output"]);
    fs::create_dir_all(path.join("target")).unwrap();
    fs::write(path.join("target/build.o"), "bin\n").unwrap();
    assert!(uncommitted(&repository, &path).is_empty());
}
