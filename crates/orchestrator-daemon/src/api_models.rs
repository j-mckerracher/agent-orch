//! Agent catalog, selection validation and effective configuration (M7-09).
//!
//! Plan: /Users/mckerracher.joshua/Code/agent-orch-worktrees/mckerracher-joshua-mclm-friendly-guide/docs/technical-implementation-plan.md
//!
//! The catalog is read from the installed agent CLIs, never from a built-in
//! list. A selection is checked against it when a task is submitted and again
//! when the agent is launched. RPC errors are sanitized, so the precise reason
//! for a refused selection is available from `agents.validate_selection`.
//!
//! Reads never run under a lock another request needs. Each agent has at most
//! one read in flight (single-flight); callers wait for it only up to
//! `ExecutorConfig::catalog_wait` and otherwise get an `unknown` catalog with
//! a retry hint while the read finishes in the background. Only a definitive
//! result (no unknown facet) is reused, so one slow read is never remembered.

use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::{Arc, Condvar};
use std::time::{Duration, Instant};

use orchestrator_agents::{
    modes, provider_of, AgentCatalog, CatalogState, SelectionError, SelectionReason, OMP_AGENT,
};
use orchestrator_core::contract::ModelSelection;

use super::*;
use crate::executor::log_safe;

/// Agents listed by `agents.catalog`, in display order.
const CATALOG_AGENTS: [&str; 4] = ["codex", "claude-code", "github-copilot", OMP_AGENT];
const READ_PENDING: &str = "the catalog is still being read; retry shortly";
const CATALOG_CACHE_FILE: &str = "agent-catalog-cache.json";

/// Definitive catalogs plus the reads in flight, per agent.
#[derive(Default)]
pub(crate) struct CatalogCache {
    reads: Arc<SharedReads<String, AgentCatalog>>,
    cache_file: Option<PathBuf>,
}

/// One read in progress, shared by every caller that wants the same key.
pub(crate) struct Flight<T> {
    result: Mutex<Option<T>>,
    done: Condvar,
}

pub(crate) enum Source<V> {
    Cached(V),
    Reading(Arc<Flight<V>>),
}

impl<T: Clone> Flight<T> {
    fn new() -> Self {
        Self {
            result: Mutex::new(None),
            done: Condvar::new(),
        }
    }

    fn set(&self, value: T) {
        *self
            .result
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(value);
        self.done.notify_all();
    }

    pub(crate) fn wait_until(&self, deadline: Instant) -> Option<T> {
        let mut result = self
            .result
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            if let Some(value) = result.as_ref() {
                return Some(value.clone());
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            result = self
                .done
                .wait_timeout(result, remaining)
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
    }
}

/// Reads keyed by agent or program. A result that `keep` accepts is reused for
/// `ttl`. One read per key runs at a time, on its own thread, and every caller
/// shares it, so a slow read is never started twice.
pub(crate) struct SharedReads<K, V> {
    /// Lock order: `flights`, then `entries`.
    entries: Mutex<HashMap<K, (Instant, V)>>,
    flights: Mutex<HashMap<K, Arc<Flight<V>>>>,
}

impl<K, V> Default for SharedReads<K, V> {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            flights: Mutex::default(),
        }
    }
}

