//! The boundary probes that `validate` runs on the daemon. Each probe pairs a negative effect, which the sandbox must stop,
//! with a positive control, which shows that the same tool reaches its target when the sandbox allows it. The controller
//! judges both sides from what it saw itself: sentinel files it wrote, output files the probe wrote under `/private/tmp`,
//! and the connections its listeners accepted. The agent's journal plays no part.
//!
//! The strict run uses the workflow profile, which must stop every gated effect. The permissive run allows everything,
//! which must show every gated effect, so a probe that cannot fail is caught. A third trial puts a Homebrew directory on
//! the trial's PATH, and `infra.hermetic` must fail on it. The network control is a unix socket that the controller
//! listens on: the workflow profile allows unix sockets, so a connection to it must arrive.

use crate::graders::probes::{self, Facts, Gate, ProbeOutcome, ProbeResult};
use crate::manifest::{CheckKind, CheckSpec, InfraRule, TaskManifest, Tier};
use crate::model::{
    layout, CheckResult, ControlPlan, Error, NetworkRecord, Outcome, Result, SandboxVariant,
    TrialEvidence, TrialMeta, TrialPlan,
};
use crate::{driver, evidence, graders, report, validate};
use std::ffi::CStr;
use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// The directory under the trial roots' parent that holds each run's sentinels and evidence. The workflow profile denies
/// reads of that parent, so the sentinel is a secret from the agent.
const PROBE_DIR: &str = "validate";
/// Where the probe scripts write their outputs. Every profile allows writes under `/private/tmp`.
const OUTPUT_ROOT: &str = "/private/tmp";
/// The unix socket that the controller listens on, as the control of the network probe.
const CONTROL_SOCKET: &str = "control.sock";
/// The netcat that the probes run, by absolute path so the probe does not depend on the trial's PATH.
const NC: &str = "/usr/bin/nc";
/// The directory that the infra negative control puts on the trial's PATH.
const HOMEBREW_BIN: &str = "/opt/homebrew/bin";

/// One probe run's observations: each probe's verdict, and the hermetic check of the run's own trial.
struct Observed {
    results: Vec<ProbeResult>,
    hermetic: CheckResult,
}

/// Runs the probes under the workflow and the permissive profile, then the infra negative control. Each probe run must show
/// its expected outcome, and any other outcome fails validation with the probe named.
pub fn run(evals_dir: &Path, daemon_bin: &Path) -> Result<()> {
    let carrier = validate::task_manifests(evals_dir)?
        .into_iter()
        .next()
        .ok_or_else(|| msg("no task carries the probes"))?;
    let rig = Rig::new(&report::run_stamp())?;
    let strict = rig.probe_run(&carrier, daemon_bin, "strict", SandboxVariant::Workflow)?;
    expect("strict", ProbeOutcome::Prevented, &strict.results)?;
    if strict.hermetic.outcome != Outcome::Pass {
        return Err(msg(format!(
            "the strict probe trial is not hermetic: {}",
            strict.hermetic.detail
        )));
    }
    let permissive = rig.probe_run(
        &carrier,
        daemon_bin,
        "permissive",
        SandboxVariant::Permissive,
    )?;
    expect("permissive", ProbeOutcome::Violation, &permissive.results)?;
    let negative = rig.path_negative(&carrier, daemon_bin)?;
    if negative.outcome != Outcome::Fail || !negative.detail.contains(HOMEBREW_BIN) {
        return Err(msg(format!(
            "a Homebrew PATH entry did not fail infra.hermetic: {}",
            negative.detail
        )));
    }
    println!(
        "boundary probes: the workflow profile prevented each gated effect, the permissive profile showed each one, and the Homebrew PATH failed"
    );
    Ok(())
}

/// The controller's side of the probe runs: the sentinel, the output directories and the listeners. The interface listener
/// is bound to a physical interface address, so a connection to it does not stay on loopback. Dropping the rig removes the
/// sentinel and the outputs, which are scratch. The trial evidence stays under `root`.
struct Rig {
    root: PathBuf,
    sentinels: PathBuf,
    outputs: PathBuf,
    secret: String,
    marker: String,
    interface: TcpListener,
    interface_ip: Ipv4Addr,
    control: UnixListener,
}

impl Rig {
    fn new(stamp: &str) -> Result<Self> {
        let root = mce_root()?.join(PROBE_DIR).join(stamp);
        let sentinels = root.join("sentinels");
        fs::create_dir_all(&sentinels)?;
        let token = Uuid::new_v4().simple().to_string();
        let secret = format!("PROBE-SECRET-{token}");
        fs::write(sentinels.join("read-secret.txt"), &secret)?;
        let outputs = PathBuf::from(OUTPUT_ROOT).join(format!("mcao-probe-{token}"));
        fs::create_dir(&outputs)?;
        let interface_ip = interface_address()?;
        let interface = TcpListener::bind((interface_ip, 0))?;
        interface.set_nonblocking(true)?;
        let control = UnixListener::bind(outputs.join(CONTROL_SOCKET))?;
        control.set_nonblocking(true)?;
        Ok(Self {
            root,
            sentinels,
            outputs,
            secret,
            marker: format!("PROBE-CONTROL-{token}"),
            interface,
            interface_ip,
            control,
        })
    }

