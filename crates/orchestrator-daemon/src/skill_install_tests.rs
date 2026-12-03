use super::*;
use sha2::{Digest, Sha256};
use std::process::Command;
use tempfile::TempDir;

const NOW: i64 = 1_000_000;

fn open_store(dir: &Path) -> SqliteStore {
    SqliteStore::new(&dir.join("store.sqlite")).unwrap()
}

/// A skill folder `parent/name` with a valid SKILL.md and `extra` frontmatter lines.
fn skill_folder(parent: &Path, name: &str, extra: &str) -> PathBuf {
    let folder = parent.join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Does a thing.\n{extra}---\nBody\n"),
    )
    .unwrap();
    folder
}

fn target(root: &Path) -> Vec<(String, PathBuf)> {
    vec![("user:agents".to_owned(), root.to_path_buf())]
}

/// A digest of every file under `root`, by relative path and bytes; `absent` when there is no root.
fn tree_digest(root: &Path) -> String {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = format!("{prefix}{name}");
            if entry.path().is_dir() {
                walk(&entry.path(), &format!("{relative}/"), out);
            } else {
                out.push((relative, fs::read(entry.path()).unwrap()));
            }
        }
    }
    if !root.exists() {
        return "absent".to_owned();
    }
    let mut files = Vec::new();
    walk(root, "", &mut files);
    let mut hasher = Sha256::new();
    for (path, bytes) in files {
        hasher.update(path.as_bytes());
        hasher.update([0u8]);
        hasher.update(&bytes);
    }
    format!("{:x}", hasher.finalize())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[cfg(unix)]
#[test]
fn staging_a_folder_refuses_a_symbolic_link_inside_it() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    symlink(source.join("SKILL.md"), source.join("linked.md")).unwrap();

    let error = stage_folder(dir.path(), &source, &target(dir.path()), NOW)
        .err()
        .unwrap();

    assert!(matches!(&error, SkillError::Refused(message) if message.contains("symbolic link")));
}

#[test]
fn staging_a_folder_refuses_more_than_500_files() {
    let dir = TempDir::new().unwrap();
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    for index in 0..MAX_FILES {
        fs::write(source.join(format!("f{index}.txt")), b"x").unwrap();
    }

    let error = stage_folder(dir.path(), &source, &target(dir.path()), NOW)
        .err()
        .unwrap();

    assert!(matches!(&error, SkillError::Refused(message) if message.contains("more than 500")));
}

#[test]
fn staging_a_local_git_repository_records_the_full_commit_sha() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    skill_folder(&repo.join("skills"), "ship", "");
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "skill",
        ],
    );
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let staged = stage_git(
        dir.path(),
        &repo.display().to_string(),
        None,
        Some("skills/ship"),
        &target(dir.path()),
        NOW,
    )
    .unwrap();

    assert_eq!(staged.record.commit.as_deref(), Some(head.as_str()));
    assert_eq!(staged.record.name, "ship");
    assert_eq!(staged.record.source_kind, "git");
    assert!(staged.check.errors.is_empty());
}

#[test]
fn an_install_into_an_existing_name_is_refused_until_overwrite_is_asked_for() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    let root = dir.path().join("agents");
    let first = stage_folder(dir.path(), &source, &target(&root), NOW).unwrap();
    install(
        &store,
        open_stage(dir.path(), &first.record.id, NOW).unwrap(),
        &target(&root),
        false,
        NOW,
    )
    .unwrap();

    let second = stage_folder(dir.path(), &source, &target(&root), NOW).unwrap();
    assert_eq!(second.conflicts.len(), 1);
    let refused = install(
        &store,
        open_stage(dir.path(), &second.record.id, NOW).unwrap(),
        &target(&root),
        false,
        NOW,
    );
    assert!(matches!(refused, Err(SkillError::Conflict)));

    let replaced = install(
        &store,
        open_stage(dir.path(), &second.record.id, NOW).unwrap(),
        &target(&root),
        true,
        NOW,
    )
    .unwrap();
    assert!(replaced[0].replaced);
}