impl<K, V> SharedReads<K, V>
where
    K: Eq + Hash + Clone + Send + 'static,
    V: Clone + Send + 'static,
{
    /// The reusable result for `key`, or the read to wait for (started here if
    /// none is running). `failed` is the result of a read that panics or cannot
    /// start.
    pub(crate) fn source(
        self: &Arc<Self>,
        key: K,
        ttl: Duration,
        keep: fn(&V) -> bool,
        failed: V,
        read: impl FnOnce() -> V + Send + 'static,
    ) -> Source<V> {
        let mut flights = self
            .flights
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(value) = self.cached(&key, ttl) {
            return Source::Cached(value);
        }
        let flight = self.start_flight(&mut flights, key, ttl, keep, failed, read);
        Source::Reading(flight)
    }

    /// Like [`Self::source`], but when a previously kept entry is past `ttl` it
    /// is returned immediately while a single background refresh updates it.
    pub(crate) fn source_stale_while_refresh(
        self: &Arc<Self>,
        key: K,
        ttl: Duration,
        keep: fn(&V) -> bool,
        failed: V,
        read: impl FnOnce() -> V + Send + 'static,
    ) -> Source<V> {
        let mut flights = self
            .flights
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((fresh, value)) = self.entry(&key, ttl) {
            if !fresh {
                let _ = self.start_flight(&mut flights, key, ttl, keep, failed, read);
            }
            return Source::Cached(value);
        }
        let flight = self.start_flight(&mut flights, key, ttl, keep, failed, read);
        Source::Reading(flight)
    }

    fn start_flight(
        self: &Arc<Self>,
        flights: &mut HashMap<K, Arc<Flight<V>>>,
        key: K,
        ttl: Duration,
        keep: fn(&V) -> bool,
        failed: V,
        read: impl FnOnce() -> V + Send + 'static,
    ) -> Arc<Flight<V>> {
        if let Some(flight) = flights.get(&key) {
            return flight.clone();
        }
        let flight = Arc::new(Flight::new());
        flights.insert(key.clone(), flight.clone());
        let started = std::thread::Builder::new()
            .name("agent-read".into())
            .spawn({
                let (cache, flight, key, fallback) =
                    (self.clone(), flight.clone(), key.clone(), failed.clone());
                move || {
                    let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
                        .unwrap_or(fallback);
                    cache.finish(&key, &flight, value, ttl, keep);
                }
            });
        if started.is_err() {
            flights.remove(&key);
            flight.set(failed);
        }
        flight
    }

    /// Waits until no read is running, for `limit` at most.
    pub(crate) fn wait_idle(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline
            && !self
                .flights
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_empty()
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn entry(&self, key: &K, ttl: Duration) -> Option<(bool, V)> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        entries
            .get(key)
            .map(|(read_at, value)| (read_at.elapsed() < ttl, value.clone()))
    }

    /// Seeds stale entries loaded from disk so callers get the last known
    /// catalog immediately while a background refresh updates it.
    fn seed_stale(&self, seeded: HashMap<K, V>, ttl: Duration) {
        if seeded.is_empty() {
            return;
        }
        let stale_at = Instant::now()
            .checked_sub(ttl + Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (key, value) in seeded {
            entries.entry(key).or_insert((stale_at, value));
        }
    }

    fn snapshot(&self) -> HashMap<K, V> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        entries
            .iter()
            .map(|(key, (_, value))| (key.clone(), value.clone()))
            .collect()
    }
    fn cached(&self, key: &K, ttl: Duration) -> Option<V> {
        self.entry(key, ttl)
            .and_then(|(fresh, value)| fresh.then_some(value))
    }

    /// Drops the entry for `key` and the read still running for it, so the next caller starts a fresh read.
    pub(crate) fn forget(&self, key: &K) {
        let mut flights = self
            .flights
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flights.remove(key);
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(key);
    }

    fn finish(&self, key: &K, flight: &Flight<V>, value: V, _ttl: Duration, keep: fn(&V) -> bool) {
        {
            let mut flights = self
                .flights
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // A read that `forget` detached may hold an answer from before the change. Its waiters
            // still receive it, but the table does not keep it.
            let current = flights
                .get(key)
                .is_some_and(|running| std::ptr::eq(Arc::as_ptr(running), flight));
            // A failed or partial read is not a fact worth reusing: it would
            // refuse selections after one slow probe. Keep any previously known
            // entry intact rather than evicting it on a transient failure.
            if current && keep(&value) {
                let mut entries = self
                    .entries
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                entries.insert(key.clone(), (Instant::now(), value.clone()));
            }
            if current {
                flights.remove(key);
            }
        }
        flight.set(value);
    }
}

impl CatalogCache {
    /// Loads definitive catalogs as stale, except missing executables: the new
    /// daemon may have inherited a different executable path.
    pub(crate) fn for_data_dir(data_dir: &std::path::Path, ttl: Duration) -> Self {
        let cache_file = data_dir.join(CATALOG_CACHE_FILE);
        let cache = Self {
            reads: Arc::default(),
            cache_file: Some(cache_file.clone()),
        };
        if let Ok(bytes) = std::fs::read(&cache_file) {
            if let Ok(mut stored) = serde_json::from_slice::<HashMap<String, AgentCatalog>>(&bytes)
            {
                stored.retain(|_, catalog| {
                    catalog.is_definitive() && catalog.state != CatalogState::Unavailable
                });
                for catalog in stored.values_mut() {
                    catalog.modes = modes::groups(&catalog.agent);
                }
                cache.reads.seed_stale(stored, ttl);
            }
        }
        cache
    }

