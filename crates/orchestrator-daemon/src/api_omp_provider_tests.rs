//! DPES-1234: OMP as a listed agent. The capabilities row, the catalog entry, the sign-in check and the
//! executor's launcher arms, against a fake `omp` that wraps the `fake_agent` example. The fake-backed tests
//! are Unix only because the fake is a shell script; the source-resolution and locator tests run everywhere.

use std::fs;
use std::path::PathBuf;

use orchestrator_agents::omp::ResolvedOmp;
use orchestrator_agents::OmpSource;

use super::models::{SharedReads, Source};
use super::*;
#[cfg(unix)]
use crate::executor::tests::Fixture;
use crate::executor::{resolve_omp_program, ExecutorConfig};

/// Budget for each probe, catalog wait and first exec of a fake on a loaded runner. A budget that runs
/// out reads as "not installed", so the fake-backed tests allow far more time than a healthy spawn takes.
#[cfg(unix)]
const SPAWN_BUDGET: Duration = Duration::from_secs(60);

/// The `fake_agent` example, which `cargo test` builds next to the test binary.
#[cfg(unix)]
fn fake_agent() -> PathBuf {
    let mut path = std::env::current_exe().unwrap();
    path.pop();
    path.pop();
    path.push("examples");
    path.push(format!("fake_agent{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.exists(),
        "missing {}; run `cargo build -p orchestrator-daemon --examples`",
        path.display()
    );
    path
}

/// The OMP flags the fake's `--help` lists: every flag the chat argv passes, as the session tests' wrapper lists them.
#[cfg(unix)]
const OMP_HELP_FLAGS: [&str; 10] = [
    "--mode",
    "--approval-mode",
    "--tools",
    "--config",
    "--model",
    "--thinking",
    "--session-dir",
    "--resume",
    "--plan",
    "--append-system-prompt",
];

/// An `omp` that reports `omp/{version}` for `--version` and lists `flags` in `--help`. Every other call runs
/// the fake, which answers the `models --json` probe and the OMP RPC handshake.
#[cfg(unix)]
fn fake_omp_with_help(fixture: &Fixture, version: &str, flags: &[&str]) -> PathBuf {
    let help: String = flags
        .iter()
        .map(|flag| format!("echo '  {flag} <value>'\n"))
        .collect();
    let path = fixture.script(
        "fake-omp",
        &format!(
            "case \"$1\" in\n--version) echo 'omp/{version}'; exit 0;;\n--help) echo 'Usage: omp [options]'\n{help}exit 0;;\nesac\nexec '{agent}' \"$@\"\n",
            agent = fake_agent().display(),
        ),
    );
    await_executable(&path);
    path
}

#[cfg(unix)]
fn fake_omp(fixture: &Fixture, version: &str) -> PathBuf {
    fake_omp_with_help(fixture, version, &OMP_HELP_FLAGS)
}

/// A script this test has just written can fail to exec with `ETXTBSY` while a fork from another test
/// thread still holds it open for writing. Retries until the kernel accepts the exec, so the probes under
/// test never meet that race.
#[cfg(unix)]
fn await_executable(path: &Path) {
    use std::process::{Command, Stdio};

    const ETXTBSY: i32 = 26;
    let deadline = Instant::now() + SPAWN_BUDGET;
    loop {
        match Command::new(path)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(_) => return,
            Err(error) if error.raw_os_error() == Some(ETXTBSY) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{} cannot be executed: {error}", path.display()),
        }
    }
}

#[cfg(unix)]
fn api_with_omp(fixture: &Fixture, omp: PathBuf) -> DaemonApi {
    let missing = fixture.marker("no-such-agent");
    fixture.api_with(&missing, |config| {
        config.claude_program = Some(missing.clone());
        config.omp_program = Some(omp);
        config.probe_timeout = SPAWN_BUDGET;
        config.catalog_timeout = SPAWN_BUDGET;
        config.catalog_wait = SPAWN_BUDGET;
    })
}

#[cfg(unix)]
fn row<'a>(rows: &'a Value, agent: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["agent"] == agent)
        .unwrap()
}

