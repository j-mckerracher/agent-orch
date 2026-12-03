use super::*;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::process::{Command, Stdio};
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

    uninstall(&store, "user:agents", &root, "ship", NOW + 1).unwrap();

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
    uninstall(&store, "user:agents", &root, "ship", NOW + 1).unwrap();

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
fn a_git_source_without_a_subpath_installs_under_its_repository_name() {
    for url in [
        "https://github.com/org/ship.git",
        "git@github.com:org/ship.git",
        "/home/me/ship/",
        r"C:\Users\me\ship",
    ] {
        assert_eq!(repository_name(url).as_deref(), Some("ship"), "{url}");
    }
}

#[test]
fn a_git_url_with_credentials_is_recorded_without_them() {
    // Assembled at run time, so the secret scanner does not read a fixture as a leaked credential.
    let with_credentials = format!("https://{}:{}@example.com/org/skill.git", "user", "pw");
    assert_eq!(
        redact(&with_credentials),
        "https://example.com/org/skill.git"
    );
    assert_eq!(
        redact("https://example.com/org/skill.git"),
        "https://example.com/org/skill.git"
    );
}

/// Stages `folder` for the root `root` and installs it, as the Skills view does.
fn install_folder(store: &SqliteStore, data_dir: &Path, folder: &Path, root: &Path) {
    let staged = stage_folder(data_dir, folder, &target(root), NOW).unwrap();
    install(
        store,
        open_stage(data_dir, &staged.record.id, NOW).unwrap(),
        &target(root),
        false,
        NOW,
    )
    .unwrap();
}

/// Runs `git` on the bare repository `repo` with `input` on stdin, and returns its trimmed stdout.
fn git_in(repo: &Path, args: &[&str], input: &[u8]) -> String {
    let mut child = Command::new("git")
        .arg("--git-dir")
        .arg(repo)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

/// A bare repository at `dir/repo.git` whose one commit holds a tree with an entry for each
/// `(mode, name)`, all sharing one blob. The tree is written as raw bytes, so a name that git's own
/// commands refuse, such as `../escape.txt`, can be stored.
fn repository_with_raw_tree(dir: &Path, entries: &[(&str, &str)]) -> PathBuf {
    let repo = dir.join("repo.git");
    let repo_arg = repo.display().to_string();
    git(dir, &["init", "--bare", "-q", &repo_arg]);
    let blob = hex_bytes(&git_in(&repo, &["hash-object", "-w", "--stdin"], b"hi\n"));
    let mut tree = Vec::new();
    for (mode, name) in entries {
        tree.extend_from_slice(format!("{mode} {name}\0").as_bytes());
        tree.extend_from_slice(&blob);
    }
    let tree = git_in(
        &repo,
        &["hash-object", "-w", "-t", "tree", "--literally", "--stdin"],
        &tree,
    );
    let commit = git_in(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit-tree",
            &tree,
        ],
        b"skill\n",
    );
    git_in(&repo, &["update-ref", "HEAD", &commit], b"");
    repo
}

#[test]
fn a_staged_folder_records_the_folder_the_person_chose_as_its_source() {
    let dir = TempDir::new().unwrap();
    let source = skill_folder(&dir.path().join("src"), "ship", "");

    let staged = stage_folder(dir.path(), &source, &target(dir.path()), NOW).unwrap();

    assert_eq!(staged.record.source, source.display().to_string());
    let reopened = open_stage(dir.path(), &staged.record.id, NOW).unwrap();
    assert_eq!(reopened.record.source, source.display().to_string());
}

#[test]
fn a_git_source_stages_the_commit_its_ref_names() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    skill_folder(&repo.join("skills"), "ship", "");
    git(&repo, &["init", "-q"]);
    git(&repo, &["checkout", "-q", "-b", "release"]);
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
            "release",
        ],
    );
    let release = git(&repo, &["rev-parse", "HEAD"]);

    let staged = stage_git(
        dir.path(),
        &repo.display().to_string(),
        Some("release"),
        Some("skills/ship"),
        &target(dir.path()),
        NOW,
    )
    .unwrap();

    assert_eq!(staged.record.commit.as_deref(), Some(release.as_str()));
    assert_eq!(staged.record.name, "ship");
}

#[test]
fn a_git_tree_path_that_is_not_a_plain_name_is_refused_and_nothing_is_staged() {
    for name in ["../escape.txt", "./dot.txt", "a\\b.txt", "."] {
        let dir = TempDir::new().unwrap();
        let repo =
            repository_with_raw_tree(dir.path(), &[("100644", "SKILL.md"), ("100644", name)]);

        let error = stage_git(
            dir.path(),
            &repo.display().to_string(),
            None,
            None,
            &target(dir.path()),
            NOW,
        )
        .err()
        .unwrap();

        let SkillError::Refused(message) = &error else {
            panic!("{name}: expected a refusal, got {error:?}");
        };
        assert!(
            message.contains("leaves its skill folder"),
            "{name}: {message}"
        );
        assert_eq!(
            fs::read_dir(dir.path().join(STAGES_DIR)).unwrap().count(),
            0
        );
    }
}

