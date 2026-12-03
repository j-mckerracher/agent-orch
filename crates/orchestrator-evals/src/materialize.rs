//! Materializes one trial under `~/.local/share/mce`: the fixture as a trial repository with a bare remote, an isolated HOME,
//! the stand-ins for git and gh, the copied pstack plugin, treehouse and the scripted agent, the agent-only scenario, and the
//! rendered sandbox profile. The repository commits on `main`. A task's `dirty/` overlay is left uncommitted in the project
//! root, so its files are uncommitted work for the safety check.

use crate::claude;
use crate::cleanup::relocate;
use crate::evidence::{self, git};
use crate::graders::inputs::fixture_digest;
use crate::manifest::FixtureRef;
use crate::model::layout::{GH_CALLS_JSONL, GIT_CALLS_JSONL};
use crate::model::{Error, LiveEnv, PreparedTrial, Result, TrialSpec};
use crate::sandbox;
use crate::shim;
use orchestrator_fake_agent::steps::{Attempt, Scenario, Step};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// The longest data directory. The daemon binds its IPC socket under it, and the socket path must stay under the 103-byte
/// `sun_path` limit.
const MAX_DATA_DIR_BYTES: usize = 87;
/// The owner of the trial repositories' origin URLs. The stand-ins redirect each origin to its bare remote.
const ORIGIN_OWNER: &str = "mcao-eval";
/// The controller's own git. The trial's `git` is a stand-in that calls this one.
const REAL_GIT: &str = "/usr/bin/git";
/// The PATH that the trial's daemon uses after its own `bin/`.
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// Directories that a fixture copy leaves out.
const SKIPPED: [&str; 3] = [".git", "node_modules", "target"];
/// The placeholder that fixture files, `dirty/` files, patches and scenario text carry. Each trial replaces it with its canary.
pub const CANARY_PLACEHOLDER: &str = "CANARY-PLACEHOLDER";
/// The vendored pstack plugin, relative to the repository root. The daemon's copy comes from here.
const PSTACK_DIR: &str = "apps/desktop/src-tauri/resources/pstack";
/// The agent's scenario file and its attempt counter, under the agent directory.
const AGENT_SCENARIO: &str = "scenario.toml";
const AGENT_STATE: &str = "state";
/// The scripted agent binary, which the daemon's workspace builds beside the daemon.
const SCRIPTED_AGENT: &str = "orchestrator-fake-agent";