#[cfg(unix)]
fn agent_ids(rows: &Value) -> Vec<&str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row["agent"].as_str().unwrap())
        .collect()
}

#[cfg(unix)]
fn provider_ids(response: &Value) -> Vec<&str> {
    response["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|provider| provider["id"].as_str().unwrap())
        .collect()
}

#[cfg(unix)]
fn assert_not_installed(omp: &Value) {
    assert_eq!(omp["installed"], false);
    assert_eq!(omp["launchable"], false);
    assert_eq!(omp["version"], Value::Null);
    assert_eq!(omp["capabilities"], Value::Null);
}

#[test]
fn resolve_omp_program_uses_the_located_binary_when_none_is_configured() {
    let located = ResolvedOmp {
        program: PathBuf::from("/app/Resources/omp/omp"),
        source: OmpSource::Bundled,
    };

    assert_eq!(
        resolve_omp_program(None, Some(located.clone())),
        Some(located)
    );
    assert_eq!(resolve_omp_program(None, None), None);
}

#[test]
fn resolve_omp_program_keeps_the_located_source_only_for_the_same_file() {
    let bundled = ResolvedOmp {
        program: PathBuf::from("/app/Resources/omp/omp"),
        source: OmpSource::Bundled,
    };
    let overridden = ResolvedOmp {
        program: PathBuf::from("/override/omp"),
        source: OmpSource::Override,
    };

    assert_eq!(
        resolve_omp_program(
            Some(Path::new("/app/Resources/omp/omp")),
            Some(bundled.clone())
        ),
        Some(bundled)
    );
    let elsewhere_on_path = ResolvedOmp {
        program: PathBuf::from("/usr/local/bin/omp"),
        source: OmpSource::Path,
    };
    assert_eq!(
        resolve_omp_program(Some(Path::new("/override/omp")), Some(elsewhere_on_path)),
        Some(overridden.clone())
    );
    assert_eq!(
        resolve_omp_program(Some(Path::new("/override/omp")), None),
        Some(overridden)
    );
}

#[test]
fn locate_agent_returns_the_omp_program_only_while_its_file_exists() {
    let dir = tempfile::TempDir::new().unwrap();
    let program = dir.path().join("omp");
    fs::write(&program, "").unwrap();
    let mut config = ExecutorConfig::for_data_dir(dir.path());

    config.omp_program = Some(program.clone());
    assert_eq!(config.locate_agent(OMP_AGENT), Some(program));

    config.omp_program = Some(dir.path().join("no-such-omp"));
    assert_eq!(config.locate_agent(OMP_AGENT), None);
}

#[tokio::test]
async fn read_catalog_for_omp_without_an_executable_is_unknown_and_names_the_gap() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut config = ExecutorConfig::for_data_dir(dir.path());
    config.omp_program = Some(dir.path().join("no-such-omp"));

    let catalog = config
        .read_catalog(OMP_AGENT, dir.path(), Duration::from_secs(5))
        .await;

    let catalog = serde_json::to_value(&catalog).unwrap();
    assert_eq!(catalog["agent"], "omp");
    assert_eq!(catalog["state"], "unknown");
    assert!(catalog["detail"].as_str().unwrap().contains("not found"));
}

#[cfg(unix)]
#[test]
fn agent_capabilities_lists_omp_after_the_three_legacy_rows() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp(&fixture, "19.4.0"));

    let capabilities = api.dispatch("agents.capabilities", Value::Null).unwrap();

    assert_eq!(
        agent_ids(&capabilities),
        ["codex", "claude-code", "github-copilot", "omp"]
    );
}

#[cfg(unix)]
#[test]
fn an_installed_omp_row_reports_its_binary_source_version_and_capabilities() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp(&fixture, "19.4.0"));

    let capabilities = api.dispatch("agents.capabilities", Value::Null).unwrap();
    let omp = row(&capabilities, "omp");

    assert_eq!(omp["installed"], true);
    assert_eq!(omp["launchable"], true);
    assert_eq!(omp["source"], "override");
    assert_eq!(omp["version"], "omp/19.4.0");
    assert_eq!(omp["capabilities"]["streaming"], true);
    assert_eq!(omp["capabilities"]["approvals"], true);
    assert_eq!(omp["mode_compatibility"], Value::Null);
}

