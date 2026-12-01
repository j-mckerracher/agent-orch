//! Treehouse slots as projects. The primary checkout every treehouse pool works from is
//! registered, and so authorized to start tasks, without anyone adding it: the scheduler starts
//! a task only while its project is registered.
//!
//! A pool is `<base>/<repo>-<hex>/<slot>/<repo>`, and each slot is a linked worktree that
//! treehouse deletes on return. A slot is never a project (DPES-1106): the project is the
//! primary checkout the slot was made from. The daemon scans the app's own pool and the user's
//! `~/.treehouse` at startup and on every `projects.list`, so a slot treehouse creates later
//! appears without a restart. A checkout that is already a row, archived ones included, is left
//! as it is, so `project.remove` stays removed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use orchestrator_core::records::Project;
use orchestrator_git::Repository;
use orchestrator_store::{SqliteStore, StoreError};
use serde_json::json;

fn children(path: PathBuf) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(path).into_iter().flatten().flatten()
}

/// The work trees under the pool directories in `bases`. A directory that cannot be read
/// holds none: `~/.treehouse` is absent until treehouse first runs.
fn slot_directories(bases: &[PathBuf]) -> impl Iterator<Item = PathBuf> + '_ {
    bases
        .iter()
        .flat_map(|base| children(base.clone()))
        .flat_map(|pool| children(pool.path()))
        .flat_map(|slot| children(slot.path()))
        .map(|tree| tree.path())
        .filter(|tree| tree.join(".git").exists())
}

/// The primary checkout a slot was made from, read from the slot's pointer files without running
/// git, so a scan that runs on every `projects.list` stays cheap. It is only a hint: a scan skips a
/// slot whose checkout is already a project with it, and anything else is confirmed by git. A
/// rewritten pointer costs one git call, never a wrong project.
fn primary_checkout_hint(slot: &Path) -> Option<PathBuf> {
    let pointer = std::fs::read_to_string(slot.join(".git")).ok()?;
    let gitdir = slot.join(pointer.trim().strip_prefix("gitdir:")?.trim());
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = std::fs::canonicalize(gitdir.join(common.trim())).ok()?;
    if common.file_name()? != ".git" {
        return None;
    }
    common.parent().map(Path::to_path_buf)
}

/// Registers the primary checkout of each work tree in the pools of `bases`, once. A directory
/// that is no longer a Git work tree is skipped, and so is a slot with no primary checkout to
/// register, such as one of a bare repository. The caller holds the idempotency gate.
pub(super) fn register_treehouse_projects(
    store: &SqliteStore,
    bases: &[PathBuf],
) -> Result<(), StoreError> {
    let mut known: HashSet<String> = store.list_projects()?.into_iter().map(|p| p.id).collect();
    let mut known_canonical: HashSet<PathBuf> = known
        .iter()
        .filter_map(|id| std::fs::canonicalize(id).ok())
        .collect();
    for tree in slot_directories(bases) {
        if primary_checkout_hint(&tree).is_some_and(|main| known_canonical.contains(&main)) {
            continue;
        }
        let Ok(repository) = Repository::new(&tree) else {
            continue;
        };
        let Ok(main) = repository.main_work_tree() else {
            continue;
        };
        let root = main.display().to_string();
        if let Ok(canonical) = std::fs::canonicalize(&main) {
            known_canonical.insert(canonical);
        }
        if known.insert(root.clone()) {
            store.register_project(&Project {
                id: root.clone(),
                root_path: root,
                settings: json!({}),
            })?;
        }
    }
    Ok(())
}
