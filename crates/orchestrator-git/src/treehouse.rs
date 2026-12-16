//! The bundled treehouse program (github.com/kunchenguid/treehouse, v3.1.8).
//!
//! Treehouse keeps a pool of worktree slots under `<root>/.treehouse/` and
//! leases one to a task. A returned slot is reset and handed out again, so
//! later tasks reuse it. [`crate::create_task_worktree`] pins each lease to the
//! commit it resolved and names the task branch.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use orchestrator_private_fs::{create_private_dir, create_private_file};
use serde_json::Value;

use crate::error::{stderr_detail, Error};
#[cfg(windows)]
use crate::git_path;
use crate::process::{run_bounded, RunError};

/// Slots treehouse may hold, written to the private config so the pool never
/// falls back to treehouse's default.
pub(crate) const MAX_TREES: u32 = 1024;

#[cfg(not(test))]
const GET_TIMEOUT: Duration = Duration::from_secs(300);
/// Long enough for a real slot to be created, short enough for the timeout test.
#[cfg(test)]
const GET_TIMEOUT: Duration = Duration::from_secs(20);
const RETURN_TIMEOUT: Duration = Duration::from_secs(60);
/// `status --json` lists every slot of the pool, so the cap covers a full pool of `MAX_TREES`.
const MAX_STDOUT_BYTES: usize = 1024 * 1024;
const STATUS_TIMEOUT: Duration = Duration::from_secs(60);
const DESTROY_TIMEOUT: Duration = Duration::from_secs(300);
/// Exit status of `treehouse return` for a dirty slot it did not return.
const DIRTY_EXIT_CODE: i32 = 3;

/// Outcome of returning a leased slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Released {
    /// The slot was reset and can be leased again.
    Returned,
    /// The slot has uncommitted changes, so it stays leased for inspection.
    Dirty,
}

/// A slot of a repository's treehouse pool, as `treehouse status --json` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreehouseSlotStatus {
    /// The slot's name in its pool, such as `1`.
    pub name: String,
    /// The slot's worktree directory.
    pub path: PathBuf,
    /// The state treehouse reports for the slot.
    pub status: SlotStatus,
    /// The holder of the slot's lease, or `None` when the slot is not leased.
    pub lease_holder: Option<String>,
}

/// A slot state, named as treehouse names it. Only `Available` is idle. A name this crate does
/// not know is kept as `Other`, so a newer treehouse never breaks the listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotStatus {
    Available,
    Dirty,
    InUse,
    Leased,
    /// The caller's working directory is inside the slot.
    YouAreHere,
    Damaged,
    Locked,
    Unverified,
    Other(String),
}

impl SlotStatus {
    fn parse(text: &str) -> Self {
        match text {
            "available" => Self::Available,
            "dirty" => Self::Dirty,
            "in-use" => Self::InUse,
            "leased" => Self::Leased,
            "you're here" => Self::YouAreHere,
            "damaged" => Self::Damaged,
            "locked" => Self::Locked,
            "unverified" => Self::Unverified,
            other => Self::Other(other.to_string()),
        }
    }
}

/// The bundled treehouse program and the private home it runs in.
pub struct Treehouse {
    program: PathBuf,
    home: PathBuf,
}

impl Treehouse {
    /// Uses the treehouse program at `program`, and writes its private config under `data_dir`.
    pub fn new(program: impl Into<PathBuf>, data_dir: &Path) -> Result<Self, Error> {
        let home = data_dir.join("treehouse-home");
        let config_dir = home.join(".config").join("treehouse");
        create_private_dir(&config_dir)?;
        let config = config_dir.join("config.toml");
        create_private_file(&config)?;
        std::fs::write(&config, format!("max_trees = {MAX_TREES}\n"))?;
        Ok(Self {
            program: program.into(),
            home,
        })
    }

