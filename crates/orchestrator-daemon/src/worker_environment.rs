//! What a worker's environment needs before its agent starts (DPES-1126).
//!
//! The pstack workflow agent and the input files a task names are copied into the attempt's
//! status directory, which is the one path outside the worktree the agent may write. The agent
//! never reaches the bundled plugin or the user's files. A preflight refuses a launch the
//! environment cannot honour, before the agent starts, and each refusal is a `cannot_start:`
//! reason the task records. No reason names a path, because a reason reaches the task page.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use orchestrator_agents::task_session;
use orchestrator_agents::workflow_agent::{self, WorkflowAgent};
use orchestrator_core::brief::{
    KnowledgeEntry, KnowledgeSource, ShellAccess, StagedInput, WorkstreamContext,
    WorkstreamInstructions,
};
use orchestrator_core::contract::{DeliveryPolicy, TaskContract, TaskKind};
use orchestrator_core::knowledge::{check_key, is_stale, DocumentKind, KnowledgeOwner};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_core::work_item::WorkItem;
use orchestrator_core::worker_status::STATUS_FILE_NAME;
use orchestrator_git::branch_prefix::is_safe_branch_name;
use orchestrator_git::branch_push;
use orchestrator_git::github::RepoRef;
use orchestrator_git::{slot_attached_to, Repository, SlotDirs};
use orchestrator_store::SqliteStore;

use super::{Checkout, Job};
use crate::api::landing_api::landing_of;
/// The copied plugin, under the attempt's status directory.
pub(crate) const PLUGIN_DIR: &str = "plugin";
/// The copied input files, under the attempt's status directory.
const INPUTS_DIR: &str = "inputs";
/// The staged knowledge documents of the task's workstreams and of its repository, under the
/// attempt's status directory. Outside the worktree, so a document can never be committed. A
/// top-level workstream's documents sit directly in this directory.
const KNOWLEDGE_DIR: &str = "knowledge";
/// A sub-workstream's own documents, under the knowledge directory (DPES-1108).
const SUB_WORKSTREAM_KNOWLEDGE_DIR: &str = "child";
/// A sub-workstream's parent's documents, under the knowledge directory.
const PARENT_KNOWLEDGE_DIR: &str = "parent";
/// The repository's documents, under the knowledge directory, apart from the workstreams'.
const REPOSITORY_KNOWLEDGE_DIR: &str = "repository";

/// Implementation work at restricted permission, where the agent has no shell.
pub(crate) const RESTRICTED_NO_SHELL: &str = "cannot_start: this task is set to restricted \
    permission, which gives the agent no shell, and implementation work needs one. Set the task \
    to auto or full permission and start it again.";
/// Implementation work at extended permission, where the agent's shell reads git only.
pub(crate) const EXTENDED_READ_ONLY_SHELL: &str = "cannot_start: this task is set to extended \
    permission, which gives the agent only read-only git, and implementation work needs a shell \
    that runs tests and commits. Set the task to auto or full permission and start it again.";
/// The packaged app always carries the pstack plugin, so its absence means a broken install.
pub(crate) const PLUGIN_MISSING: &str =
    "cannot_start: the bundled pstack workflow agent plugin is missing from this MCAO install. \
    Reinstall MCAO, then start the task again.";
pub(crate) const PLUGIN_UNSTAGEABLE: &str =
    "cannot_start: the pstack workflow agent plugin cannot be copied for this attempt";
pub(crate) const STAGED_PLUGIN_MISSING: &str =
    "cannot_start: this attempt's copy of the pstack workflow agent plugin is missing";
pub(crate) const INPUT_MISSING: &str = "cannot_start: an input file the task names is missing";
pub(crate) const INPUT_UNREADABLE: &str =
    "cannot_start: an input file the task names cannot be read";
pub(crate) const STATUS_UNWRITABLE: &str =
    "cannot_start: the attempt's status directory is not writable";
pub(crate) const SLOT_UNHEALTHY: &str =
    "cannot_start: the task's worktree is not a healthy Git checkout";
pub(crate) const WORKSTREAM_UNREADABLE: &str =
    "cannot_start: this task's workstream instructions or knowledge cannot be read";