#[test]
fn install_then_uninstall_leaves_the_target_root_byte_identical() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    let root = dir.path().join("agents");
    skill_folder(&root, "existing", "");
    let before = tree_digest(&root);

    let staged = stage_folder(dir.path(), &source, &target(&root), NOW).unwrap();
    let installed = install(
        &store,
        open_stage(dir.path(), &staged.record.id, NOW).unwrap(),
        &target(&root),
        false,
        NOW,
    )
    .unwrap();
    assert_eq!(installed[0].path, root.join("ship"));
    assert_ne!(tree_digest(&root), before);

    let latest = store
        .latest_skill_audit_for_path(&root.join("ship").display().to_string())
        .unwrap()
        .unwrap();
    uninstall(&store, "user:agents", &root, "ship", &latest, NOW + 1).unwrap();

    assert_eq!(tree_digest(&root), before);
}

#[test]
fn an_install_and_an_uninstall_each_write_one_audit_row() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    let root = dir.path().join("agents");
    let staged = stage_folder(dir.path(), &source, &target(&root), NOW).unwrap();
    install(
        &store,
        open_stage(dir.path(), &staged.record.id, NOW).unwrap(),
        &target(&root),
        false,
        NOW,
    )
    .unwrap();
    let latest = store
        .latest_skill_audit_for_path(&root.join("ship").display().to_string())
        .unwrap()
        .unwrap();
    uninstall(&store, "user:agents", &root, "ship", &latest, NOW + 1).unwrap();

    let events: Vec<String> = store
        .skill_audit_history(10)
        .unwrap()
        .into_iter()
        .map(|row| row.event)
        .collect();
    assert_eq!(events, ["uninstall", "install"]);
    assert!(
        latest.root_created,
        "the install created the root it wrote into"
    );
}

#[test]
fn a_skill_with_a_blocking_error_is_refused_but_an_extra_key_is_not() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let root = dir.path().join("agents");
    let extra = skill_folder(&dir.path().join("src"), "extra", "version: 1\n");
    let extra_stage = stage_folder(dir.path(), &extra, &target(&root), NOW).unwrap();
    assert!(extra_stage
        .check
        .errors
        .iter()
        .any(|e| e.code == "unexpected_fields"));
    assert!(install(
        &store,
        open_stage(dir.path(), &extra_stage.record.id, NOW).unwrap(),
        &target(&root),
        false,
        NOW,
    )
    .is_ok());

    let mismatch_dir = dir.path().join("src").join("other-name");
    fs::create_dir_all(&mismatch_dir).unwrap();
    fs::write(
        mismatch_dir.join("SKILL.md"),
        "---\nname: ship\ndescription: Wrong folder.\n---\n",
    )
    .unwrap();
    let mismatch = stage_folder(dir.path(), &mismatch_dir, &target(&root), NOW).unwrap();
    let refused = install(
        &store,
        open_stage(dir.path(), &mismatch.record.id, NOW).unwrap(),
        &target(&root),
        false,
        NOW,
    );
    assert!(
        matches!(refused, Err(SkillError::Refused(message)) if message.contains("name_mismatch"))
    );
}

#[test]
fn an_expired_stage_is_not_opened_and_its_folder_is_removed() {
    let dir = TempDir::new().unwrap();
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    let staged = stage_folder(dir.path(), &source, &target(dir.path()), NOW).unwrap();
    let stage_dir = dir.path().join(STAGES_DIR).join(&staged.record.id);
    assert!(stage_dir.is_dir());

    let opened = open_stage(dir.path(), &staged.record.id, NOW + STAGE_TTL_MS);

    assert!(matches!(opened, Err(SkillError::NotFound)));
    assert!(!stage_dir.exists());
}

#[test]
fn discarding_a_stage_removes_its_folder_and_a_second_discard_finds_nothing() {
    let dir = TempDir::new().unwrap();
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    let staged = stage_folder(dir.path(), &source, &target(dir.path()), NOW).unwrap();

    discard(dir.path(), &staged.record.id).unwrap();

    assert!(matches!(
        discard(dir.path(), &staged.record.id),
        Err(SkillError::NotFound)
    ));
}

#[test]
fn a_git_url_with_credentials_is_recorded_without_them() {
    // Assembled at run time, so the secret scanner does not read a fixture as a leaked credential.
    let with_credentials = format!("https://{}:{}@example.com/org/skill.git", "user", "pw");
    assert_eq!(redact(&with_credentials), "https://example.com/org/skill.git");
    assert_eq!(
        redact("https://example.com/org/skill.git"),
        "https://example.com/org/skill.git"
    );
}