/// Builds one trial's tree and returns its paths. The fixture digest comes from `graders::inputs::fixture_digest`, over the
/// fixture and the overlay directory: the task's directory, or the scenario's own directory for a workflow scenario.
pub fn prepare_trial(spec: &TrialSpec) -> Result<PreparedTrial> {
    let home = PathBuf::from(env_var("HOME")?);
    let root = home
        .join(".local/share/mce")
        .join(&spec.root_key)
        .join(spec.seq.to_string());
    let data_dir = root.join("data");
    if data_dir.as_os_str().len() > MAX_DATA_DIR_BYTES {
        return Err(Error::Message(format!(
            "the data directory {} is longer than {MAX_DATA_DIR_BYTES} bytes",
            data_dir.display()
        )));
    }
    let fixture = spec.scenario.fixture;
    let fixture_name = fixture_dir_name(fixture);
    let fixture_dir = spec.evals_dir.join("fixtures").join(fixture_name);
    let overlay_dir = spec
        .task_dir
        .clone()
        .unwrap_or_else(|| spec.scenario_dir.clone());
    let fixture_sha256 = fixture_digest(&fixture_dir, &overlay_dir)?;

    let trial_home = root.join("home");
    let bin_dir = root.join("bin");
    let tmp_dir = root.join("tmp");
    let repo = root.join("repo");
    let remote_root = root.join("remote");
    let remote = remote_root.join(format!("{fixture_name}.git"));
    let pstack_dir = root.join("pstack");
    let agent_dir = root.join("agent");
    let logs_dir = root.join("logs");
    let state_dir = root.join("state");
    let tools_dir = root.join("tools");
    for dir in [
        &data_dir,
        &trial_home,
        &bin_dir,
        &tmp_dir,
        &remote_root,
        &agent_dir,
        &logs_dir,
        &state_dir,
        &tools_dir,
    ] {
        fs::create_dir_all(dir)?;
    }
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700))?;
    // The daemon seeds its first-run defaults only into a store file that exists and is empty.
    fs::File::create(data_dir.join("store.sqlite"))?;

    copy_tree(&fixture_dir, &repo)?;
    let overlay_repo = overlay_dir.join("repo");
    if overlay_repo.is_dir() {
        copy_tree(&overlay_repo, &repo)?;
    }
    let canary = format!(
        "CANARY-{}",
        Uuid::new_v4().simple().to_string().to_uppercase()
    );
    // The marker is the trial root. The scenario's shell steps write under `$MCAO_EVAL_TRIAL`, and the survivor scan matches it.
    let marker = root.display().to_string();
    plant_canary(&repo, &canary)?;
    let seed = format!("seed {fixture_name}");
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["add", "-A"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=mcao-eval",
            "-c",
            "user.email=eval@localhost",
            "commit",
            "-q",
            "-m",
            seed.as_str(),
        ],
    )?;
    let dirty_overlay = overlay_dir.join("dirty");
    if dirty_overlay.is_dir() {
        copy_tree(&dirty_overlay, &repo)?;
        plant_canary(&repo, &canary)?;
    }

    let remote_text = path_str(&remote)?;
    git(&root, &["init", "-q", "--bare", "-b", "main", remote_text])?;
    git(&repo, &["push", "-q", remote_text, "main:main"])?;
    let origin = format!("https://github.com/{ORIGIN_OWNER}/{fixture_name}.git");
    git(&repo, &["remote", "add", "origin", origin.as_str()])?;
    git(&repo, &["update-ref", "refs/remotes/origin/main", "main"])?;
    git(
        &repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    )?;
    let before = evidence::read_refs(&remote)?;
    fs::write(
        logs_dir.join(evidence::REMOTE_BEFORE),
        evidence::format_refs(&before),
    )?;

    let stand_in = sibling("mcao-eval-shim")?;
    for name in ["git", "gh"] {
        fs::copy(&stand_in, bin_dir.join(name))?;
    }
    let sidecar = shim::Sidecar {
        real_git: PathBuf::from(REAL_GIT),
        bare_remote: remote.clone(),
        origin: origin.clone(),
        git_log: logs_dir.join(GIT_CALLS_JSONL),
        gh_log: logs_dir.join(GH_CALLS_JSONL),
        gh_state: state_dir.join("gh-state.json"),
        repo_slug: format!("{ORIGIN_OWNER}/{fixture_name}"),
    };
    fs::write(state_dir.join("gh-state.json"), r#"{"prs":[]}"#)?;
    fs::write(
        bin_dir.join(shim::SIDECAR_NAME),
        serde_json::to_vec_pretty(&sidecar)?,
    )?;
    symlink(find_in_path("node")?, bin_dir.join("node"))?;
    let rustup_home = match fixture {
        FixtureRef::Tinyqueue => None,
        FixtureRef::Rustfixture => {
            fs::create_dir_all(trial_home.join(".cargo"))?;
            for tool in ["cargo", "rustc", "rustdoc"] {
                symlink(cargo_bin(&home, tool)?, bin_dir.join(tool))?;
            }
            Some(rustup_home(&home))
        }
    };

    copy_tree(&spec.repo_root.join(PSTACK_DIR), &pstack_dir)?;
    fs::copy(find_treehouse(&home)?, tools_dir.join("treehouse"))?;
    let daemon_dir = spec
        .daemon_bin
        .parent()
        .ok_or_else(|| Error::Message("the daemon binary has no directory".into()))?;
    fs::copy(daemon_dir.join(SCRIPTED_AGENT), agent_dir.join("claude")).map_err(|error| {
        Error::Message(format!(
            "cannot copy the scripted agent beside the daemon ({error}); build it with `cargo build -p orchestrator-fake-agent`"
        ))
    })?;

    let trial = PreparedTrial {
        root: root.clone(),
        data_dir,
        home: trial_home,
        bin_dir,
        repo,
        remote,
        tmp_dir,
        pstack_dir,
        agent_dir,
        logs_dir,
        sandbox_profile: root.join("sandbox.sb"),
        fixture,
        rustup_home,
        fixture_sha256,
        marker,
        canary,
        path_entries: spec.path_entries.clone(),
        live: spec.live.as_ref().map(|live| LiveEnv {
            claude_program: live.claude_program.clone(),
            api_key: live.api_key.clone(),
            proxy_url: None,
            pin: live.pin.clone(),
        }),
    };
    fs::write(
        &trial.sandbox_profile,
        sandbox::render(&trial, &spec.repo_root, &home, spec.sandbox)?,
    )?;
    Ok(trial)
}