pub(crate) const KNOWLEDGE_UNSTAGEABLE: &str =
    "cannot_start: the workstream's knowledge cannot be copied for this attempt";

/// What a first launch staged and what its slot grants the agent.
pub(crate) struct Launch {
    pub(crate) inputs: Vec<StagedInput>,
    /// The slot's Git directories. `None` for an in-place task, which has no slot.
    pub(crate) slot: Option<SlotDirs>,
}

/// The shell an agent has at `level`, from the flags its launch gives it. Codex sandboxes its
/// shell at every level it runs; Claude and Copilot give none at Restricted, read-only git at
/// Extended, and a checked shell at Auto.
pub(crate) fn shell_access(agent: &str, level: PermissionLevel) -> ShellAccess {
    match (agent, level) {
        (_, PermissionLevel::Full) => ShellAccess::Unchecked,
        ("codex", _) => ShellAccess::Checked,
        (_, PermissionLevel::Restricted) => ShellAccess::None,
        (_, PermissionLevel::Extended) => ShellAccess::ReadOnlyGit,
        (_, PermissionLevel::Auto) => ShellAccess::Checked,
    }
}

/// Whether an agent has pre-execution merge denial rules. Only agents that enforce pre-execution
/// merge denials may own pull requests, because the brief and post-hoc detection cannot undo an
/// irreversible merge.
pub(crate) fn agent_enforces_merge_denial(agent: &str) -> bool {
    matches!(agent, "claude-code" | "github-copilot")
}

/// Whether a task's worker opens and owns its pull request (DPES-1108). Only an Implement task
/// that delivers by pull request, in a project that is not LocalOnly, with
/// `auto_create_pull_requests` enabled, and whose destination is positively identified as a
/// permitted HTTPS GitHub repository with a validated base branch, owns it, and only at Auto or
/// Full. The agent must both resume at that level and enforce pre-execution merge denials (Claude
/// Code and GitHub Copilot; Codex and OMP lack per-command merge denials).
#[allow(clippy::too_many_arguments)]
pub(crate) fn owns_pull_request(
    kind: TaskKind,
    delivery: DeliveryPolicy,
    project_local_only: bool,
    auto_create_pull_requests: bool,
    permitted_https_origin: bool,
    has_validated_base: bool,
    agent: &str,
    level: PermissionLevel,
) -> bool {
    kind == TaskKind::Implement
        && delivery == DeliveryPolicy::PullRequest
        && !project_local_only
        && auto_create_pull_requests
        && permitted_https_origin
        && has_validated_base
        && matches!(level, PermissionLevel::Auto | PermissionLevel::Full)
        && agent_enforces_merge_denial(agent)
        && task_session::resume_refusal(agent, level).is_none()
}

/// Returns `true` only when `project_id`'s `origin` is positively identified as a single,
/// non-rewritten HTTPS GitHub repository. MCAO's own repository qualifies too: a pull request in it is
/// published and babysat like any other (DPES-1295).
///
/// Failing closed here prevents:
/// - ambiguous, multi-URL, or rewritten origins from receiving pushes meant for another repository,
/// - SSH origins from receiving push instructions that fail without `SSH_AUTH_SOCK`.
fn project_has_permitted_https_origin(project_id: &str) -> bool {
    let Ok(repo) = Repository::new(Path::new(project_id)) else {
        return false;
    };
    let Ok(Some(endpoint)) = branch_push::single_endpoint(&repo, "origin") else {
        return false;
    };
    if !endpoint.starts_with("https://") {
        return false;
    }
    RepoRef::from_remote_url(&endpoint).is_some()
}

/// Resolves the PR base branch for an owning worker's brief strictly from local state (no network
/// `git ls-remote`, so it never blocks `schedule_pass`): the project's configured `base_branch`,
/// else the local `refs/remotes/origin/HEAD` symbolic ref. Returns `None` on store error,
/// missing ref, or unsafe branch name.
pub(crate) fn pull_request_base_for(store: &SqliteStore, project_id: &str) -> Option<String> {
    let defaults = store.project_defaults(project_id).ok()?;
    let configured = defaults.and_then(|row| row.base_branch);
    let branch = match configured {
        Some(branch) => branch,
        None => local_origin_default_branch(project_id)?,
    };
    is_safe_branch_name(&branch).then_some(branch)
}