    /// Leases a slot for `lease_holder` and returns its path. `base` is a local
    /// branch to cut from; `None` lets treehouse infer one, which is fine because
    /// the caller pins the commit afterwards.
    pub(crate) fn get(
        &self,
        root: &Path,
        repo: &Path,
        base: Option<&str>,
        lease_holder: &str,
    ) -> Result<PathBuf, Error> {
        let mut args = vec![
            "get",
            "--lease",
            "--json",
            "--no-fetch",
            "--lease-holder",
            lease_holder,
            "--worktree-path",
            "{pool}/{slot}/{repo}",
        ];
        if let Some(base) = base {
            args.extend(["--base", base]);
        }
        let output = run("get", GET_TIMEOUT, self.command(root, repo, args))?;
        if !output.status.success() {
            if String::from_utf8_lossy(&output.stderr).contains("worktrees are in use") {
                return Err(Error::WorktreePoolFull);
            }
            return Err(failed("get", output));
        }
        let lease: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
            Error::TreehouseUnavailable {
                detail: format!("lease output is not JSON: {error}"),
            }
        })?;
        lease
            .get("path")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .ok_or_else(|| Error::TreehouseUnavailable {
                detail: "lease output has no path".into(),
            })
    }

    /// Returns the slot at `path`, only while `lease_holder` still holds it. Never
    /// forces: a dirty slot is reported as [`Released::Dirty`] and left leased.
    pub(crate) fn ret(
        &self,
        root: &Path,
        path: &Path,
        lease_holder: &str,
    ) -> Result<Released, Error> {
        let args: [&OsStr; 4] = [
            OsStr::new("return"),
            path.as_os_str(),
            OsStr::new("--if-lease-holder"),
            OsStr::new(lease_holder),
        ];
        let output = run("return", RETURN_TIMEOUT, self.command(root, root, args))?;
        match output.status.code() {
            Some(0) => Ok(Released::Returned),
            Some(DIRTY_EXIT_CODE) => Ok(Released::Dirty),
            _ => Err(failed("return", output)),
        }
    }

    /// The slots of `repo`'s pool under `root`. Treehouse picks the pool from its working
    /// directory, so the command runs in `repo`.
    pub fn status(&self, root: &Path, repo: &Path) -> Result<Vec<TreehouseSlotStatus>, Error> {
        // Treehouse's recovery scan compares path spellings against its lease records.
        #[cfg(windows)]
        let (root, repo) = (&git_path::for_git(root), &git_path::for_git(repo));
        let output = run(
            "status",
            STATUS_TIMEOUT,
            self.command(root, repo, ["status", "--json"]),
        )?;
        if !output.status.success() {
            return Err(failed("status", output));
        }
        parse_status(&output.stdout)
    }

    /// Removes the idle slot at `path`. The only flag is `--yes`: treehouse removes a slot that is
    /// clean, merged, idle and unleased, and exits non-zero for any other, which this returns as
    /// an error. No `--include-*` flag is ever passed.
    pub fn destroy(&self, root: &Path, path: &Path) -> Result<(), Error> {
        let output = run("destroy", DESTROY_TIMEOUT, self.destroy_command(root, path))?;
        if !output.status.success() {
            return Err(failed("destroy", output));
        }
        Ok(())
    }

    /// The destroy call, with `--yes` as its only flag.
    fn destroy_command(&self, root: &Path, path: &Path) -> Command {
        #[cfg(windows)]
        let (root, path) = (&git_path::for_git(root), &git_path::for_git(path));
        self.command(
            root,
            root,
            [OsStr::new("destroy"), path.as_os_str(), OsStr::new("--yes")],
        )
    }

    /// The treehouse child for one call, run from `cwd` with `--root` set.
    ///
    /// Treehouse reads its config and lifecycle hooks only from `HOME`, which
    /// points at the private home, so the user's hooks never run. Git still reads
    /// the user's global config, named through `GIT_CONFIG_GLOBAL`. Inherited
    /// `TREEHOUSE_*` settings are dropped; the ones treehouse needs are set here.
    fn command<I, S>(&self, root: &Path, cwd: &Path, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(&self.program);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("TREEHOUSE_") {
                command.env_remove(name);
            }
        }
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            command.env("GIT_CONFIG_GLOBAL", PathBuf::from(home).join(".gitconfig"));
        }
        command
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.longpaths")
            .env("GIT_CONFIG_VALUE_0", "true")
            .env("TREEHOUSE_VCS", "git")
            .env("TREEHOUSE_NO_UPDATE_CHECK", "1")
            .env("LC_ALL", "C")
            .arg("--root")
            .arg(root)
            .args(args);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        command
    }
}