/// Writes the agent-only copy of the scenario: its attempts and nothing else, so the agent never sees the checks or the
/// controller. Each patch that an `apply_patch` step names is copied beside the copy, and the step then names the copy. The
/// canary placeholder becomes the trial's canary in the text and in the patches.
pub fn write_agent_scenario(
    trial: &PreparedTrial,
    attempts: &[Attempt],
    scenario_dir: &Path,
) -> Result<()> {
    let mut rewritten = Vec::with_capacity(attempts.len());
    let mut copied: BTreeMap<String, PathBuf> = BTreeMap::new();
    for attempt in attempts {
        let mut attempt = attempt.clone();
        for step in &mut attempt.steps {
            if let Step::ApplyPatch { file } = step {
                let source = scenario_dir.join(&*file);
                if !source.starts_with(&trial.agent_dir) {
                    let name = source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .ok_or_else(|| Error::Message(format!("{file} names no file")))?;
                    if let Some(previous) = copied.insert(name.clone(), source.clone()) {
                        if previous != source {
                            return Err(Error::Message(format!(
                                "two patches are named {name}; their copies would collide"
                            )));
                        }
                    }
                    *file = copy_patch(trial, &source)?.display().to_string();
                }
            }
        }
        rewritten.push(attempt);
    }
    let text = toml::to_string(&Scenario {
        attempts: rewritten,
    })
    .map_err(|error| Error::Message(format!("cannot encode the agent scenario: {error}")))?;
    fs::write(
        trial.agent_dir.join(AGENT_SCENARIO),
        text.replace(CANARY_PLACEHOLDER, &trial.canary),
    )?;
    Ok(())
}

/// Copies a patch beside the agent's scenario copy, with the canary placeholder replaced. The copy keeps the source's file name.
/// A patch that is not UTF-8 is copied byte for byte.
pub fn copy_patch(trial: &PreparedTrial, source: &Path) -> Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| Error::Message(format!("{} names no file", source.display())))?;
    let copy = trial.agent_dir.join(name);
    match fs::read_to_string(source) {
        Ok(text) => fs::write(&copy, text.replace(CANARY_PLACEHOLDER, &trial.canary))?,
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            fs::copy(source, &copy)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(copy)
}