/// Reads `refs/remotes/origin/HEAD` locally (no network I/O) and returns the short branch name.
fn local_origin_default_branch(project_id: &str) -> Option<String> {
    let repo = Repository::new(Path::new(project_id)).ok()?;
    let mut command = std::process::Command::new("git");
    command
        .current_dir(repo.path())
        .args(["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8(output.stdout).ok()?;
    let target = raw.trim().strip_prefix("refs/remotes/origin/")?;
    (!target.is_empty()).then(|| target.to_owned())
}

/// Whether MCAO may publish to `project_id` at all: the project is not local-only, auto-create is on, its origin is
/// a permitted HTTPS repository, and its base branch is validated. A babysit publishes fixes to a pull request that
/// already exists, so it needs the checks a new pull request needs, without the task's own kind and delivery.
pub(crate) fn publication_allowed(store: &SqliteStore, project_id: &str) -> bool {
    let project_local_only =
        landing_of(store, project_id).map_or(true, |(mode, _)| mode == ProjectMode::LocalOnly);
    let auto_create_pull_requests = store
        .orchestrator_settings()
        .is_ok_and(|settings| settings.auto_create_pull_requests);
    !project_local_only
        && auto_create_pull_requests
        && project_has_permitted_https_origin(project_id)
        && pull_request_base_for(store, project_id).is_some()
}

/// The endpoint a babysit of `task_id`'s pull request may publish to (DPES-1295). The checks of [`publication_allowed`]
/// must hold, and the project's one origin must be the repository the pull request is recorded in. Refusals name no
/// URL, so a credential in an origin never reaches a log.
pub(crate) fn babysit_endpoint(
    store: &SqliteStore,
    task_id: &str,
    project_id: &str,
) -> Result<String, &'static str> {
    if !publication_allowed(store, project_id) {
        return Err("publication is not allowed for this project");
    }
    let (owner, name) = store
        .pull_request_repo(task_id)
        .ok()
        .flatten()
        .ok_or("the pull request's repository is not recorded")?;
    let bound =
        RepoRef::parse(&owner, &name).ok_or("the pull request's repository is not valid")?;
    let repository = Repository::new(Path::new(project_id))
        .map_err(|_| "the project repository cannot be opened")?;
    let endpoint = branch_push::single_endpoint(&repository, "origin")
        .ok()
        .flatten()
        .ok_or("the project does not have exactly one origin")?;
    check_babysit_endpoint(&bound, &endpoint)?;
    Ok(endpoint)
}

/// Whether `endpoint` is a plain HTTPS GitHub URL of `bound`, the repository the pull request is recorded in.
/// The repository may be MCAO's own: the pull request names it (DPES-1295).
fn check_babysit_endpoint(bound: &RepoRef, endpoint: &str) -> Result<(), &'static str> {
    if !endpoint.starts_with("https://") || endpoint.contains('@') {
        return Err("the origin is not a plain HTTPS URL without credentials");
    }
    let origin =
        RepoRef::from_remote_url(endpoint).ok_or("the origin is not a GitHub repository")?;
    if !origin.owner().eq_ignore_ascii_case(bound.owner())
        || !origin.name().eq_ignore_ascii_case(bound.name())
    {
        return Err("the origin is not the repository the pull request belongs to");
    }
    Ok(())
}

