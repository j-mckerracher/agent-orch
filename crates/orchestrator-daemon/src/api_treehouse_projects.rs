//! Treehouse slots as projects. Every work tree in a treehouse pool is registered, and so
//! authorized to start tasks, without anyone adding it: the scheduler starts a task only
//! while its project is registered.
//!
//! A pool is `<base>/<repo>-<hex>/<slot>/<repo>`. The daemon scans the app's own pool and
//! the user's `~/.treehouse` at startup and on every `projects.list`, so a slot treehouse
//! creates later appears without a restart. A project that is already a row, archived
//! ones included, is left as it is, so `project.remove` stays removed.

use std::collections::HashSet;
use std::path::PathBuf;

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

/// Registers each work tree of the pools in `bases` that is not a project yet. A directory
/// that is no longer a Git work tree is skipped. The caller holds the idempotency gate.
pub(super) fn register_treehouse_projects(
    store: &SqliteStore,
    bases: &[PathBuf],
) -> Result<(), StoreError> {
    let mut known: HashSet<String> = store.list_projects()?.into_iter().map(|p| p.id).collect();
    for tree in slot_directories(bases) {
        if known.contains(tree.to_string_lossy().as_ref()) {
            continue;
        }
        let Ok(repository) = Repository::new(&tree) else {
            continue;
        };
        let root = repository.path().display().to_string();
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