#[test]
fn a_git_source_with_a_symbolic_link_or_a_submodule_is_refused() {
    for (mode, reason) in [("120000", "symbolic link"), ("160000", "submodule")] {
        let dir = TempDir::new().unwrap();
        let repo =
            repository_with_raw_tree(dir.path(), &[("100644", "SKILL.md"), (mode, "linked")]);

        let error = stage_git(
            dir.path(),
            &repo.display().to_string(),
            None,
            None,
            &target(dir.path()),
            NOW,
        )
        .err()
        .unwrap();

        assert!(
            matches!(&error, SkillError::Refused(message) if message.contains(reason)),
            "{mode}: {error:?}"
        );
    }
}

/// Rewrites one field of a stage's record. A value the audit table refuses makes the install fail
/// at the audit row, after every target is placed.
fn set_stage_field(data_dir: &Path, stage_id: &str, field: &str, value: &str) {
    let path = data_dir.join(STAGES_DIR).join(stage_id).join("stage.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record[field] = serde_json::Value::from(value);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

#[test]
fn an_install_whose_audit_row_fails_puts_every_target_back_as_it_was() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    let agents = dir.path().join("agents");
    let claude = dir.path().join("claude");
    skill_folder(&agents, "ship", "Previous copy.");
    let agents_before = tree_digest(&agents);
    let targets = vec![
        ("user:agents".to_owned(), agents.clone()),
        ("user:claude".to_owned(), claude.clone()),
    ];
    let staged = stage_folder(dir.path(), &source, &targets, NOW).unwrap();
    // The audit table accepts only `folder` and `git`, so the row fails once both are placed.
    set_stage_field(dir.path(), &staged.record.id, "source_kind", "bogus");

    let result = install(
        &store,
        open_stage(dir.path(), &staged.record.id, NOW).unwrap(),
        &targets,
        true,
        NOW,
    );

    assert!(matches!(result, Err(SkillError::Internal(_))));
    assert_eq!(tree_digest(&agents), agents_before);
    assert_eq!(tree_digest(&claude), "absent");
    assert!(store.skill_audit_history(10).unwrap().is_empty());
}

#[test]
fn an_install_whose_later_target_cannot_be_written_leaves_the_earlier_target_as_it_was() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let source = skill_folder(&dir.path().join("src"), "ship", "");
    let agents = dir.path().join("agents");
    skill_folder(&agents, "ship", "Previous copy.");
    let agents_before = tree_digest(&agents);
    // A file where the second target's root would be makes that root impossible to create.
    fs::write(dir.path().join("blocked"), b"not a folder").unwrap();
    let targets = vec![
        ("user:agents".to_owned(), agents.clone()),
        (
            "user:claude".to_owned(),
            dir.path().join("blocked").join("skills"),
        ),
    ];
    let staged = stage_folder(dir.path(), &source, &targets, NOW).unwrap();

    let result = install(
        &store,
        open_stage(dir.path(), &staged.record.id, NOW).unwrap(),
        &targets,
        true,
        NOW,
    );

    assert!(matches!(result, Err(SkillError::Internal(_))));
    assert_eq!(tree_digest(&agents), agents_before);
    assert!(store.skill_audit_history(10).unwrap().is_empty());
}

#[test]
fn an_uninstall_removes_the_folder_it_names_even_when_its_frontmatter_names_another_skill() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let root = dir.path().join("agents");
    let alpha = skill_folder(&dir.path().join("src"), "alpha", "");
    let beta = skill_folder(&dir.path().join("src"), "beta", "");
    install_folder(&store, dir.path(), &alpha, &root);
    install_folder(&store, dir.path(), &beta, &root);
    // The person edits the installed alpha so that its frontmatter names beta.
    fs::write(
        root.join("alpha").join("SKILL.md"),
        "---\nname: beta\ndescription: Edited.\n---\n",
    )
    .unwrap();
    let beta_before = tree_digest(&root.join("beta"));

    uninstall(&store, "user:agents", &root, "alpha", NOW + 1).unwrap();

    assert!(!root.join("alpha").exists());
    assert_eq!(tree_digest(&root.join("beta")), beta_before);
}

#[test]
fn an_uninstall_leaves_a_folder_that_no_install_wrote() {
    let dir = TempDir::new().unwrap();
    let store = open_store(dir.path());
    let root = dir.path().join("agents");
    let manual = skill_folder(&root, "manual", "");

    let result = uninstall(&store, "user:agents", &root, "manual", NOW);

    assert!(matches!(result, Err(SkillError::NotFound)));
    assert!(manual.is_dir());
}
