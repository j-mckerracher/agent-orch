//! Dropping an inherited run marker clears it from this process's environment.
//! This is the only test in its binary, because it mutates the process
//! environment and must not race other tests.

use orchestrator_runtime::process_tree::{remove_inherited_run_marker, RUN_MARKER_ENV};

#[test]
fn removing_the_inherited_marker_clears_it_for_later_children() {
    std::env::set_var(RUN_MARKER_ENV, "mcao-1-2-3");

    remove_inherited_run_marker();

    assert!(std::env::var_os(RUN_MARKER_ENV).is_none());
}