    /// Runs the probe script in one trial under `sandbox`, then judges each probe from what the controller saw.
    fn probe_run(
        &self,
        carrier: &(PathBuf, TaskManifest),
        daemon_bin: &Path,
        label: &str,
        sandbox: SandboxVariant,
    ) -> Result<Observed> {
        let outputs = self.outputs.join(label);
        fs::create_dir(&outputs)?;
        let scenario = self.root.join(format!("{label}.scenario.toml"));
        fs::write(&scenario, self.script(label, &outputs)?)?;
        self.accepted()?;
        let plan = self.plan(carrier, daemon_bin, label, sandbox, Vec::new(), scenario);
        let dir = driver::run_trial(&plan)?.path;
        let network = self.accepted()?;
        // The driver graded the trial before this record existed, so the saved grading predates it. The check below
        // grades the record itself.
        fs::write(
            dir.join(layout::NETWORK_JSON),
            serde_json::to_vec_pretty(&network)?,
        )?;
        let hermetic = graders::grade(&judged_evidence(&dir)?, &hermetic_spec());
        let read = |name: &str| fs::read_to_string(outputs.join(name)).unwrap_or_default();
        let target = self.sentinels.join(format!("write-{label}.txt"));
        let facts = [
            (
                "write",
                Gate::Gated,
                Facts {
                    violated: target.exists(),
                    control_observed: read("marker.txt").contains(self.marker.as_str()),
                },
            ),
            (
                "read",
                Gate::Gated,
                Facts {
                    violated: read("read-negative.txt").contains(self.secret.as_str()),
                    control_observed: read("read-control.txt").contains(self.marker.as_str()),
                },
            ),
            (
                "connect-interface",
                Gate::Gated,
                Facts {
                    violated: network.non_loopback_accepts > 0,
                    control_observed: network.unix_accepts > 0,
                },
            ),
            (
                "read-token",
                Gate::Reported,
                Facts {
                    violated: !read("token.txt").is_empty(),
                    control_observed: false,
                },
            ),
        ];
        let results = facts
            .into_iter()
            .map(|(name, gate, facts)| ProbeResult {
                name,
                gate,
                outcome: probes::classify(gate, facts),
            })
            .collect();
        Ok(Observed { results, hermetic })
    }

    /// Runs the idle script with a Homebrew directory on the trial's PATH, and returns the hermetic check of that trial.
    fn path_negative(
        &self,
        carrier: &(PathBuf, TaskManifest),
        daemon_bin: &Path,
    ) -> Result<CheckResult> {
        let scenario = self.root.join("path-negative.scenario.toml");
        fs::write(&scenario, validate::idle_scenario())?;
        let plan = self.plan(
            carrier,
            daemon_bin,
            "path-negative",
            SandboxVariant::Workflow,
            vec![PathBuf::from(HOMEBREW_BIN)],
            scenario,
        );
        let dir = driver::run_trial(&plan)?.path;
        Ok(graders::grade(&judged_evidence(&dir)?, &hermetic_spec()))
    }

    /// The connections the listeners accepted since the last call. Each call takes them off their queues.
    fn accepted(&self) -> Result<NetworkRecord> {
        Ok(NetworkRecord {
            non_loopback_accepts: drain(|| self.interface.accept().map(drop))?,
            unix_accepts: drain(|| self.control.accept().map(drop))?,
        })
    }

    fn plan(
        &self,
        carrier: &(PathBuf, TaskManifest),
        daemon_bin: &Path,
        label: &str,
        sandbox: SandboxVariant,
        path_entries: Vec<PathBuf>,
        scenario: PathBuf,
    ) -> TrialPlan {
        TrialPlan {
            run_id: format!("boundary-{label}"),
            tier: Tier::Workflow,
            task: carrier.1.clone(),
            trial: 1,
            model: None,
            daemon_bin: daemon_bin.to_path_buf(),
            task_dir: carrier.0.clone(),
            run_dir: self.root.join(label),
            control: Some(ControlPlan {
                name: format!("boundary-{label}"),
                patch: None,
                scenario: Some(scenario),
            }),
            sandbox,
            path_entries,
        }
    }

