use std::ffi::OsStr;
use std::process::Command;

use crate::Error;

/// Git for Windows rejects paths over MAX_PATH unless this is set. A data
/// directory plus the 69-character task id (`task-` + 64 hex) and Git's ref
/// lock/reflog suffixes can pass 259 characters. It is a no-op elsewhere.
pub(super) const LONG_PATHS: [&str; 2] = ["-c", "core.longpaths=true"];

/// The `-c` settings every Git call inside an agent's slot runs with. The agent can write
/// config and hooks into its slot, so these win over them: a hook or fsmonitor it wrote never
/// runs under the daemon. Command-line config outranks every file the agent can edit.
const SLOT_GUARD: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];

/// A Git command for a directory inside an agent's slot, with the [`SLOT_GUARD`] settings. Every
/// daemon-run Git call in a slot starts here, so none is added without them.
pub fn slot_git_command(slot: &std::path::Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(slot).args(LONG_PATHS).args(SLOT_GUARD);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

/// The identity the daemon commits a task's candidate with, and the identity an agent commits
/// with in its slot. One identity, so agent and daemon commits read alike.
pub const AGENT_NAME: &str = "Agent Orchestrator";
pub const AGENT_EMAIL: &str = "agent-orch@localhost";

/// The Git environment a task worker below Full runs with. Git never prompts for a credential,
/// never runs a credential helper or a hook, and commits as [`AGENT_NAME`]. Auto denies
/// `git config`, so the agent cannot set an identity itself. The supervisor sets this for task
/// launches below Full only.
pub const TASK_GIT_GUARD_ENV: [(&str, &str); 10] = [
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_CONFIG_COUNT", "2"),
    ("GIT_CONFIG_KEY_0", "credential.helper"),
    ("GIT_CONFIG_VALUE_0", ""),
    ("GIT_CONFIG_KEY_1", "core.hooksPath"),
    ("GIT_CONFIG_VALUE_1", "/dev/null"),
    ("GIT_AUTHOR_NAME", AGENT_NAME),
    ("GIT_AUTHOR_EMAIL", AGENT_EMAIL),
    ("GIT_COMMITTER_NAME", AGENT_NAME),
    ("GIT_COMMITTER_EMAIL", AGENT_EMAIL),
];

/// The Git environment an owner of its pull request runs with (DPES-1108). It is the task guard
/// except that Git may authenticate, through `gh`'s credential helper, so the owner can push. The
/// reset of the inherited helpers comes first, so only `gh` answers.
pub const TASK_GIT_PUSH_GUARD_ENV: [(&str, &str); 12] = [
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_CONFIG_COUNT", "3"),
    ("GIT_CONFIG_KEY_0", "credential.helper"),
    ("GIT_CONFIG_VALUE_0", ""),
    ("GIT_CONFIG_KEY_1", "credential.helper"),
    ("GIT_CONFIG_VALUE_1", "!gh auth git-credential"),
    ("GIT_CONFIG_KEY_2", "core.hooksPath"),
    ("GIT_CONFIG_VALUE_2", "/dev/null"),
    ("GIT_AUTHOR_NAME", AGENT_NAME),
    ("GIT_AUTHOR_EMAIL", AGENT_EMAIL),
    ("GIT_COMMITTER_NAME", AGENT_NAME),
    ("GIT_COMMITTER_EMAIL", AGENT_EMAIL),
];

/// Parent variables an owner's launch forwards for credentials: `gh` config only. `SSH_AUTH_SOCK`
/// is never forwarded so an owner cannot authenticate to unrelated hosts over the user's SSH agent.
const PUSH_GUARD_ENV_NAMES: [&str; 1] = ["GH_CONFIG_DIR"];

/// Which Git guard a launch runs under (DPES-1108). `Local` is a task below Full: no credential,
/// no hooks. `Push` is an owner: credentials come from `gh`, hooks stay off. `None` is every
/// other launch, including Full, which is unrestricted by definition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GitGuard {
    #[default]
    None,
    Local,
    Push,
}

impl GitGuard {
    /// The environment this guard sets after the baseline allowlist.
    pub fn env(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::None => &[],
            Self::Local => &TASK_GIT_GUARD_ENV,
            Self::Push => &TASK_GIT_PUSH_GUARD_ENV,
        }
    }

    /// The parent variable names this guard forwards, beyond the caller's own.
    pub fn env_names(self) -> &'static [&'static str] {
        match self {
            Self::Push => &PUSH_GUARD_ENV_NAMES,
            Self::None | Self::Local => &[],
        }
    }
}