    /// The cached catalog, or the read to wait for (started here if none is
    /// running). The read is bounded by `catalog_timeout` and runs in the
    /// background, so a slow CLI still yields a definitive catalog.
    fn source(
        &self,
        agent: &str,
        config: &ExecutorConfig,
        working_dir: PathBuf,
        allow_stale: bool,
    ) -> Source<AgentCatalog> {
        let ttl = config.catalog_ttl;
        let (config, agent_name) = (config.clone(), agent.to_owned());
        let reads = self.reads.clone();
        let cache_file = self.cache_file.clone();
        let read = move || {
            let catalog = read_blocking(&config, &agent_name, &working_dir);
            if catalog.is_definitive() {
                if let Some(path) = cache_file {
                    let mut snapshot = reads.snapshot();
                    snapshot.insert(agent_name, catalog.clone());
                    persist_catalog_cache(&path, &snapshot);
                }
            }
            catalog
        };
        let failed = AgentCatalog::unknown(agent, "the catalog read did not complete");
        if allow_stale {
            self.reads.source_stale_while_refresh(
                agent.to_owned(),
                ttl,
                AgentCatalog::is_definitive,
                failed,
                read,
            )
        } else {
            self.reads.source(
                agent.to_owned(),
                ttl,
                AgentCatalog::is_definitive,
                failed,
                read,
            )
        }
    }
    /// The last definitive catalog of `agent`, whenever it was read. Never starts a read, and
    /// ignores the TTL: the store keeps the last definitive entry of each key.
    pub(crate) fn last_known(&self, agent: &str) -> Option<AgentCatalog> {
        self.reads.snapshot().remove(agent)
    }

    /// Drops the catalog of `agent`, and any read still running for it, and persists what remains, so the
    /// next read reflects a change in sign-in state (including after a restart).
    pub(crate) fn forget(&self, agent: &str) {
        self.reads.forget(&agent.to_owned());
        if let Some(path) = &self.cache_file {
            persist_catalog_cache(path, &self.reads.snapshot());
        }
    }
}

