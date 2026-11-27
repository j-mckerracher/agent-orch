use std::cell::Cell;
use std::ffi::OsString;
use std::path::Path;

use super::*;

/// Answers every probe with one fixed run and counts the probes it was asked to make.
struct FakeProbe {
    run: ProbeRun,
    calls: Cell<usize>,
}

impl FakeProbe {
    fn answering(run: ProbeRun) -> Self {
        Self {
            run,
            calls: Cell::new(0),
        }
    }
}

impl ProbeRunner for FakeProbe {
    fn version(&self, _program: &Path, _cwd: &Path, _timeout: Duration) -> ProbeRun {
        self.calls.set(self.calls.get() + 1);
        self.run.clone()
    }
}

/// Fails the test if it is ever asked to probe.
struct NoProbe;

impl ProbeRunner for NoProbe {
    fn version(&self, program: &Path, _cwd: &Path, _timeout: Duration) -> ProbeRun {
        panic!("{} must not be probed", program.display());
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// A root with a `bin` directory, and a PATH that holds only `bin`, so no real tool is seen.
fn fixture() -> (tempfile::TempDir, std::path::PathBuf, OsString) {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let path = std::env::join_paths([&bin]).unwrap();
    (root, bin, path)
}

/// An empty file standing in for a tool on the launch PATH, executable unless `mode` says so.
fn make_tool(dir: &Path, name: &str, mode: u32) {
    let path = dir.join(name);
    std::fs::write(&path, b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = mode;
}

fn one_failure(command: &str, reason: Failure) -> Readiness {
    Readiness::NotReady(vec![CommandFailure {
        command: command.to_owned(),
        reason,
    }])
}

#[test]
fn all_ready_when_tools_resolve_and_the_known_probe_passes() {
    let (root, bin, path) = fixture();
    make_tool(&bin, "cargo", 0o755);
    make_tool(&bin, "fmtool", 0o755);
    let probe = FakeProbe::answering(ProbeRun::Succeeded);
    let commands = [argv(&["cargo", "test"]), argv(&["fmtool", "check"])];

    let readiness = check(&commands, root.path(), Some(&path), &probe);

    assert_eq!(readiness, Readiness::Ready);
    assert_eq!(
        probe.calls.get(),
        1,
        "only the known toolchain binary is probed"
    );
}

#[test]
fn a_tool_absent_from_the_launch_path_is_missing() {
    let (root, _bin, path) = fixture();
    let readiness = check(
        &[argv(&["cargo", "test"])],
        root.path(),
        Some(&path),
        &NoProbe,
    );
    assert_eq!(readiness, one_failure("cargo test", Failure::ToolMissing));
}

#[cfg(unix)]
#[test]
fn a_file_without_an_execute_bit_is_not_executable() {
    let (root, bin, path) = fixture();
    make_tool(&bin, "fmtool", 0o644);
    let readiness = check(
        &[argv(&["fmtool", "check"])],
        root.path(),
        Some(&path),
        &NoProbe,
    );
    assert_eq!(
        readiness,
        one_failure("fmtool check", Failure::NotExecutable)
    );
}

#[test]
fn a_missing_working_directory_fails_the_command_before_resolution() {
    let (root, bin, path) = fixture();
    make_tool(&bin, "cargo", 0o755);
    let missing = root.path().join("no-such-root");
    let readiness = check(&[argv(&["cargo", "test"])], &missing, Some(&path), &NoProbe);
    assert_eq!(
        readiness,
        one_failure("cargo test", Failure::WorkingDirectoryMissing)
    );
}

#[test]
fn a_failed_probe_keeps_its_one_line_reason() {
    let (root, bin, path) = fixture();
    make_tool(&bin, "cargo", 0o755);
    let probe = FakeProbe::answering(ProbeRun::Failed("no toolchain installed".into()));
    let readiness = check(
        &[argv(&["cargo", "test"])],
        root.path(),
        Some(&path),
        &probe,
    );
    assert_eq!(
        readiness,
        one_failure(
            "cargo test",
            Failure::ProbeFailed("no toolchain installed".into())
        )
    );
}

#[test]
fn a_probe_that_does_not_answer_in_time_is_a_timeout() {
    let (root, bin, path) = fixture();
    make_tool(&bin, "git", 0o755);
    let probe = FakeProbe::answering(ProbeRun::TimedOut);
    let readiness = check(
        &[argv(&["git", "status"])],
        root.path(),
        Some(&path),
        &probe,
    );
    assert_eq!(readiness, one_failure("git status", Failure::ProbeTimedOut));
}

#[test]
fn a_spent_budget_is_a_timeout_and_launches_no_probe() {
    let (root, bin, path) = fixture();
    make_tool(&bin, "cargo", 0o755);
    // The deadline is already reached by the time the check reads the clock.
    let deadline = Instant::now();
    let reason = check_command(
        &argv(&["cargo", "test"]),
        root.path(),
        Some(&path),
        &NoProbe,
        deadline,
    );
    assert_eq!(reason, Some(Failure::ProbeTimedOut));
}

#[test]
fn a_cached_result_serves_the_same_commands_until_it_ages_out() {
    let mut cache = ReadinessCache::default();
    let commands = [argv(&["cargo", "test"])];
    let now = Instant::now();
    cache.store("project-1", &commands, now, Readiness::Ready);
    assert_eq!(
        cache.fresh("project-1", &commands, now + Duration::from_secs(1)),
        Some(Readiness::Ready)
    );
    assert_eq!(cache.fresh("project-1", &commands, now + CACHE_TTL), None);
}

#[test]
fn a_changed_command_set_misses_the_cache() {
    let mut cache = ReadinessCache::default();
    let now = Instant::now();
    cache.store(
        "project-1",
        &[argv(&["cargo", "test"])],
        now,
        Readiness::Ready,
    );
    let changed = [argv(&["cargo", "clippy"])];
    assert_eq!(cache.fresh("project-1", &changed, now), None);
}

#[test]
fn the_description_names_each_failing_command_with_its_fix() {
    let failures = [
        CommandFailure {
            command: "cargo test".into(),
            reason: Failure::ToolMissing,
        },
        CommandFailure {
            command: "npm run lint".into(),
            reason: Failure::ProbeFailed("ENOENT".into()),
        },
    ];
    let text = describe(&failures);
    assert!(text.contains("`cargo test`: not found"), "{text}");
    assert!(
        text.contains("`npm run lint`: `--version` failed: ENOENT"),
        "{text}"
    );
}

#[test]
fn a_refusal_is_not_cached_so_a_fixed_tool_passes_at_once() {
    let mut cache = ReadinessCache::default();
    let commands = [argv(&["cargo", "test"])];
    let now = Instant::now();
    cache.store(
        "project-1",
        &commands,
        now,
        one_failure("cargo test", Failure::ToolMissing),
    );
    assert_eq!(cache.fresh("project-1", &commands, now), None);
}

#[test]
fn a_path_form_tool_is_resolved_but_never_probed() {
    let (root, _bin, path) = fixture();
    make_tool(root.path(), "cargo", 0o755);
    let readiness = check(
        &[argv(&["./cargo", "test"])],
        root.path(),
        Some(&path),
        &NoProbe,
    );
    assert_eq!(readiness, Readiness::Ready);
}