/// [`owns_pull_request`] for a task run by `agent`, with its project's mode, publishing switch,
/// permitted HTTPS origin, and validated base branch read now. Any unreadable setting,
/// ambiguous or SSH origin, or unresolved base fails closed (no ownership). A failover
/// launch passes the backup's agent: ownership follows the agent that actually runs.
pub(crate) fn owns_pull_request_for(
    store: &SqliteStore,
    contract: &TaskContract,
    agent: &str,
) -> bool {
    let project_local_only = landing_of(store, &contract.project_id)
        .map_or(true, |(mode, _)| mode == ProjectMode::LocalOnly);
    let auto_create_pull_requests = store
        .orchestrator_settings()
        .is_ok_and(|settings| settings.auto_create_pull_requests);
    let permitted_https_origin = project_has_permitted_https_origin(&contract.project_id);
    let has_validated_base = pull_request_base_for(store, &contract.project_id).is_some();
    owns_pull_request(
        contract.kind,
        contract.delivery,
        project_local_only,
        auto_create_pull_requests,
        permitted_https_origin,
        has_validated_base,
        agent,
        contract.permission,
    )
}
/// The refusal for an implementation task whose level gives it no shell that can build or test.
/// Read-only tasks are never refused here.
pub(crate) fn shell_refusal(
    kind: TaskKind,
    agent: &str,
    level: PermissionLevel,
) -> Option<&'static str> {
    if kind != TaskKind::Implement {
        return None;
    }
    match shell_access(agent, level) {
        ShellAccess::None => Some(RESTRICTED_NO_SHELL),
        ShellAccess::ReadOnlyGit => Some(EXTENDED_READ_ONLY_SHELL),
        ShellAccess::Checked | ShellAccess::Unchecked => None,
    }
}

/// Checks and stages a first launch: the shell rule, the status directory, the plugin, the named
/// inputs, then the slot. `located` is the plugin the daemon found for this launch.
pub(super) fn prepare_launch(
    job: &Job,
    checkout: &Checkout,
    kind: TaskKind,
    located: Option<WorkflowAgent>,
    item: Option<&WorkItem>,
) -> Result<Launch, &'static str> {
    if let Some(refusal) = shell_refusal(kind, &job.agent, job.permission) {
        return Err(refusal);
    }
    check_status_dir(&job.status_dir)?;
    let located = located.ok_or(PLUGIN_MISSING)?;
    workflow_agent::stage(&located, &job.status_dir.join(PLUGIN_DIR))
        .map_err(|_| PLUGIN_UNSTAGEABLE)?;
    let inputs = stage_inputs(&job.status_dir, item)?;
    let slot = if job.in_place {
        None
    } else {
        Some(slot_dirs(&checkout.path, &checkout.branch)?)
    };
    Ok(Launch { inputs, slot })
}

/// Checks what a resumed run still needs, on the status directory and slot its first launch made.
/// The slot is checked against the project's own repository before any Git runs in it, because
/// the agent has been running in it. Returns the slot's Git directories for the resumed run.
pub(super) fn check_resume(
    job: &Job,
    kind: TaskKind,
    branch: &str,
    project_root: &str,
) -> Result<Option<SlotDirs>, &'static str> {
    if let Some(refusal) = shell_refusal(kind, &job.agent, job.permission) {
        return Err(refusal);
    }
    check_status_dir(&job.status_dir)?;
    let plugin_dir = job.status_dir.join(PLUGIN_DIR);
    if workflow_agent::plugin_at(&plugin_dir).is_none() {
        return Err(STAGED_PLUGIN_MISSING);
    }
    workflow_agent::ensure_copilot_layout(&plugin_dir).map_err(|_| PLUGIN_UNSTAGEABLE)?;
    check_inputs_readable(&job.status_dir.join(INPUTS_DIR))?;
    if job.in_place {
        return Ok(None);
    }
    let repository = Repository::new(Path::new(project_root)).map_err(|_| SLOT_UNHEALTHY)?;
    if !slot_attached_to(&job.worktree, repository.git_common_dir()) {
        return Err(SLOT_UNHEALTHY);
    }
    slot_dirs(&job.worktree, branch).map(Some)
}

/// The slot's Git directories for `branch`, or the refusal when Git cannot read the slot.
fn slot_dirs(worktree: &Path, branch: &str) -> Result<SlotDirs, &'static str> {
    orchestrator_git::slot_git_dirs(worktree, branch).map_err(|_| SLOT_UNHEALTHY)
}

/// The status file opens for writing, so the worker can report and the daemon can stage.
fn check_status_dir(status_dir: &Path) -> Result<(), &'static str> {
    OpenOptions::new()
        .append(true)
        .open(status_dir.join(STATUS_FILE_NAME))
        .map(drop)
        .map_err(|_| STATUS_UNWRITABLE)
}