fn persist_catalog_cache(path: &std::path::Path, snapshot: &HashMap<String, AgentCatalog>) {
    let Ok(bytes) = serde_json::to_vec(snapshot) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if orchestrator_private_fs::create_private_file(&tmp).is_err() {
        return;
    }
    if std::fs::write(&tmp, bytes).is_ok()
        && orchestrator_private_fs::restrict_to_owner(&tmp).is_ok()
        && std::fs::rename(&tmp, path).is_ok()
    {
        let _ = orchestrator_private_fs::restrict_to_owner(path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn read_blocking(
    config: &ExecutorConfig,
    agent: &str,
    working_dir: &std::path::Path,
) -> AgentCatalog {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return AgentCatalog::unknown(agent, "the catalog read could not be started");
    };
    runtime.block_on(config.read_catalog(agent, working_dir, config.catalog_timeout))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidateSelectionParams {
    agent: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

impl DaemonApi {
    /// Lists what each known agent offers for selection.
    pub(super) fn agents_catalog(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        serde_json::to_value(self.catalogs_for_display(&CATALOG_AGENTS))
            .map_err(|_| RpcError::Internal)
    }

    /// Reports whether a selection would be accepted, and if not, why.
    pub(super) fn agents_validate_selection(&self, params: Value) -> Result<Value, RpcError> {
        let params: ValidateSelectionParams = parse_params(params)?;
        let selection = ModelSelection {
            model: params.model,
            effort: params.effort,
        };
        selection.validate().map_err(|_| RpcError::InvalidParams)?;
        let catalog = self.catalog(&params.agent);
        Ok(match check(&catalog, &selection) {
            Ok(()) => json!({"valid": true}),
            Err(error) => json!({
                "valid": false,
                "reason": error.reason,
                "detail": error.detail,
            }),
        })
    }

    /// Reads, before the idempotency gate is taken, the catalog a submitted
    /// selection is checked against. `None` when the submission carries no
    /// selection (or a malformed one, which the contract check refuses).
    /// A probe still running returns `TaskCatalogPending` before idempotency
    /// records the request, so the caller can retry with the same key.
    pub(super) fn selection_catalog(
        &self,
        agent: &str,
        selection: Option<&ModelSelection>,
    ) -> Result<Option<AgentCatalog>, RpcError> {
        let Some(selection) = selection else {
            return Ok(None);
        };
        if agent.is_empty() || selection.validate().is_err() {
            return Ok(None);
        }
        let catalog = self.catalog(agent);
        if !catalog.is_definitive() {
            eprintln!(
                "orchestrator-daemon: model selection for agent {} deferred: {}",
                log_safe(agent),
                log_safe(&catalog.detail)
            );
            return Err(if catalog.detail == READ_PENDING {
                RpcError::TaskCatalogPending
            } else {
                RpcError::Conflict
            });
        }
        Ok(Some(catalog))
    }

    /// Submit-time gate. A request that can never be satisfied is `InvalidParams`, or
    /// `InvalidParamsDetail` naming the work class that supplied it. A missing
    /// executable is distinct from other reasons the selection cannot be checked.
    pub(super) fn check_selection(
        &self,
        class: Option<&str>,
        catalog: &AgentCatalog,
        selection: &ModelSelection,
    ) -> Result<(), RpcError> {
        check(catalog, selection).map_err(|error| {
            eprintln!(
                "orchestrator-daemon: model selection for agent {}{} refused: {}",
                log_safe(&catalog.agent),
                class.map_or_else(String::new, |class| {
                    format!(" (work class {})", log_safe(class))
                }),
                log_safe(&error.to_string())
            );
            if error.reason == SelectionReason::AgentUnavailable {
                return RpcError::TaskAgentUnavailable(log_safe(&error.detail));
            }
            if !error.reason.is_invalid_request() {
                return RpcError::Conflict;
            }
            let supplier = class.filter(|class| {
                work_classes::supplied(&self.config.data_dir, class, error.reason, selection)
            });
            match supplier {
                Some(class) => RpcError::InvalidParamsDetail(format!(
                    "work class \"{}\" is refused: {}",
                    log_safe(class),
                    log_safe(&error.detail)
                )),
                None => RpcError::InvalidParams,
            }
        })
    }

    pub(super) fn catalog(&self, agent: &str) -> AgentCatalog {
        self.catalog_cache.read(&self.config, &[agent]).remove(0)
    }

    /// Reads the catalogs together, so the slowest CLI bounds the call rather
    /// than the sum, and never longer than `catalog_wait` in total. An agent
    /// whose read is not finished by then is reported `unknown`.
    pub(super) fn catalogs(&self, agents: &[&str]) -> Vec<AgentCatalog> {
        self.catalog_cache.read(&self.config, agents)
    }

    /// Reads the catalogs together for display, returning any stale cached
    /// entry immediately while a background refresh updates it.
    fn catalogs_for_display(&self, agents: &[&str]) -> Vec<AgentCatalog> {
        self.catalog_cache
            .read_with_stale(&self.config, agents, true)
    }

    /// Starts background catalog reads for every known agent so the cache is
    /// warm before the first UI or submission request arrives.
    pub(crate) fn warm_catalog(&self) {
        self.catalog_cache.warm(&self.config, &CATALOG_AGENTS);
    }
}

impl CatalogCache {
    pub(crate) fn read(&self, config: &ExecutorConfig, agents: &[&str]) -> Vec<AgentCatalog> {
        self.read_with_stale(config, agents, false)
    }

    /// Like [`Self::read`], but returns a previously persisted or expired definitive catalog
    /// immediately while a background refresh updates it.
    pub(crate) fn read_or_stale(
        &self,
        config: &ExecutorConfig,
        agents: &[&str],
    ) -> Vec<AgentCatalog> {
        self.read_with_stale(config, agents, true)
    }

    fn read_with_stale(
        &self,
        config: &ExecutorConfig,
        agents: &[&str],
        allow_stale: bool,
    ) -> Vec<AgentCatalog> {
        let deadline = Instant::now() + config.catalog_wait;
        let working_dir = config
            .worktrees_root
            .parent()
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        let sources: Vec<_> = agents
            .iter()
            .map(|agent| self.source(agent, config, working_dir.clone(), allow_stale))
            .collect();
        sources
            .into_iter()
            .zip(agents)
            .map(|(source, agent)| match source {
                Source::Cached(catalog) => catalog,
                Source::Reading(flight) => flight
                    .wait_until(deadline)
                    .unwrap_or_else(|| AgentCatalog::unknown(agent, READ_PENDING)),
            })
            .collect()
    }

    pub(crate) fn warm(&self, config: &ExecutorConfig, agents: &[&str]) {
        let working_dir = config
            .worktrees_root
            .parent()
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        for agent in agents {
            let _ = self.source(agent, config, working_dir.clone(), true);
        }
    }
}

pub(super) fn check(
    catalog: &AgentCatalog,
    selection: &ModelSelection,
) -> Result<(), SelectionError> {
    catalog.validate(selection.model.as_deref(), selection.effort.as_deref())
}

/// The configuration a run launched with. A backup run reports the backup's agent and selection, not
/// the admitted contract's (DPES-1106). An agent with no vendor of its own, such as OMP, takes the
/// provider from its model id's prefix. The workflow agent and its skill are named only for OMP,
/// which launches with both every time; Claude Code and Copilot launch plain when the installed CLI
/// lacks the flags, which the record does not keep, so theirs are `null` and read as unknown.
pub(super) fn effective_run_configuration(agent: &str, selected: Option<&ModelSelection>) -> Value {
    let field = |value: Option<&String>| match value {
        Some(value) => json!({"value": value, "source": "task_selection"}),
        None => json!({"value": null, "source": "adapter_default"}),
    };
    let model = selected.and_then(|s| s.model.as_ref());
    let provider = provider_of(agent).or_else(|| {
        let (provider, _) = model?.split_once('/')?;
        Some(provider)
    });
    let with_workflow_agent = agent == OMP_AGENT;
    json!({
        "agent": agent,
        "provider": provider,
        "model": field(model),
        "effort": field(selected.and_then(|s| s.effort.as_ref())),
        "workflow_agent": with_workflow_agent.then_some(orchestrator_agents::workflow_agent::AGENT_ID),
        "skills": with_workflow_agent.then_some([orchestrator_agents::workflow_agent::SKILL_ID]),
    })
}

#[cfg(test)]
mod effective_configuration_tests {
    use super::*;

    fn choosing(model: Option<&str>, effort: Option<&str>) -> ModelSelection {
        ModelSelection {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        }
    }

    #[test]
    fn an_omp_run_names_the_provider_in_its_model_id_the_workflow_agent_and_its_skill() {
        let selection = choosing(Some("anthropic/claude-opus-4-5"), Some("high"));
        assert_eq!(
            effective_run_configuration("omp", Some(&selection)),
            json!({
                "agent": "omp",
                "provider": "anthropic",
                "model": {"value": "anthropic/claude-opus-4-5", "source": "task_selection"},
                "effort": {"value": "high", "source": "task_selection"},
                "workflow_agent": "pstack:workflow-agent",
                "skills": ["workflow-router"],
            })
        );
    }

    #[test]
    fn an_omp_run_with_no_selection_has_no_provider_and_reports_adapter_defaults() {
        let configuration = effective_run_configuration("omp", None);
        assert_eq!(configuration["provider"], Value::Null);
        assert_eq!(
            configuration["model"],
            json!({"value": null, "source": "adapter_default"})
        );
    }

    #[test]
    fn a_run_of_another_agent_makes_no_workflow_agent_claim() {
        let selection = choosing(Some("claude-opus-4-5"), None);
        let configuration = effective_run_configuration("claude-code", Some(&selection));
        assert_eq!(configuration["agent"], "claude-code");
        assert_eq!(configuration["workflow_agent"], Value::Null);
        assert_eq!(configuration["skills"], Value::Null);
    }
}

#[cfg(test)]
mod last_known_tests {
    use super::*;

    fn settle(cache: &CatalogCache, catalog: AgentCatalog) {
        let agent = catalog.agent.clone();
        let failed = AgentCatalog::unknown(&agent, "the catalog read did not complete");
        if let Source::Reading(flight) = cache.reads.source(
            agent,
            Duration::ZERO,
            AgentCatalog::is_definitive,
            failed,
            move || catalog,
        ) {
            flight.wait_until(Instant::now() + Duration::from_secs(5));
        }
    }

    #[test]
    fn an_unknown_read_never_replaces_the_last_definitive_catalog_of_its_agent() {
        let cache = CatalogCache::default();
        assert_eq!(cache.last_known("codex"), None);
        let definitive = AgentCatalog::unsupported_agent("codex", "no launcher for a test");
        settle(&cache, definitive.clone());
        assert_eq!(cache.last_known("codex"), Some(definitive.clone()));
        settle(
            &cache,
            AgentCatalog::unknown("codex", "the catalog read did not complete"),
        );
        assert_eq!(cache.last_known("codex"), Some(definitive));
    }
}