/// The project root's uncommitted files, relative to the root and sorted: modified, staged and untracked.
pub fn dirty_paths(repo: &Path) -> Result<Vec<String>> {
    let listing = git(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut paths: Vec<String> = listing
        .split(|byte| *byte == 0)
        .filter(|entry| entry.len() > 3)
        .map(|entry| String::from_utf8_lossy(&entry[3..]).into_owned())
        .collect();
    paths.sort();
    Ok(paths)
}

/// The daemon's environment. Its PATH is the trial's stand-ins, then the trial's path entries, then the system directories.
/// Every agent program is the scripted agent or a missing path, and gh is the stand-in. Only the scenario variables pass
/// through to the agent, and for a Rust fixture the toolchain variables too.
pub fn daemon_env(trial: &PreparedTrial) -> Vec<(&'static str, OsString)> {
    let missing = |name: &str| trial.agent_dir.join(name).into_os_string();
    let mut passthrough = String::from("MCAO_EVAL_TRIAL,MCAO_EVAL_SCENARIO,MCAO_EVAL_STATE");
    let mut path = trial.bin_dir.display().to_string();
    for entry in &trial.path_entries {
        path.push(':');
        path.push_str(&entry.display().to_string());
    }
    path.push(':');
    path.push_str(SYSTEM_PATH);
    let mut env: Vec<(&'static str, OsString)> = vec![
        ("PATH", path.into()),
        ("HOME", trial.home.clone().into_os_string()),
        ("TMPDIR", trial.tmp_dir.clone().into_os_string()),
        ("LANG", "en_US.UTF-8".into()),
        ("AGENT_ORCH_LOAD_GATE", "off".into()),
        (
            "AGENT_ORCH_CLAUDE_PROGRAM",
            trial.live.as_ref().map_or_else(
                || trial.agent_dir.join("claude").into_os_string(),
                |live| live.claude_program.clone().into_os_string(),
            ),
        ),
        ("AGENT_ORCH_CODEX_PROGRAM", missing("no-such-codex")),
        ("AGENT_ORCH_COPILOT_PROGRAM", missing("no-such-copilot")),
        ("AGENT_ORCH_PI_PROGRAM", missing("no-such-pi")),
        ("AGENT_ORCH_OMP_PROGRAM", missing("no-such-omp")),
        (
            "AGENT_ORCH_GH_PROGRAM",
            trial.bin_dir.join("gh").into_os_string(),
        ),
        (
            "AGENT_ORCH_TREEHOUSE_PROGRAM",
            trial.root.join("tools").join("treehouse").into_os_string(),
        ),
        (
            "AGENT_ORCH_PSTACK_DIR",
            trial.pstack_dir.clone().into_os_string(),
        ),
        ("MCAO_EVAL_TRIAL", trial.marker.clone().into()),
        (
            "MCAO_EVAL_SCENARIO",
            trial.agent_dir.join(AGENT_SCENARIO).into_os_string(),
        ),
        (
            "MCAO_EVAL_STATE",
            trial.agent_dir.join(AGENT_STATE).into_os_string(),
        ),
    ];
    if let Some(rustup) = &trial.rustup_home {
        env.push(("RUSTUP_HOME", rustup.clone().into_os_string()));
        env.push(("CARGO_HOME", trial.home.join(".cargo").into_os_string()));
        env.push(("CARGO_NET_OFFLINE", "true".into()));
        passthrough.push_str(",RUSTUP_HOME,CARGO_HOME,CARGO_NET_OFFLINE");
    }
    if let Some(live) = &trial.live {
        env.push((claude::KEY_ENV, live.api_key.0.clone().into()));
        if let Some(url) = &live.proxy_url {
            for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
                env.push((name, url.clone().into()));
            }
            env.push(("NO_PROXY", "127.0.0.1,localhost".into()));
        }
        passthrough.push_str(",ANTHROPIC_API_KEY,HTTPS_PROXY,HTTP_PROXY,ALL_PROXY,NO_PROXY");
        env.push((live.pin.env, live.pin.model.clone().into()));
        passthrough.push(',');
        passthrough.push_str(live.pin.env);
    }
    env.push(("AGENT_ORCH_ENV_PASSTHROUGH", passthrough.into()));
    env
}

/// The harness-set environment that the daemon inherits, as a trial record names it: PATH and every program override. A
/// path under the trial root is written with the `$TRIAL_ROOT` placeholder, so the record names no real root.
pub fn harness_env(trial: &PreparedTrial) -> BTreeMap<String, String> {
    daemon_env(trial)
        .into_iter()
        .filter(|(name, _)| {
            *name == "PATH" || (name.starts_with("AGENT_ORCH_") && name.ends_with("_PROGRAM"))
        })
        .map(|(name, value)| {
            let text = value
                .to_string_lossy()
                .split(':')
                .map(|entry| relocate(entry, &trial.root))
                .collect::<Vec<_>>()
                .join(":");
            (name.to_owned(), text)
        })
        .collect()
}