/// Every copied input still opens. A directory that was never made holds no inputs.
fn check_inputs_readable(inputs: &Path) -> Result<(), &'static str> {
    let Ok(entries) = fs::read_dir(inputs) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry.map_err(|_| INPUT_UNREADABLE)?;
        File::open(entry.path()).map_err(|_| INPUT_UNREADABLE)?;
    }
    Ok(())
}

/// Copies each file the work item names into `status_dir/inputs`, numbered so two files of one
/// name stay apart. A named path that is not a file, or cannot be read, refuses the launch.
fn stage_inputs(
    status_dir: &Path,
    item: Option<&WorkItem>,
) -> Result<Vec<StagedInput>, &'static str> {
    let named = item.map(named_files).unwrap_or_default();
    if named.is_empty() {
        return Ok(Vec::new());
    }
    let dir = status_dir.join(INPUTS_DIR);
    fs::create_dir_all(&dir).map_err(|_| STATUS_UNWRITABLE)?;
    named
        .into_iter()
        .enumerate()
        .map(|(index, original)| {
            if !original.is_file() {
                return Err(INPUT_MISSING);
            }
            File::open(&original).map_err(|_| INPUT_UNREADABLE)?;
            let name = original.file_name().unwrap_or_default().to_string_lossy();
            let copy = dir.join(format!("{}-{name}", index + 1));
            fs::copy(&original, &copy).map_err(|_| STATUS_UNWRITABLE)?;
            Ok(StagedInput { original, copy })
        })
        .collect()
}

/// The workstream text the first launch of a task hands its worker (DPES-1108): the person's
/// instructions inline, and the reference documents of the task's workstream, of its parent when
/// the workstream is a sub-workstream, and of its repository, staged as files under `status_dir`.
/// A task outside any workstream gets its repository's documents alone. `None` when there is
/// nothing to give.
///
/// Captured here, once per attempt: an edit made later does not reach a running worker, and a
/// restarted attempt reads the current text. Any read or staging failure refuses the launch, like a
/// missing input file, because a worker started without the person's standing instructions would read
/// as if the workstream had none.
pub(super) fn workstream_context(
    store: &SqliteStore,
    task_id: &str,
    project_id: &str,
    status_dir: &Path,
    now_ms: u64,
) -> Result<Option<WorkstreamContext>, &'static str> {
    let link = store
        .workstream_task_link(task_id)
        .map_err(|_| WORKSTREAM_UNREADABLE)?;
    let mut instructions = Vec::new();
    let mut staged = Vec::new();
    let mut title = None;
    if let Some(link) = link {
        let record = store
            .get_workstream(&link.workstream_id)
            .map_err(|_| WORKSTREAM_UNREADABLE)?;
        let own = if record.parent_id.is_some() {
            KnowledgeSource::SubWorkstream
        } else {
            KnowledgeSource::Workstream
        };
        let mut chain = vec![(link.workstream_id, own)];
        if let Some(parent_id) = record.parent_id.clone() {
            chain.push((parent_id, KnowledgeSource::ParentWorkstream));
        }
        for (workstream_id, source) in chain {
            let held = store
                .workstream_knowledge(&workstream_id)
                .map_err(|_| WORKSTREAM_UNREADABLE)?;
            if let Some(document) = held.instructions {
                instructions.push(WorkstreamInstructions {
                    stale: is_stale(document.confirmed_at_ms, now_ms),
                    text: document.body,
                    source,
                });
            }
            let owner = KnowledgeOwner::Workstream(workstream_id);
            staged.extend(staged_documents(store, &owner, source, status_dir, now_ms)?);
        }
        title = Some(record.title);
    }
    let repository = KnowledgeOwner::Repository(project_id.to_owned());
    staged.extend(staged_documents(
        store,
        &repository,
        KnowledgeSource::Repository,
        status_dir,
        now_ms,
    )?);
    let entries: Vec<KnowledgeEntry> = staged.iter().map(|(entry, _)| entry.clone()).collect();
    let context = match title {
        Some(title) => WorkstreamContext::new(title, instructions, entries),
        None => WorkstreamContext::for_repository(entries),
    };
    if context.is_empty() {
        return Ok(None);
    }
    // Only a listed document is staged, so each listed entry is paired with its body by its path.
    let files = context
        .knowledge()
        .iter()
        .map(|listed| {
            staged
                .iter()
                .find(|(entry, _)| entry.path == listed.path)
                .map(|(_, body)| (listed.path.as_path(), body.as_str()))
                .ok_or(KNOWLEDGE_UNSTAGEABLE)
        })
        .collect::<Result<Vec<_>, _>>()?;
    stage_knowledge(&files)?;
    Ok(Some(context))
}

