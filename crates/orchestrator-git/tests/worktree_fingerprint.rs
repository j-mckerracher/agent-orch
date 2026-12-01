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

fn worktree() -> (TempDir, PathBuf, Repository) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("worktree");
    fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-b", "main"]);
    git(&path, &["config", "user.email", "test@example.invalid"]);
    git(&path, &["config", "user.name", "Fingerprint Test"]);
    fs::write(path.join("tracked.txt"), "before\n").unwrap();
    git(&path, &["add", "tracked.txt"]);
    git(&path, &["commit", "-m", "base"]);
    let repository = Repository::new(&path).unwrap();
    (directory, path, repository)
}

#[test]
fn fingerprint_is_stable_when_nothing_changed() {
    let (_directory, _path, repository) = worktree();
    let first = repository.worktree_fingerprint().unwrap();
    assert_eq!(repository.worktree_fingerprint().unwrap(), first);
}

#[test]
fn fingerprint_changes_on_create_edit_and_removal() {
    let (_directory, path, repository) = worktree();
    let clean = repository.worktree_fingerprint().unwrap();

    fs::write(path.join("new.txt"), "created\n").unwrap();
    let created = repository.worktree_fingerprint().unwrap();
    assert_ne!(created, clean, "a new file changes the fingerprint");

    // The size differs, so the edit shows even where mtimes are coarse.
    fs::write(path.join("new.txt"), "edited with more bytes\n").unwrap();
    let edited = repository.worktree_fingerprint().unwrap();
    assert_ne!(edited, created, "an edit changes the fingerprint");

    fs::remove_file(path.join("new.txt")).unwrap();
    assert_ne!(
        repository.worktree_fingerprint().unwrap(),
        edited,
        "a removal changes the fingerprint"
    );
}

#[test]
fn fingerprint_follows_a_renamed_file() {
    let (_directory, path, repository) = worktree();
    let clean = repository.worktree_fingerprint().unwrap();

    git(&path, &["mv", "tracked.txt", "moved.txt"]);
    let renamed = repository.worktree_fingerprint().unwrap();
    assert_ne!(renamed, clean, "a rename changes the fingerprint");

    fs::write(
        path.join("moved.txt"),
        "rewritten after the rename, longer\n",
    )
    .unwrap();
    assert_ne!(
        repository.worktree_fingerprint().unwrap(),
        renamed,
        "an edit to the renamed file is seen"
    );
}

#[test]
fn fingerprint_changes_when_work_is_committed_and_the_tree_is_clean_again() {
    let (_directory, path, repository) = worktree();
    let clean = repository.worktree_fingerprint().unwrap();

    fs::write(path.join("tracked.txt"), "committed edit\n").unwrap();
    git(&path, &["commit", "-am", "edit"]);

    assert_ne!(
        repository.worktree_fingerprint().unwrap(),
        clean,
        "a commit changes the fingerprint though status is clean before and after"
    );
}

#[test]
fn fingerprint_changes_when_tracked_work_is_committed_beside_an_unchanged_untracked_file() {
    let (_directory, path, repository) = worktree();
    fs::write(path.join("scratch.txt"), "untouched\n").unwrap();
    let before = repository.worktree_fingerprint().unwrap();

    fs::write(path.join("tracked.txt"), "committed edit\n").unwrap();
    git(&path, &["commit", "-am", "edit"]);

    assert_ne!(repository.worktree_fingerprint().unwrap(), before);
}
