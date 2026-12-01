//! Whether a project's root folder can still hold a task (DPES-1106). A Treehouse slot is deleted
//! on return and a folder can be moved or removed, so a project can point at nothing usable.
//!
//! Production reads the filesystem, without running git: the snapshot checks every project on
//! every turn. Tests register fake roots, so every check goes through [`ProjectRoots`], and a
//! test that needs a missing or linked root swaps in a stub that reports the state it chose.

#[cfg(test)]
use std::collections::BTreeMap;
use std::path::Path;

use orchestrator_core::records::Project;
use orchestrator_core::task_envelope::Denial;
use orchestrator_store::SqliteStore;

use super::conversation_snapshot::project_label;

/// What a project's root folder is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootState {
    /// A primary checkout, or a folder an in-place project runs in.
    Ok,
    /// The folder is gone.
    Missing,
    /// The folder exists but holds no `.git`, so it is not a repository.
    NotGit,
    /// The folder is a linked worktree, which a Treehouse return deletes. Its primary checkout is
    /// the project to use.
    LinkedWorktree,
}

impl RootState {
    /// The name `projects.list` reports as `root_state`, or `None` when the folder is fine.
    pub(crate) fn wire_name(self) -> Option<&'static str> {
        match self {
            Self::Ok => None,
            Self::Missing => Some("missing"),
            Self::NotGit => Some("not_git"),
            Self::LinkedWorktree => Some("linked_worktree"),
        }
    }
}

/// Reports the state of a project's root. It is a seam, as `BaseResolver` is: production asks the
/// disk, and a test that registers fake roots must not depend on folders that do not exist.
pub(crate) trait ProjectRoots: Send + Sync {
    fn state(&self, project: &Project) -> RootState;
}

/// Reads the root from the filesystem.
pub(crate) struct FilesystemRoots;

impl ProjectRoots for FilesystemRoots {
    fn state(&self, project: &Project) -> RootState {
        root_state(project)
    }
}

/// Every root reports [`RootState::Ok`] unless a test names it, so the tests that approve or run
/// a task on a fake root keep working as they did before the root check existed.
#[cfg(test)]
pub(crate) struct FakeRoots {
    states: BTreeMap<String, RootState>,
}

#[cfg(test)]
impl FakeRoots {
    pub(crate) fn new() -> Self {
        Self {
            states: BTreeMap::new(),
        }
    }

    /// The same roots, with `project_id`'s root reporting `state`.
    pub(crate) fn with(mut self, project_id: &str, state: RootState) -> Self {
        self.states.insert(project_id.to_owned(), state);
        self
    }
}

#[cfg(test)]
impl ProjectRoots for FakeRoots {
    fn state(&self, project: &Project) -> RootState {
        self.states
            .get(&project.id)
            .copied()
            .unwrap_or(RootState::Ok)
    }
}

/// The state of a project's root folder on disk.
pub(crate) fn root_state(project: &Project) -> RootState {
    let root = Path::new(&project.root_path);
    if !root.is_dir() {
        return RootState::Missing;
    }
    if project.is_in_place() {
        return RootState::Ok;
    }
    let git = root.join(".git");
    if git.is_dir() {
        return RootState::Ok;
    }
    let Ok(pointer) = std::fs::read_to_string(&git) else {
        return RootState::NotGit;
    };
    let Some(gitdir) = pointer
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        return RootState::NotGit;
    };
    let target = root.join(gitdir);
    if !target.is_dir() {
        return RootState::NotGit;
    }
    // A submodule's pointer has no `commondir`, and it is a repository in its own right.
    if target.join("commondir").exists() {
        RootState::LinkedWorktree
    } else {
        RootState::Ok
    }
}

/// The note a project's listing carries when its root cannot take a task as it is. It names the
/// state and the next step, never the root path.
pub(crate) fn root_note(state: RootState) -> Option<&'static str> {
    match state {
        RootState::Ok => None,
        RootState::Missing => Some("root missing: do not use"),
        RootState::NotGit => Some("not a Git repository: do not use"),
        RootState::LinkedWorktree => Some("linked worktree: use the main checkout instead"),
    }
}

/// The words a task for a project with no usable root says. The project is named by its label,
/// never by its root path, which the snapshot does not hold.
fn unusable_root_text(project_id: &str) -> String {
    format!(
        "Project {} has no repository at its root. Re-register the repository at its real checkout, then remove this project.",
        project_label(project_id)
    )
}

/// The refusal text for a project whose root cannot hold a task (missing, or not a repository),
/// or `None` when it can, or when it is not registered.
pub(crate) fn unusable_root_detail(
    store: &SqliteStore,
    roots: &dyn ProjectRoots,
    project_id: &str,
) -> Option<String> {
    let project = store.get_project(project_id).ok()?;
    match roots.state(&project) {
        RootState::Missing | RootState::NotGit => Some(unusable_root_text(project_id)),
        RootState::Ok | RootState::LinkedWorktree => None,
    }
}