#[cfg(unix)]
#[test]
fn omp_capabilities_reuse_cached_detection_for_unchanged_executable() {
    let fixture = Fixture::new();
    let calls = fixture.marker("omp.calls");
    let program = fixture.script(
        "omp-cached-version",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo call >> '{}'; echo 'omp/19.4.0'; exit 0; fi\n\
             if [ \"$1\" = \"--help\" ]; then echo '  --mode --approval-mode --print --no-session --no-skills --no-rules --no-prompt-templates --model --thinking --system-prompt'; exit 0; fi\n",
            calls.display(),
        ),
    );
    let api = api_with_omp(&fixture, program);

    let first = api.dispatch("agents.capabilities", Value::Null).unwrap();
    assert_eq!(row(&first, "omp")["installed"], true);
    assert_eq!(row(&first, "omp")["version"], "omp/19.4.0");

    let second = api.dispatch("agents.capabilities", Value::Null).unwrap();
    assert_eq!(row(&second, "omp")["installed"], true);
    assert_eq!(row(&second, "omp")["version"], "omp/19.4.0");
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap().lines().count(),
        1,
        "an unchanged OMP executable must not re-run --version on every capabilities poll"
    );
}

#[cfg(unix)]
#[test]
fn slow_cold_omp_version_probe_finishes_in_background_and_caches_launchable() {
    let fixture = Fixture::new();
    let calls = fixture.marker("omp-slow.calls");
    let program = fixture.script(
        "omp-slow-version",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo call >> '{}'; sleep 0.25; echo 'omp/19.4.0'; exit 0; fi\n\
             if [ \"$1\" = \"--help\" ]; then echo '  --mode --approval-mode --print --no-session --no-skills --no-rules --no-prompt-templates --model --thinking --system-prompt'; exit 0; fi\n",
            calls.display(),
        ),
    );
    await_executable(&program);
    let _ = std::fs::remove_file(&calls);
    let missing = fixture.marker("no-such-agent");
    let api = fixture.api_with(&missing, |config| {
        config.claude_program = Some(missing.clone());
        config.omp_program = Some(program);
        config.probe_timeout = Duration::from_millis(80);
        config.catalog_timeout = SPAWN_BUDGET;
        config.catalog_wait = SPAWN_BUDGET;
    });

    let first = api.dispatch("agents.capabilities", Value::Null).unwrap();
    let omp_first = row(&first, "omp");
    assert_eq!(omp_first["installed"], false);
    assert_eq!(omp_first["launchable"], false);
    assert_eq!(omp_first["probe_pending"], true);

    let deadline = Instant::now() + SPAWN_BUDGET;
    let mut ready = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        let next = api.dispatch("agents.capabilities", Value::Null).unwrap();
        let omp = row(&next, "omp").clone();
        if omp["launchable"] == true {
            ready = Some(omp);
            break;
        }
    }
    let omp = ready.expect("background OMP probe must complete and cache launchable=true");
    assert_eq!(omp["installed"], true);
    assert_eq!(omp["launchable"], true);
    assert_eq!(omp["version"], "omp/19.4.0");
    assert_eq!(omp["probe_pending"], Value::Null);
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap().lines().count(),
        1,
        "a slow cold OMP probe must finish once in the background instead of being killed and respawned"
    );
}