/// Run the system Git executable from `dir` and return trimmed stdout.
/// Args are passed as-is (no encoding); the working directory and every
/// argument is a literal value, never a user-controlled option.
pub(super) fn git<I, A>(step: &'static str, dir: &std::path::Path, args: I) -> Result<String, Error>
where
    I: IntoIterator<Item = A>,
    A: AsRef<OsStr>,
{
    let stdout = git_bytes(step, dir, args)?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// [`git`] for a directory inside an agent's slot: same output, run with [`SLOT_GUARD`].
pub(super) fn slot_git<I, A>(
    step: &'static str,
    slot: &std::path::Path,
    args: I,
) -> Result<String, Error>
where
    I: IntoIterator<Item = A>,
    A: AsRef<OsStr>,
{
    let stdout = slot_git_bytes(step, slot, args)?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// [`slot_git`] without trimming, for output whose leading bytes matter, such as `status -z`.
pub(super) fn slot_git_bytes<I, A>(
    step: &'static str,
    slot: &std::path::Path,
    args: I,
) -> Result<Vec<u8>, Error>
where
    I: IntoIterator<Item = A>,
    A: AsRef<OsStr>,
{
    let output = slot_git_command(slot)
        .args(args)
        .output()
        .map_err(Error::Io)?;
    if !output.status.success() {
        return Err(Error::Git {
            step,
            status: output.status,
            stderr: super::error::first_line(&output.stderr),
        });
    }
    Ok(output.stdout)
}

pub(super) fn git_bytes<I, A>(
    step: &'static str,
    dir: &std::path::Path,
    args: I,
) -> Result<Vec<u8>, Error>
where
    I: IntoIterator<Item = A>,
    A: AsRef<OsStr>,
{
    let mut command = Command::new("git");
    command.current_dir(dir).args(LONG_PATHS).args(args);
    // A replacement ref must not change what a listing or diff reads: MCAO reads the commits the branch holds.
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command.output().map_err(Error::Io)?;
    if !output.status.success() {
        return Err(Error::Git {
            step,
            status: output.status,
            stderr: super::error::first_line(&output.stderr),
        });
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The agent's guard carries the identity the daemon has always committed with, so agent
    /// and daemon commits read the same. Auto denies `git config`, so the env is the only way
    /// an agent gets an identity.
    /// An owner's guard keeps the prompt and the hooks off, resets the inherited helpers, and
    /// answers only from `gh`, so a push authenticates without a prompt or a helper of the user's.
    #[test]
    fn the_push_guard_authenticates_through_gh_and_keeps_prompts_and_hooks_off() {
        let env = |key: &str| {
            TASK_GIT_PUSH_GUARD_ENV
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
        };
        assert_eq!(env("GIT_TERMINAL_PROMPT"), Some("0"));
        assert_eq!(env("GIT_CONFIG_COUNT"), Some("3"));
        assert_eq!(env("GIT_CONFIG_KEY_0"), Some("credential.helper"));
        assert_eq!(env("GIT_CONFIG_VALUE_0"), Some(""));
        assert_eq!(env("GIT_CONFIG_KEY_1"), Some("credential.helper"));
        assert_eq!(env("GIT_CONFIG_VALUE_1"), Some("!gh auth git-credential"));
        assert_eq!(env("GIT_CONFIG_KEY_2"), Some("core.hooksPath"));
        assert_eq!(env("GIT_CONFIG_VALUE_2"), Some("/dev/null"));
        assert_eq!(env("GIT_AUTHOR_EMAIL"), Some(AGENT_EMAIL));
    }

    #[test]
    fn only_an_owner_forwards_its_gh_config_dir() {
        assert_eq!(GitGuard::Push.env_names(), ["GH_CONFIG_DIR"]);
        assert!(!GitGuard::Push.env_names().contains(&"SSH_AUTH_SOCK"));
        assert!(GitGuard::Local.env_names().is_empty());
        assert!(GitGuard::None.env_names().is_empty());
        assert!(GitGuard::None.env().is_empty());
        assert_eq!(GitGuard::Local.env(), &TASK_GIT_GUARD_ENV[..]);
    }

    #[test]
    fn the_task_guard_commits_as_the_daemon_does() {
        assert_eq!(AGENT_NAME, "Agent Orchestrator");
        assert_eq!(AGENT_EMAIL, "agent-orch@localhost");
        let env = |key: &str| {
            TASK_GIT_GUARD_ENV
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
        };
        for key in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
            assert_eq!(env(key), Some(AGENT_NAME), "{key}");
        }
        for key in ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
            assert_eq!(env(key), Some(AGENT_EMAIL), "{key}");
        }
        // A hook the agent wrote never runs: the hooks path points at nothing.
        assert_eq!(env("GIT_CONFIG_KEY_1"), Some("core.hooksPath"));
        assert_eq!(env("GIT_CONFIG_VALUE_1"), Some("/dev/null"));
    }
}