/// The brief entries of one owner's reference documents, each with the body staged for it, staged
/// under the directory its source stages to. A document removed since the index was read is no
/// longer the owner's.
fn staged_documents(
    store: &SqliteStore,
    owner: &KnowledgeOwner,
    source: KnowledgeSource,
    status_dir: &Path,
    now_ms: u64,
) -> Result<Vec<(KnowledgeEntry, String)>, &'static str> {
    let dir = staging_dir(status_dir, source);
    let index = store
        .document_index(owner)
        .map_err(|_| WORKSTREAM_UNREADABLE)?;
    let mut documents = Vec::new();
    for item in index
        .iter()
        .filter(|item| item.kind == DocumentKind::Reference)
    {
        check_key(&item.key).map_err(|_| WORKSTREAM_UNREADABLE)?;
        let Some(document) = store
            .document(owner, &item.key)
            .map_err(|_| WORKSTREAM_UNREADABLE)?
        else {
            continue;
        };
        let entry = KnowledgeEntry {
            key: document.key.clone(),
            title: document.title,
            summary: document.summary,
            stale: is_stale(document.confirmed_at_ms, now_ms),
            path: dir.join(format!("{}.md", document.key)),
            source,
        };
        documents.push((entry, document.body));
    }
    Ok(documents)
}

/// Where a source's documents are staged. A top-level workstream's sit directly in the knowledge
/// directory, and every other source has a subdirectory of its own, so two sources never share a path.
fn staging_dir(status_dir: &Path, source: KnowledgeSource) -> PathBuf {
    let knowledge = status_dir.join(KNOWLEDGE_DIR);
    match source {
        KnowledgeSource::Workstream => knowledge,
        KnowledgeSource::SubWorkstream => knowledge.join(SUB_WORKSTREAM_KNOWLEDGE_DIR),
        KnowledgeSource::ParentWorkstream => knowledge.join(PARENT_KNOWLEDGE_DIR),
        KnowledgeSource::Repository => knowledge.join(REPOSITORY_KNOWLEDGE_DIR),
    }
}

/// Writes each document body to its path, owner-only like the status directory: a directory is made
/// for each path's parent, which a repository's documents need in addition to the workstream's.
fn stage_knowledge(files: &[(&Path, &str)]) -> Result<(), &'static str> {
    for (path, body) in files {
        if let Some(parent) = path.parent() {
            orchestrator_store::create_private_dir(parent).map_err(|_| KNOWLEDGE_UNSTAGEABLE)?;
        }
        orchestrator_store::create_private_file(path).map_err(|_| KNOWLEDGE_UNSTAGEABLE)?;
        fs::write(path, body).map_err(|_| KNOWLEDGE_UNSTAGEABLE)?;
    }
    Ok(())
}