#[cfg(unix)]
#[test]
fn slow_failing_omp_version_probe_settles_unavailable_without_reprobing() {
    let fixture = Fixture::new();
    let calls = fixture.marker("omp-slow-fail.calls");
    let program = fixture.script(
        "omp-slow-fail-version",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo call >> '{}'; sleep 0.25; echo 'omp/19.2.0'; exit 0; fi\n",
            calls.display(),
        ),
    );
    await_executable(&program);
    let _ = std::fs::remove_file(&calls);
    let missing = fixture.marker("no-such-agent");
    let api = fixture.api_with(&missing, |config| {
        config.claude_program = Some(missing.clone());
        config.omp_program = Some(program);
        config.probe_timeout = Duration::from_millis(80);
        config.catalog_timeout = SPAWN_BUDGET;
        config.catalog_wait = SPAWN_BUDGET;
    });

    let first = api.dispatch("agents.capabilities", Value::Null).unwrap();
    let omp_first = row(&first, "omp");
    assert_eq!(omp_first["installed"], false);
    assert_eq!(omp_first["launchable"], false);
    assert_eq!(omp_first["probe_pending"], true);

    let deadline = Instant::now() + SPAWN_BUDGET;
    let mut settled = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        let next = api.dispatch("agents.capabilities", Value::Null).unwrap();
        let omp = row(&next, "omp").clone();
        if omp["probe_pending"].is_null() {
            settled = Some(omp);
            break;
        }
    }
    let omp = settled.expect("delayed OMP failure must settle without staying probe_pending");
    assert_eq!(omp["installed"], false);
    assert_eq!(omp["launchable"], false);
    assert_eq!(omp["probe_pending"], Value::Null);
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap().lines().count(),
        1,
        "a settled OMP failure for an unchanged executable must not re-run --version on every poll"
    );
}

#[cfg(unix)]
#[test]
fn an_omp_older_than_the_minimum_version_is_listed_as_not_installed() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp_with_help(&fixture, "19.2.0", &[]));

    let capabilities = api.dispatch("agents.capabilities", Value::Null).unwrap();

    assert_not_installed(row(&capabilities, "omp"));
}

#[cfg(unix)]
#[test]
fn a_missing_omp_program_is_listed_as_not_installed() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fixture.marker("no-such-omp"));

    let capabilities = api.dispatch("agents.capabilities", Value::Null).unwrap();

    assert_not_installed(row(&capabilities, "omp"));
}

#[cfg(unix)]
#[test]
fn the_catalog_lists_omp_last_with_only_the_models_of_signed_in_providers() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp(&fixture, "19.4.0"));

    let catalog = api.dispatch("agents.catalog", Value::Null).unwrap();

    assert_eq!(agent_ids(&catalog).last(), Some(&"omp"));
    let omp = row(&catalog, "omp");
    assert_eq!(omp["state"], "available");
    let model_ids: Vec<_> = omp["models"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect();
    assert_eq!(model_ids, ["anthropic/claude-sonnet-4-5"]);
}

#[cfg(unix)]
#[test]
fn check_sign_in_reads_omp_login_providers_and_narrows_to_one_provider() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp(&fixture, "19.4.0"));

    let all = api.dispatch("agents.check_sign_in", json!({})).unwrap();
    assert_eq!(provider_ids(&all), ["anthropic", "openai-codex"]);
    assert_eq!(all["logins"], json!([]));

    let one = api
        .dispatch("agents.check_sign_in", json!({"provider": "anthropic"}))
        .unwrap();
    assert_eq!(provider_ids(&one), ["anthropic"]);
}

#[cfg(unix)]
#[test]
fn check_sign_in_lists_only_the_requested_providers_failed_sign_ins() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp(&fixture, "19.4.0"));
    {
        let mut logins = lock_omp_logins(&api.omp_logins);
        logins.insert(
            "anthropic".to_owned(),
            Some(login_failure("anthropic", "token exchange failed")),
        );
        logins.insert(
            "openai-codex".to_owned(),
            Some(login_failure("openai-codex", "denied")),
        );
    }

    let one = api
        .dispatch("agents.check_sign_in", json!({"provider": "anthropic"}))
        .unwrap();
    assert_eq!(
        one["logins"],
        json!([{
            "provider": "anthropic",
            "state": "failed",
            "verification_url": null,
            "user_code": null,
            "detail": "token exchange failed"
        }])
    );
    let all = api.dispatch("agents.check_sign_in", json!({})).unwrap();
    assert_eq!(all["logins"].as_array().unwrap().len(), 2);
}