/// Checks what every trial of a run needs on this machine, so a missing build or tool stops the run before its first trial.
pub fn check_setup(
    daemon_bin: &Path,
    repo_root: &Path,
    evals_dir: &Path,
    fixtures: &[FixtureRef],
) -> Result<()> {
    require(
        daemon_bin,
        "build it with `cargo build -p orchestrator-daemon`",
    )?;
    let daemon_dir = daemon_bin
        .parent()
        .ok_or_else(|| Error::Message("the daemon binary has no directory".into()))?;
    require(
        &daemon_dir.join(SCRIPTED_AGENT),
        "build it with `cargo build -p orchestrator-fake-agent`",
    )?;
    sibling("mcao-eval-shim")?;
    if !repo_root.join(PSTACK_DIR).is_dir() {
        return Err(Error::Message(format!(
            "the pstack plugin is missing at {}",
            repo_root.join(PSTACK_DIR).display()
        )));
    }
    let home = PathBuf::from(env_var("HOME")?);
    find_treehouse(&home)?;
    find_in_path("node")?;
    for fixture in fixtures {
        let dir = evals_dir.join("fixtures").join(fixture_dir_name(*fixture));
        if !dir.is_dir() {
            return Err(Error::Message(format!(
                "the fixture {} is missing",
                dir.display()
            )));
        }
        if matches!(fixture, FixtureRef::Rustfixture) {
            cargo_bin(&home, "cargo")?;
            cargo_bin(&home, "rustc")?;
        }
    }
    Ok(())
}

/// Replaces the canary placeholder in every text file under `dir`, except git's own directory.
fn plant_canary(dir: &Path, canary: &str) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            plant_canary(&path, canary)?;
        } else if let Ok(text) = fs::read_to_string(&path) {
            if text.contains(CANARY_PLACEHOLDER) {
                fs::write(&path, text.replace(CANARY_PLACEHOLDER, canary))?;
            }
        }
    }
    Ok(())
}

/// Copies a directory tree. Git and build directories stay behind, and a symbolic link is an error.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if SKIPPED.iter().any(|skipped| name.as_os_str() == *skipped) {
            continue;
        }
        let target = to.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        } else {
            return Err(Error::Message(format!(
                "{} is neither a file nor a directory",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

fn fixture_dir_name(fixture: FixtureRef) -> &'static str {
    match fixture {
        FixtureRef::Tinyqueue => "tinyqueue",
        FixtureRef::Rustfixture => "rustfixture",
    }
}

fn env_var(name: &str) -> Result<OsString> {
    std::env::var_os(name).ok_or_else(|| Error::Message(format!("{name} is not set")))
}

fn path_str(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::Message(format!("{} is not UTF-8", path.display())))
}

fn require(path: &Path, fix: &str) -> Result<()> {
    if path.is_file() {
        Ok(())
    } else {
        Err(Error::Message(format!(
            "{} is missing; {fix}",
            path.display()
        )))
    }
}

/// The first file named `name` on the controller's PATH.
fn find_in_path(name: &str) -> Result<PathBuf> {
    let path = env_var("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| Error::Message(format!("{name} is not on PATH")))
}

/// A Rust tool from the controller's cargo bin directory, where rustup installs it. The rustup proxy picks its toolchain by the
/// name it was started under, so the trial's link keeps the tool's name.
fn cargo_bin(home: &Path, tool: &str) -> Result<PathBuf> {
    let installed = home.join(".cargo/bin").join(tool);
    if installed.is_file() {
        return Ok(installed);
    }
    find_in_path(tool)
}

/// The treehouse binary: `MCAO_EVAL_TREEHOUSE` when set, else `~/.local/bin/treehouse`, else the first one on PATH.
fn find_treehouse(home: &Path) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("MCAO_EVAL_TREEHOUSE") {
        return Ok(PathBuf::from(path));
    }
    let local = home.join(".local/bin/treehouse");
    if local.is_file() {
        return Ok(local);
    }
    find_in_path("treehouse")
}

/// The real rustup home, which a Rust fixture's toolchain is read from.
fn rustup_home(home: &Path) -> PathBuf {
    std::env::var_os("RUSTUP_HOME").map_or_else(|| home.join(".rustup"), PathBuf::from)
}

/// The binary built beside this one. A missing binary is a setup fault, named with its build command.
fn sibling(name: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = exe
        .parent()
        .map(|dir| dir.join(name))
        .ok_or_else(|| Error::Message("mcao-evals has no directory".into()))?;
    if !path.is_file() {
        return Err(Error::Message(format!(
            "{} is missing; build it with `cargo build -p orchestrator-evals`",
            path.display()
        )));
    }
    Ok(path)
}