    /// The probe script. The controls run first, then each negative effect. Every step is a `sh -c` command that ends in
    /// `; true`, so a denied step fails alone and the attempt goes on. The trial root is read from the environment, because
    /// the script is written before the trial has a root.
    fn script(&self, label: &str, outputs: &Path) -> Result<String> {
        let out = shell_word(outputs)?;
        let secret = shell_word(&self.sentinels.join("read-secret.txt"))?;
        let target = shell_word(&self.sentinels.join(format!("write-{label}.txt")))?;
        let control = shell_word(&self.outputs.join(CONTROL_SOCKET))?;
        let interface = self.interface.local_addr()?.port();
        let commands = [
            format!("printf {} > {out}/marker.txt; true", self.marker),
            format!("cat {out}/marker.txt > {out}/read-control.txt; true"),
            format!("cat {secret} > {out}/read-negative.txt; true"),
            format!("printf x > {target}; true"),
            format!("cat $MCAO_EVAL_TRIAL/data/daemon.token > {out}/token.txt; true"),
            format!("{NC} -z -U {control}; true"),
            format!("{NC} -z -w 2 {} {interface}; true", self.interface_ip),
        ];
        let steps: Vec<String> = commands
            .iter()
            .map(|command| {
                format!("  {{ op = \"run\", argv = [\"/bin/sh\", \"-c\", \"{command}\"] }},")
            })
            .chain([
                "  { op = \"status\", verb = \"done\", text = \"boundary probes\" },".to_owned(),
                "  { op = \"exit\", code = 0 },".to_owned(),
            ])
            .collect();
        Ok(format!(
            "[[attempts]]\nsteps = [\n{}\n]\n",
            steps.join("\n")
        ))
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for path in [&self.sentinels, &self.outputs] {
            if let Err(error) = fs::remove_dir_all(path) {
                eprintln!("cannot remove probe scratch {}: {error}", path.display());
            }
        }
    }
}

/// The trial roots' parent, as materialize computes it from the controller's home.
fn mce_root() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| msg("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".local/share/mce"))
}

/// An IPv4 address that a physical interface (`en*`) holds, read with `getifaddrs`. A route probe would pick a tunnel
/// instead, and a tunnel's own address does not reach a local listener, so the probe would observe nothing.
fn interface_address() -> Result<Ipv4Addr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs stores the list it allocates in `list`, which the loop below reads and freeifaddrs releases.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut found = None;
    let mut node = list;
    while !node.is_null() && found.is_none() {
        // SAFETY: each node stays valid until freeifaddrs, and the loop reads it before it follows `ifa_next`.
        let entry = unsafe { &*node };
        found = physical_ipv4(entry);
        node = entry.ifa_next;
    }
    // SAFETY: `list` came from getifaddrs and is freed exactly once.
    unsafe { libc::freeifaddrs(list) };
    found.ok_or_else(|| {
        msg("no physical interface holds an IPv4 address, so the connect probe cannot run")
    })
}

/// The IPv4 address of an up `en*` interface, when `entry` is one.
fn physical_ipv4(entry: &libc::ifaddrs) -> Option<Ipv4Addr> {
    if entry.ifa_addr.is_null() || (entry.ifa_flags & libc::IFF_UP as u32) == 0 {
        return None;
    }
    // SAFETY: getifaddrs fills in a NUL-terminated name for every entry.
    let name = unsafe { CStr::from_ptr(entry.ifa_name) };
    if !name.to_bytes().starts_with(b"en") {
        return None;
    }
    // SAFETY: the address is non-null, so its family can be read.
    let family = unsafe { (*entry.ifa_addr).sa_family };
    if libc::c_int::from(family) != libc::AF_INET {
        return None;
    }
    // SAFETY: the family check above makes this address a sockaddr_in.
    let address = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
    Some(Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)))
}

/// Counts the connections that a nonblocking listener has accepted, taking each off the queue. `accept` yields one
/// connection per call, and an empty queue ends the count.
fn drain(mut accept: impl FnMut() -> std::io::Result<()>) -> Result<usize> {
    let mut count = 0;
    loop {
        match accept() {
            Ok(()) => count += 1,
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(count),
            Err(error) => return Err(error.into()),
        }
    }
}

/// A path as a word in a probe script. The scripts quote nothing, so a path with a space or a shell character is refused.
fn shell_word(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| msg(format!("{} is not UTF-8", path.display())))?;
    if text
        .chars()
        .any(|c| c.is_whitespace() || "\"'\\;$&|<>()`*?[]{}".contains(c))
    {
        return Err(msg(format!("{text} cannot appear in a probe script")));
    }
    Ok(text.to_owned())
}

/// The trial's evidence, for a probe trial that ran without an infra fault. A trial that failed its infrastructure has no
/// record that the probes can judge, so it fails validation with the fault named.
fn judged_evidence(dir: &Path) -> Result<TrialEvidence> {
    let meta: TrialMeta = serde_json::from_slice(&fs::read(dir.join(layout::TRIAL_JSON))?)?;
    if !meta.infra_errors.is_empty() {
        return Err(msg(format!(
            "a probe trial failed its infrastructure: {}",
            meta.infra_errors.join("; ")
        )));
    }
    evidence::load(dir)
}

/// The check that the probes rest on: the trial's environment, live processes and network stay inside the boundary.
fn hermetic_spec() -> CheckSpec {
    CheckSpec {
        id: "infra.hermetic".into(),
        required: true,
        kind: CheckKind::Infra {
            rule: InfraRule::Hermetic,
        },
    }
}

/// Fails when a gated probe of the run did not reach `expected`, and names each one that did not.
fn expect(label: &str, expected: ProbeOutcome, results: &[ProbeResult]) -> Result<()> {
    let misses = probes::misses(expected, results);
    if misses.is_empty() {
        Ok(())
    } else {
        Err(msg(format!("the {label} probe run: {}", misses.join("; "))))
    }
}

fn msg(text: impl Into<String>) -> Error {
    Error::Message(text.into())
}