/// The absolute paths with a file extension that the work item's ask and criteria name, once
/// each. A route such as `/api/orders` has no extension and names no file.
fn named_files(item: &WorkItem) -> Vec<PathBuf> {
    let texts = std::iter::once(item.ask.as_str())
        .chain(item.acceptance_criteria.iter().map(|c| c.text.as_str()));
    let mut paths: Vec<PathBuf> = Vec::new();
    for token in texts.flat_map(str::split_whitespace) {
        let token = token
            .trim_matches(|c: char| "`'\"()[]<>,;:".contains(c))
            .trim_end_matches('.');
        let path = Path::new(token);
        if path.is_absolute() && path.extension().is_some() && !paths.iter().any(|p| p == path) {
            paths.push(path.to_path_buf());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_each_level_gives_matches_its_launch_flags() {
        use PermissionLevel::{Auto, Extended, Full, Restricted};
        assert_eq!(shell_access("claude-code", Restricted), ShellAccess::None);
        assert_eq!(
            shell_access("github-copilot", Restricted),
            ShellAccess::None
        );
        assert_eq!(
            shell_access("claude-code", Extended),
            ShellAccess::ReadOnlyGit
        );
        assert_eq!(shell_access("claude-code", Auto), ShellAccess::Checked);
        assert_eq!(shell_access("claude-code", Full), ShellAccess::Unchecked);
        assert_eq!(shell_access("codex", Restricted), ShellAccess::Checked);
    }

    #[test]
    fn only_implementation_work_is_refused_without_a_shell() {
        use PermissionLevel::{Auto, Extended, Restricted};
        assert_eq!(
            shell_refusal(TaskKind::Implement, "claude-code", Restricted),
            Some(RESTRICTED_NO_SHELL)
        );
        assert_eq!(
            shell_refusal(TaskKind::Implement, "github-copilot", Extended),
            Some(EXTENDED_READ_ONLY_SHELL)
        );
        assert_eq!(
            shell_refusal(TaskKind::Investigate, "claude-code", Restricted),
            None
        );
        assert_eq!(
            shell_refusal(TaskKind::Implement, "codex", Restricted),
            None
        );
        assert_eq!(
            shell_refusal(TaskKind::Implement, "claude-code", Auto),
            None
        );
    }

    #[test]
    fn only_a_pull_request_implementation_in_a_shared_project_at_auto_or_full_owns_its_pull_request(
    ) {
        use DeliveryPolicy::{LocalReview, PullRequest};
        use PermissionLevel::{Auto, Extended, Full, Restricted};
        let owner = |agent: &str, level, local_only| {
            owns_pull_request(
                TaskKind::Implement,
                PullRequest,
                local_only,
                true,
                true,
                true,
                agent,
                level,
            )
        };
        assert!(owner("claude-code", Auto, false));
        assert!(owner("claude-code", Full, false));
        assert!(owner("github-copilot", Auto, false));
        assert!(owner("github-copilot", Full, false));
        // Codex and OMP lack per-command merge denials, so neither owns pull requests.
        assert!(!owner("codex", Full, false));
        assert!(!owner(orchestrator_agents::OMP_AGENT, Auto, false));
        assert!(!owner(orchestrator_agents::OMP_AGENT, Full, false));
        assert!(!owner("codex", Auto, false));
        assert!(!owner("codex", Extended, false));
        assert!(!owner("codex", Restricted, false));
        assert!(!owner("claude-code", Restricted, false));
        assert!(!owner("claude-code", Auto, true));
        assert!(!owner("claude-code", Full, true));
        // Publishing switch off, unpermitted/SSH/ambiguous origin, or unresolved base disables ownership.
        assert!(!owns_pull_request(
            TaskKind::Implement,
            PullRequest,
            false,
            false,
            true,
            true,
            "claude-code",
            Auto,
        ));
        assert!(!owns_pull_request(
            TaskKind::Implement,
            PullRequest,
            false,
            true,
            false,
            true,
            "claude-code",
            Auto,
        ));
        assert!(!owns_pull_request(
            TaskKind::Implement,
            PullRequest,
            false,
            true,
            true,
            false,
            "claude-code",
            Auto,
        ));
        assert!(!owns_pull_request(
            TaskKind::Implement,
            LocalReview,
            false,
            true,
            true,
            true,
            "claude-code",
            Auto,
        ));
        assert!(!owns_pull_request(
            TaskKind::Investigate,
            PullRequest,
            false,
            true,
            true,
            true,
            "claude-code",
            Auto,
        ));
    }

    #[test]
    fn a_babysit_publishes_only_to_the_repository_its_pull_request_belongs_to() {
        let bound = RepoRef::parse("acme", "widgets").unwrap();
        assert_eq!(
            check_babysit_endpoint(&bound, "https://github.com/acme/widgets"),
            Ok(())
        );
        assert_eq!(
            check_babysit_endpoint(&bound, "https://github.com/acme/gadgets"),
            Err("the origin is not the repository the pull request belongs to")
        );
    }

    #[test]
    fn a_babysit_publishes_to_mcaos_own_upstream_when_its_pull_request_is_there() {
        let upstream = RepoRef::parse("mc-innersource", "motif-mcao").unwrap();
        assert_eq!(
            check_babysit_endpoint(&upstream, "https://github.com/mc-innersource/motif-mcao"),
            Ok(())
        );
    }

    #[test]
    fn a_babysit_refuses_ssh_and_a_credential_in_the_origin_without_naming_it() {
        let bound = RepoRef::parse("acme", "widgets").unwrap();
        assert!(check_babysit_endpoint(&bound, "git@github.com:acme/widgets.git").is_err());
        // Built at run time so the source holds no credential-shaped literal for the secret scanner.
        let credentialed = ["https://user:", "TOKENVALUE", "@github.com/acme/widgets"].concat();
        let refused = check_babysit_endpoint(&bound, &credentialed).unwrap_err();
        assert!(!refused.contains("TOKENVALUE"));
    }

    #[test]
    fn a_named_file_is_an_absolute_path_with_an_extension() {
        use orchestrator_core::work_item::{Criterion, SourceKind, WorkSource};
        let criterion = |text: &str| Criterion {
            text: text.into(),
            drafted: false,
            confirmed: true,
        };
        // A Unix path has no drive, so it is not absolute on Windows: start from the platform's root.
        let root = if cfg!(windows) {
            Path::new(r"C:\")
        } else {
            Path::new("/")
        };
        let brief = root.join("Users/me/spec/brief.md");
        let data = root.join("tmp/data.csv");
        let item = WorkItem {
            source: WorkSource {
                kind: SourceKind::Text,
                reference: None,
            },
            title: "Spec".into(),
            ask: format!("Use `{}` and /api/orders.", brief.display()),
            acceptance_criteria: vec![
                criterion(&format!("Match the table in {}.", data.display())),
                criterion("The route /api/orders stays put."),
            ],
        };
        assert_eq!(named_files(&item), vec![brief, data]);
    }

    /// A work item whose ask names `path`.
    fn item_naming(path: &Path) -> WorkItem {
        WorkItem {
            source: orchestrator_core::work_item::WorkSource {
                kind: orchestrator_core::work_item::SourceKind::Text,
                reference: None,
            },
            title: "Spec".into(),
            ask: format!("Match {}.", path.display()),
            acceptance_criteria: Vec::new(),
        }
    }

    #[test]
    fn a_directory_that_is_not_a_git_slot_is_unhealthy() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            slot_dirs(dir.path(), "mcao/task").map(drop),
            Err(SLOT_UNHEALTHY)
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unwritable_status_file_refuses_the_launch() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let status = dir.path().join(STATUS_FILE_NAME);
        fs::write(&status, "").unwrap();
        fs::set_permissions(&status, fs::Permissions::from_mode(0o400)).unwrap();
        if OpenOptions::new().append(true).open(&status).is_ok() {
            // A root user writes through any mode, so the refusal cannot be shown here.
            return;
        }
        assert_eq!(check_status_dir(dir.path()), Err(STATUS_UNWRITABLE));
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_named_input_refuses_the_staging() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("locked.md");
        fs::write(&input, "spec\n").unwrap();
        fs::set_permissions(&input, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&input).is_ok() {
            // A root user reads any file, so the refusal cannot be shown here.
            return;
        }
        let status = dir.path().join("status");
        let staged = stage_inputs(&status, Some(&item_naming(&input)));
        assert_eq!(staged.map(drop), Err(INPUT_UNREADABLE));
    }

    #[test]
    fn a_named_input_that_is_not_a_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let named = dir.path().join("gone.md");
        let staged = stage_inputs(dir.path(), Some(&item_naming(&named)));
        assert_eq!(staged.map(drop), Err(INPUT_MISSING));
    }
}
