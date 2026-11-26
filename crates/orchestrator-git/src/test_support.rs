//! The treehouse binary the worktree tests run against.
//!
//! Fetch it with `node apps/desktop/scripts/prepare-treehouse-sidecar.mjs --dest target/treehouse`
//! and point `AGENT_ORCH_TREEHOUSE_PROGRAM` at the binary it writes.

use std::path::Path;

use crate::Treehouse;

pub(crate) fn bundled_treehouse(data_dir: &Path) -> Treehouse {
    let program = std::env::var_os("AGENT_ORCH_TREEHOUSE_PROGRAM").unwrap_or_else(|| {
        panic!(
            "AGENT_ORCH_TREEHOUSE_PROGRAM is not set; fetch treehouse with \
             `node apps/desktop/scripts/prepare-treehouse-sidecar.mjs --dest target/treehouse` \
             and point the variable at the binary"
        )
    });
    Treehouse::new(program, data_dir).expect("treehouse private home")
}

/// Runs git in `dir` with global and system config pinned to missing files, so the machine's own
/// ignore rules and identity cannot change what a test sees.
pub(crate) fn run_git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
        .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