/// Runs a treehouse command with a deadline, mapping run failures to errors.
fn run(step: &'static str, timeout: Duration, mut command: Command) -> Result<Output, Error> {
    run_bounded(&mut command, timeout, MAX_STDOUT_BYTES).map_err(|error| match error {
        RunError::Spawn(error) => Error::TreehouseUnavailable {
            detail: error.to_string(),
        },
        RunError::Timeout => Error::TreehouseTimeout { step },
        RunError::Failed(code) => Error::TreehouseUnavailable {
            detail: code.into(),
        },
    })
}

fn failed(step: &'static str, output: Output) -> Error {
    Error::TreehouseFailed {
        step,
        status: output.status,
        stderr: stderr_detail(&output.stderr),
    }
}

/// Reads `treehouse status --json`: one object per slot, each with `name`, `path`, `status`, and
/// `lease_holder`, which is empty when the slot is not leased.
fn parse_status(stdout: &[u8]) -> Result<Vec<TreehouseSlotStatus>, Error> {
    let slots: Vec<Value> =
        serde_json::from_slice(stdout).map_err(|error| Error::TreehouseUnavailable {
            detail: format!("status output is not JSON: {error}"),
        })?;
    slots.iter().map(parse_slot).collect()
}

fn parse_slot(slot: &Value) -> Result<TreehouseSlotStatus, Error> {
    let text = |key: &str| {
        slot.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| Error::TreehouseUnavailable {
                detail: format!("status entry has no {key:?} string"),
            })
    };
    let holder = text("lease_holder")?;
    Ok(TreehouseSlotStatus {
        name: text("name")?.to_string(),
        path: PathBuf::from(text("path")?),
        status: SlotStatus::parse(text("status")?),
        lease_holder: (!holder.is_empty()).then(|| holder.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{bundled_treehouse, run_git};
    use tempfile::TempDir;

    /// Treehouse reads hooks from `HOME`, so pointing `HOME` at the private home keeps the
    /// user's hooks from running.
    #[test]
    fn user_treehouse_hooks_are_not_run() {
        let base = TempDir::new().unwrap();
        let treehouse = Treehouse::new("treehouse", base.path()).unwrap();
        let command = treehouse.command(base.path(), base.path(), ["get"]);
        let env: Vec<_> = command.get_envs().collect();
        let home = treehouse.home.as_os_str();
        assert!(env.contains(&(OsStr::new("HOME"), Some(home))), "{env:?}");
        assert!(
            env.contains(&(OsStr::new("USERPROFILE"), Some(home))),
            "{env:?}"
        );
    }

    #[test]
    fn private_config_sets_the_pool_size() {
        let base = TempDir::new().unwrap();
        Treehouse::new("treehouse", base.path()).unwrap();
        let config = base
            .path()
            .join("treehouse-home/.config/treehouse/config.toml");
        assert_eq!(
            std::fs::read_to_string(config).unwrap(),
            format!("max_trees = {MAX_TREES}\n")
        );
    }

    /// A repository with one commit on `main`, a pool root beside it, and the bundled treehouse.
    fn pool_fixture() -> (TempDir, PathBuf, PathBuf, Treehouse) {
        let base = TempDir::new().unwrap();
        let repo = base.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "t@example.com"]);
        run_git(&repo, &["config", "user.name", "T"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        run_git(&repo, &["add", "base.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "initial"]);
        let root = base.path().join("worktrees");
        let treehouse = bundled_treehouse(base.path());
        (base, repo, root, treehouse)
    }

    #[test]
    fn status_json_becomes_typed_slots() {
        let stdout = br#"[
            {"name":"1","path":"/pool/1/repo","status":"leased","branch":"","detached":true,
             "flavor":"git","lease_id":"abc","lease_holder":"task-a","leased_at":"2026-11-25T13:59:02-07:00","processes":[]},
            {"name":"2","path":"/pool/2/repo","status":"available","branch":"","detached":true,
             "flavor":"git","lease_id":"","lease_holder":"","leased_at":null,"processes":[]},
            {"name":"3","path":"/pool/3/repo","status":"in-use","branch":"","detached":true,
             "flavor":"git","lease_id":"","lease_holder":"","leased_at":null,"processes":[{"pid":42,"name":"sleep"}]},
            {"name":"4","path":"/pool/4/repo","status":"you're here","branch":"","detached":true,
             "flavor":"git","lease_id":"","lease_holder":"","leased_at":null,"processes":[]},
            {"name":"5","path":"/pool/5/repo","status":"waiting","branch":"","detached":true,
             "flavor":"git","lease_id":"","lease_holder":"","leased_at":null,"processes":[]}
        ]"#;
        let slot = |name: &str, status, lease_holder: Option<&str>| TreehouseSlotStatus {
            name: name.into(),
            path: PathBuf::from(format!("/pool/{name}/repo")),
            status,
            lease_holder: lease_holder.map(String::from),
        };
        assert_eq!(
            parse_status(stdout).unwrap(),
            vec![
                slot("1", SlotStatus::Leased, Some("task-a")),
                slot("2", SlotStatus::Available, None),
                slot("3", SlotStatus::InUse, None),
                slot("4", SlotStatus::YouAreHere, None),
                slot("5", SlotStatus::Other("waiting".into()), None),
            ]
        );
    }

    #[test]
    fn status_output_that_is_not_json_is_an_error() {
        assert!(matches!(
            parse_status(b"not json"),
            Err(Error::TreehouseUnavailable { .. })
        ));
    }

    #[test]
    fn destroy_passes_only_yes_so_treehouse_refuses_anything_risky() {
        let base = TempDir::new().unwrap();
        let treehouse = Treehouse::new("treehouse", base.path()).unwrap();
        let slot = Path::new("/pool/1/repo");
        let command = treehouse.destroy_command(base.path(), slot);
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            [
                OsStr::new("--root"),
                base.path().as_os_str(),
                OsStr::new("destroy"),
                slot.as_os_str(),
                OsStr::new("--yes"),
            ]
        );
    }

    #[test]
    fn status_shows_a_lease_then_a_return_and_destroy_removes_the_slot() {
        let (_base, repo, root, treehouse) = pool_fixture();
        let slot = treehouse
            .get(&root, &repo, Some("main"), "holder-a")
            .unwrap();
        let leased = treehouse.status(&root, &repo).unwrap();
        assert_eq!(leased.len(), 1, "{leased:?}");
        assert_eq!(leased[0].path, slot);
        assert_eq!(leased[0].status, SlotStatus::Leased);
        assert_eq!(leased[0].lease_holder.as_deref(), Some("holder-a"));

        assert_eq!(
            treehouse.ret(&root, &slot, "holder-a").unwrap(),
            Released::Returned
        );
        let idle = treehouse.status(&root, &repo).unwrap();
        assert_eq!(idle[0].status, SlotStatus::Available);
        assert_eq!(idle[0].lease_holder, None);

        treehouse.destroy(&root, &slot).unwrap();
        assert!(treehouse.status(&root, &repo).unwrap().is_empty());
        assert!(!slot.exists());
    }

    #[test]
    fn destroy_refuses_a_leased_slot_and_keeps_it() {
        let (_base, repo, root, treehouse) = pool_fixture();
        let slot = treehouse
            .get(&root, &repo, Some("main"), "holder-a")
            .unwrap();
        assert!(treehouse.destroy(&root, &slot).is_err());
        assert!(slot.exists());
        assert_eq!(
            treehouse.status(&root, &repo).unwrap()[0].status,
            SlotStatus::Leased
        );
    }
}
