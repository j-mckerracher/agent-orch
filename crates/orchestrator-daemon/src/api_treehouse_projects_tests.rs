//! Treehouse slots registered as projects. Every test drives an in-process `DaemonApi`
//! over a real store and a pool laid out on disk the way treehouse lays it out.

use std::path::Path;

use super::actions_tests::new_api;
use super::*;

/// `<base>/<pool>/<slot>/<repo>` as a Git work tree, and its id as the daemon saves it.
fn slot(base: &Path, pool: &str, slot: &str) -> String {
    let tree = base.join(pool).join(slot).join("repo");
    std::fs::create_dir_all(&tree).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&tree)
        .status()
        .unwrap();
    assert!(status.success());
    // The daemon's id is the work-tree root git reports, which uses `/` on Windows too.
    orchestrator_git::Repository::new(&tree)
        .unwrap()
        .path()
        .display()
        .to_string()
}

fn listed(api: &DaemonApi) -> Vec<String> {
    api.dispatch("projects.list", Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn every_slot_of_a_pool_is_listed_as_a_project_and_a_later_slot_appears_without_a_restart() {
    let pools = tempfile::tempdir().unwrap();
    let (_directory, mut api) = new_api();
    api.config.treehouse_pools = vec![pools.path().to_owned()];
    let first = slot(pools.path(), "repo-aaaaaa", "1");
    let second = slot(pools.path(), "repo-aaaaaa", "2");
    // A file beside the pools and a slot directory that is not a work tree are skipped.
    let other = slot(pools.path(), "repo-bbbbbb", "1");
    std::fs::write(pools.path().join("update-check.json"), "{}").unwrap();
    std::fs::create_dir_all(pools.path().join("repo-aaaaaa").join("3").join("empty")).unwrap();

    let mut ids = listed(&api);
    ids.sort();
    let mut expected = vec![first, second, other];
    expected.sort();
    assert_eq!(ids, expected);

    let later = slot(pools.path(), "repo-aaaaaa", "4");
    assert!(listed(&api).contains(&later));
    assert_eq!(listed(&api).len(), 4);
}

#[test]
fn a_slot_whose_project_was_removed_stays_removed() {
    let pools = tempfile::tempdir().unwrap();
    let (_directory, mut api) = new_api();
    api.config.treehouse_pools = vec![pools.path().to_owned()];
    let id = slot(pools.path(), "repo-aaaaaa", "1");
    assert_eq!(listed(&api), vec![id.clone()]);

    assert!(api.store.archive_project(&id).unwrap());

    assert!(listed(&api).is_empty());
    assert!(api.store.archived_project_ids().unwrap().contains(&id));
}