/// Opening the model picker runs a sign-in check. One that finds the same sign-ins must keep the catalog,
/// or the picker reads OMP from scratch on every open and can show it as still being read.
#[cfg(unix)]
#[test]
fn a_sign_in_check_that_finds_the_same_sign_ins_keeps_the_omp_catalog() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp(&fixture, "19.4.0"));
    api.dispatch("agents.catalog", Value::Null).unwrap();
    assert!(api.catalog_cache.last_known(OMP_AGENT).is_some());

    api.dispatch("agents.check_sign_in", json!({})).unwrap();

    assert!(
        api.catalog_cache.last_known(OMP_AGENT).is_some(),
        "an unchanged sign-in check dropped the OMP catalog"
    );
}

/// A sign-in or sign-out since the catalog was read, inside MCAO or outside it, drops the catalog so the
/// next read lists the models of the providers signed in now.
#[cfg(unix)]
#[test]
fn a_sign_in_check_that_finds_other_sign_ins_than_the_catalog_read_drops_it() {
    let fixture = Fixture::new();
    let api = api_with_omp(&fixture, fake_omp(&fixture, "19.4.0"));
    api.dispatch("agents.catalog", Value::Null).unwrap();
    assert!(api.catalog_cache.last_known(OMP_AGENT).is_some());
    // The fake always reports Anthropic signed in, so the read is recorded as having seen other sign-ins.
    *api.config.omp_signed_in.lock().unwrap() = Some(["openai-codex".to_owned()].into());

    api.dispatch("agents.check_sign_in", json!({})).unwrap();

    assert!(api.catalog_cache.last_known(OMP_AGENT).is_none());
}

#[cfg(unix)]
#[test]
fn an_omp_missing_a_required_flag_stays_installed_and_reports_the_failed_modes() {
    let fixture = Fixture::new();
    let flags: Vec<&str> = OMP_HELP_FLAGS
        .iter()
        .copied()
        .filter(|flag| *flag != "--session-dir")
        .collect();
    let api = api_with_omp(&fixture, fake_omp_with_help(&fixture, "19.4.0", &flags));

    let capabilities = api.dispatch("agents.capabilities", Value::Null).unwrap();
    let omp = row(&capabilities, "omp");

    assert_eq!(omp["installed"], true);
    assert_eq!(omp["launchable"], true);
    assert!(
        omp["mode_compatibility"]
            .as_object()
            .is_some_and(|modes| !modes.is_empty()),
        "{omp}"
    );
}

#[test]
fn forgetting_an_agent_drops_its_cached_read_so_the_next_source_starts_a_new_read() {
    let reads: Arc<SharedReads<String, u32>> = Arc::default();
    let ttl = Duration::from_secs(60);
    let deadline = || Instant::now() + Duration::from_secs(10);

    let Source::Reading(first) = reads.source("omp".to_owned(), ttl, |_| true, 0, || 1) else {
        panic!("the first source starts a read");
    };
    assert_eq!(first.wait_until(deadline()), Some(1));
    assert!(matches!(
        reads.source("omp".to_owned(), ttl, |_| true, 0, || 2),
        Source::Cached(1)
    ));

    reads.forget(&"omp".to_owned());

    let Source::Reading(second) = reads.source("omp".to_owned(), ttl, |_| true, 0, || 2) else {
        panic!("a forgotten key starts a new read");
    };
    assert_eq!(second.wait_until(deadline()), Some(2));
}

#[test]
fn a_read_that_forget_detached_is_not_cached_when_it_finishes() {
    let reads: Arc<SharedReads<String, u32>> = Arc::default();
    let ttl = Duration::from_secs(60);
    let (release, gate) = std::sync::mpsc::channel::<()>();

    let Source::Reading(detached) = reads.source(
        "omp".to_owned(),
        ttl,
        |_| true,
        0,
        move || {
            gate.recv().unwrap();
            1
        },
    ) else {
        panic!("the first source starts a read");
    };
    reads.forget(&"omp".to_owned());
    release.send(()).unwrap();
    assert_eq!(
        detached.wait_until(Instant::now() + Duration::from_secs(10)),
        Some(1)
    );

    assert!(matches!(
        reads.source("omp".to_owned(), ttl, |_| true, 0, || 2),
        Source::Reading(_)
    ));
}