/// [`unusable_root_detail`] for a task, which names its project by code.
pub(crate) fn task_root_detail(
    store: &SqliteStore,
    roots: &dyn ProjectRoots,
    project_code: &str,
) -> Option<String> {
    let project_id = super::projects_defaults::project_id_for_code(store, project_code)?;
    unusable_root_detail(store, roots, &project_id)
}

/// The refusal of a task whose project has no usable root. It comes before every other refusal of
/// the task, so its detail is written only with this denial.
pub(crate) fn root_denial(
    store: &SqliteStore,
    roots: &dyn ProjectRoots,
    project_code: &str,
) -> Option<Denial> {
    task_root_detail(store, roots, project_code).map(|_| Denial::ProjectUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_at(root: &Path, settings: serde_json::Value) -> Project {
        Project {
            id: root.display().to_string(),
            root_path: root.display().to_string(),
            settings,
        }
    }

    fn git(path: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .current_dir(path)
            .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
            .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn a_folder_that_is_gone_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let project = project_at(&directory.path().join("gone"), serde_json::json!({}));

        assert_eq!(root_state(&project), RootState::Missing);
    }

    #[test]
    fn a_folder_without_git_is_not_a_repository() {
        let directory = tempfile::tempdir().unwrap();
        let project = project_at(directory.path(), serde_json::json!({}));

        assert_eq!(root_state(&project), RootState::NotGit);
    }

    #[test]
    fn a_folder_with_a_git_directory_is_a_primary_checkout() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join(".git")).unwrap();
        let project = project_at(directory.path(), serde_json::json!({}));

        assert_eq!(root_state(&project), RootState::Ok);
    }

    #[test]
    fn a_linked_worktree_made_by_git_is_a_linked_worktree_and_its_main_is_not() {
        let directory = tempfile::tempdir().unwrap();
        let main = directory.path().join("main");
        let linked = directory.path().join("linked");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );

        assert_eq!(
            root_state(&project_at(&linked, serde_json::json!({}))),
            RootState::LinkedWorktree
        );
        assert_eq!(
            root_state(&project_at(&main, serde_json::json!({}))),
            RootState::Ok
        );
    }

    #[test]
    fn a_submodule_pointer_without_a_common_directory_is_a_repository() {
        let directory = tempfile::tempdir().unwrap();
        let modules = directory.path().join(".git/modules/lib");
        std::fs::create_dir_all(&modules).unwrap();
        let submodule = directory.path().join("lib");
        std::fs::create_dir(&submodule).unwrap();
        std::fs::write(
            submodule.join(".git"),
            format!("gitdir: {}\n", modules.display()),
        )
        .unwrap();
        let project = project_at(&submodule, serde_json::json!({}));

        assert_eq!(root_state(&project), RootState::Ok);
    }

    #[test]
    fn a_git_pointer_whose_target_is_missing_or_empty_is_not_a_repository() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing-target");
        std::fs::create_dir(&missing).unwrap();
        std::fs::write(missing.join(".git"), "gitdir: ../gone\n").unwrap();
        assert_eq!(
            root_state(&project_at(&missing, serde_json::json!({}))),
            RootState::NotGit
        );

        let empty = directory.path().join("empty-target");
        std::fs::create_dir(&empty).unwrap();
        std::fs::write(empty.join(".git"), "gitdir:   \n").unwrap();
        assert_eq!(
            root_state(&project_at(&empty, serde_json::json!({}))),
            RootState::NotGit
        );
    }

    #[test]
    fn an_in_place_project_only_needs_its_folder() {
        let directory = tempfile::tempdir().unwrap();
        let home = project_at(directory.path(), serde_json::json!({"in_place": true}));
        let gone = project_at(
            &directory.path().join("gone"),
            serde_json::json!({"in_place": true}),
        );

        assert_eq!(root_state(&home), RootState::Ok);
        assert_eq!(root_state(&gone), RootState::Missing);
    }

    #[test]
    fn the_wire_name_is_absent_for_a_usable_root() {
        assert_eq!(RootState::Ok.wire_name(), None);
        assert_eq!(RootState::Missing.wire_name(), Some("missing"));
        assert_eq!(RootState::NotGit.wire_name(), Some("not_git"));
        assert_eq!(
            RootState::LinkedWorktree.wire_name(),
            Some("linked_worktree")
        );
    }

    #[test]
    fn fake_roots_report_ok_unless_a_test_names_the_project() {
        let fake = FakeRoots::new().with("/roots/gone", RootState::Missing);

        assert_eq!(
            fake.state(&project_at(Path::new("/roots/gone"), serde_json::json!({}))),
            RootState::Missing
        );
        assert_eq!(
            fake.state(&project_at(
                Path::new("/roots/other"),
                serde_json::json!({})
            )),
            RootState::Ok
        );
    }
}
