//! Treehouse slots as projects. The primary checkout every treehouse pool works from is
//! registered, and so authorized to start tasks, without anyone adding it: the scheduler starts
//! a task only while its project is registered.
//!
//! A pool is `<base>/<repo>-<hex>/<slot>/<repo>`, and each slot is a linked worktree that
//! treehouse deletes on return. A slot is never a project (DPES-1106): the project is the
//! primary checkout the slot was made from. The daemon scans the app's own pool and the user's
//! `~/.treehouse` at startup and on every `projects.list`, so a slot treehouse creates later
//! appears without a restart. A scan asks git only about a slot whose `.git` pointer changed since
//! an earlier scan read it, so a `projects.list` over hundreds of slots costs a directory listing
//! per pool and one small read per slot, not a canonicalize per slot and project plus a git call
//! per broken slot while it holds the idempotency gate. A checkout that is already a row, archived
//! ones included, is left as it is, so `project.remove` stays removed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use orchestrator_core::records::Project;
use orchestrator_git::Repository;
use orchestrator_store::{SqliteStore, StoreError};
use serde_json::json;

/// A work tree a scan read, with the `.git` pointer it had before git was asked about it.
pub(super) struct Seen {
    tree: PathBuf,
    pointer: Option<String>,
}

impl Seen {
    fn new(tree: PathBuf) -> Self {
        let pointer = git_pointer(&tree);
        Self { tree, pointer }
    }

    /// A pool can hold slots made from different clones, so a slot treehouse rebuilds, which
    /// rewrites the pointer, is read again.
    fn unchanged(&self) -> bool {
        self.tree.join(".git").exists() && git_pointer(&self.tree) == self.pointer
    }
}

/// Each slot directory a scan read, with the work trees it found there.
pub(super) type SettledSlots = HashMap<PathBuf, Vec<Seen>>;

fn git_pointer(tree: &Path) -> Option<String> {
    std::fs::read_to_string(tree.join(".git")).ok()
}

fn children(path: PathBuf) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(path).into_iter().flatten().flatten()
}

/// The slot directories under the pool directories in `bases`. A directory that cannot be read
/// holds none: `~/.treehouse` is absent until treehouse first runs.
fn slot_directories(bases: &[PathBuf]) -> impl Iterator<Item = PathBuf> + '_ {
    bases
        .iter()
        .flat_map(|base| children(base.clone()))
        .flat_map(|pool| children(pool.path()))
        .map(|slot| slot.path())
}

fn work_trees(slot: &Path) -> Vec<Seen> {
    children(slot.to_path_buf())
        .map(|tree| tree.path())
        .filter(|tree| tree.join(".git").exists())
        .map(Seen::new)
        .collect()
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
/// register, such as one of a bare repository. `settled` carries what earlier scans read, so git
/// is asked about each slot once per pointer. The caller holds the idempotency gate.
pub(super) fn register_treehouse_projects(
    store: &SqliteStore,
    bases: &[PathBuf],
    settled: &mut SettledSlots,
) -> Result<(), StoreError> {
    let slots: HashSet<PathBuf> = slot_directories(bases).collect();
    settled.retain(|slot, _| slots.contains(slot));
    let fresh: Vec<(PathBuf, Vec<Seen>)> = slots
        .into_iter()
        .filter(|slot| {
            !settled
                .get(slot)
                .is_some_and(|trees| trees.iter().all(Seen::unchanged))
        })
        .map(|slot| {
            let trees = work_trees(&slot);
            (slot, trees)
        })
        // A slot treehouse is still making has no work tree yet, so it stays unsettled.
        .filter(|(_, trees)| !trees.is_empty())
        .collect();
    if fresh.is_empty() {
        return Ok(());
    }
    let mut known: HashSet<String> = store.list_projects()?.into_iter().map(|p| p.id).collect();
    let mut known_canonical: HashSet<PathBuf> = known
        .iter()
        .filter_map(|id| std::fs::canonicalize(id).ok())
        .collect();
    for (slot, trees) in fresh {
        for seen in &trees {
            let tree = &seen.tree;
            if primary_checkout_hint(tree).is_some_and(|main| known_canonical.contains(&main)) {
                continue;
            }
            let Some(main) = Repository::new(tree)
                .ok()
                .and_then(|repository| repository.main_work_tree().ok())
            else {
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
        settled.insert(slot, trees);
    }
    Ok(())
}
