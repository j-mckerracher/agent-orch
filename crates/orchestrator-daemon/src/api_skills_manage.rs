//! The Skills view's RPC methods (DPES-940): `skills.list` reads the roots and the skills in them;
//! `skills.stage`, `skills.install`, `skills.uninstall` and `skills.discard` add and remove a skill
//! folder, and are user-only (ipc approver.rs). Every install and uninstall is audited.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use orchestrator_store::SkillAuditRow;

use super::*;
use crate::api::skills::Homes;
use crate::skill_install::{self, SkillError, Staged};
use crate::skill_inventory::{self, Agent, Inventory, Level, ProjectSource, Root, Skill};
use crate::skill_validate::SkillIssue;

/// The newest install and uninstall rows `skills.list` returns.
const HISTORY_LIMIT: usize = 200;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SourceParams {
    Folder {
        path: String,
    },
    Git {
        url: String,
        #[serde(rename = "ref", default)]
        reference: Option<String>,
        #[serde(default)]
        subpath: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageParams {
    source: SourceParams,
    targets: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InstallParams {
    stage_id: String,
    #[serde(default)]
    overwrite: bool,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UninstallParams {
    root_id: String,
    name: String,
    idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscardParams {
    stage_id: String,
}

impl DaemonApi {
    /// `skills.list`: every root this machine reads, the skills in them, and the install history.
    pub(super) fn skills_list(&self, params: Value) -> Result<Value, RpcError> {
        if !(params.is_null() || params.as_object().is_some_and(serde_json::Map::is_empty)) {
            return Err(RpcError::InvalidParams);
        }
        let homes = Homes::from_env();
        let projects: Vec<ProjectSource> = self
            .store
            .list_projects()
            .map_err(map_store_error)?
            .into_iter()
            .map(|project| ProjectSource {
                id: project.id,
                root: PathBuf::from(project.root_path),
            })
            .collect();
        let pstack = orchestrator_agents::workflow_agent::locate().map(|agent| agent.plugin_dir);
        let inventory = skill_inventory::inventory(homes.as_ref(), &projects, pstack.as_deref());
        let latest: HashMap<String, SkillAuditRow> = self
            .store
            .latest_skill_audit_by_path()
            .map_err(map_store_error)?
            .into_iter()
            .map(|row| (row.path.clone(), row))
            .collect();
        let history = self
            .store
            .skill_audit_history(HISTORY_LIMIT)
            .map_err(map_store_error)?;
        Ok(json!({
            "roots": inventory.roots.iter().map(root_json).collect::<Vec<_>>(),
            "skills": skills_json(&inventory, &latest),
            "history": history.iter().map(history_json).collect::<Vec<_>>(),
        }))
    }

    /// `skills.stage`: validates a folder or git source into a staged copy, and reports the review.
    /// User-only.
    pub(super) fn skills_stage(&self, params: Value) -> Result<Value, RpcError> {
        let request: StageParams = parse_params(params)?;
        let targets = resolve_targets(&request.targets)?;
        let now = now_ms();
        let data_dir = &self.config.data_dir;
        let staged = match request.source {
            SourceParams::Folder { path } => {
                if !Path::new(&path).is_absolute() {
                    return Err(RpcError::InvalidParamsDetail(
                        "The folder path must be absolute.".to_owned(),
                    ));
                }
                skill_install::stage_folder(data_dir, Path::new(&path), &targets, now)
            }
            SourceParams::Git {
                url,
                reference,
                subpath,
            } => skill_install::stage_git(
                data_dir,
                &url,
                reference.as_deref(),
                subpath.as_deref(),
                &targets,
                now,
            ),
        }
        .map_err(|error| self.skill_error(error))?;
        Ok(stage_json(&staged))
    }

    /// `skills.install`: copies a staged skill into its targets. User-only, and idempotent by key.
    pub(super) fn skills_install(&self, params: Value) -> Result<Value, RpcError> {
        let request: InstallParams = parse_params(params)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "skills.install",
            &request.idempotency_key,
            &request,
            || {
                let now = now_ms();
                let open = skill_install::open_stage(&self.config.data_dir, &request.stage_id, now)
                    .map_err(|error| self.skill_error(error))?;
                let targets = resolve_targets(&open.record.targets)?;
                let installed =
                    skill_install::install(&self.store, open, &targets, request.overwrite, now)
                        .map_err(|error| self.skill_error(error))?;
                let mut wire = Vec::with_capacity(installed.len());
                for item in &installed {
                    let path = item.path.display().to_string();
                    self.config.diagnostics.info(
                        "skills",
                        "installed",
                        &[
                            ("root_id", item.root_id.as_str()),
                            ("path", path.as_str()),
                            ("replaced", if item.replaced { "true" } else { "false" }),
                        ],
                    );
                    wire.push(json!({"root_id": item.root_id, "path": path}));
                }
                Ok(json!({ "installed": wire }))
            },
        )
    }

    /// `skills.uninstall`: removes one installed skill folder from an install target. User-only,
    /// and only for a folder an install of this daemon wrote.
    pub(super) fn skills_uninstall(&self, params: Value) -> Result<Value, RpcError> {
        let request: UninstallParams = parse_params(params)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "skills.uninstall",
            &request.idempotency_key,
            &request,
            || {
                let homes =
                    Homes::from_env().ok_or_else(|| internal("skills", &"no home folder"))?;
                let (root_id, root) = skill_inventory::install_targets(&homes)
                    .into_iter()
                    .find(|(id, _)| *id == request.root_id)
                    .ok_or(RpcError::InvalidParams)?;
                let removed =
                    skill_install::uninstall(&self.store, &root_id, &root, &request.name, now_ms())
                        .map_err(|error| self.skill_error(error))?;
                let removed_path = removed.path.display().to_string();
                self.config.diagnostics.info(
                    "skills",
                    "uninstalled",
                    &[
                        ("root_id", removed.root_id.as_str()),
                        ("path", removed_path.as_str()),
                    ],
                );
                Ok(json!({
                    "removed": {"root_id": removed.root_id, "path": removed_path}
                }))
            },
        )
    }

    /// `skills.discard`: drops a staged skill. User-only.
    pub(super) fn skills_discard(&self, params: Value) -> Result<Value, RpcError> {
        let request: DiscardParams = parse_params(params)?;
        skill_install::discard(&self.config.data_dir, &request.stage_id)
            .map_err(|error| self.skill_error(error))?;
        Ok(json!({}))
    }

    fn skill_error(&self, error: SkillError) -> RpcError {
        match error {
            SkillError::Refused(message) => RpcError::InvalidParamsDetail(message),
            SkillError::NotFound => RpcError::NotFound,
            SkillError::Conflict => RpcError::Conflict,
            SkillError::Internal(cause) => internal("skills", &cause),
        }
    }
}

/// The install targets a request names, in the order it names them. An id that is not a target
/// is refused, and so is an empty list.
fn resolve_targets(ids: &[String]) -> Result<Vec<(String, PathBuf)>, RpcError> {
    if ids.is_empty() {
        return Err(RpcError::InvalidParamsDetail(
            "Choose at least one folder to install into.".to_owned(),
        ));
    }
    let homes = Homes::from_env().ok_or_else(|| internal("skills", &"no home folder"))?;
    let available = skill_inventory::install_targets(&homes);
    ids.iter()
        .map(|id| {
            available
                .iter()
                .find(|(root_id, _)| root_id == id)
                .cloned()
                .ok_or_else(|| {
                    RpcError::InvalidParamsDetail(
                        "A chosen folder is not an install target.".to_owned(),
                    )
                })
        })
        .collect()
}

fn now_ms() -> i64 {
    i64::try_from(crate::executor::unix_now_ms()).unwrap_or(i64::MAX)
}

fn root_json(root: &Root) -> Value {
    let loads: Vec<Value> = Agent::ALL
        .into_iter()
        .flat_map(|agent| {
            Level::ALL.into_iter().filter_map(move |level| {
                root.cells.get(agent, level).map(
                    |loaded| json!({"agent": agent.id(), "level": level.id(), "loaded": loaded}),
                )
            })
        })
        .collect();
    let skipped: Vec<Value> = root
        .skipped
        .iter()
        .map(|entry| json!({"path": entry.path.display().to_string(), "reason": entry.reason}))
        .collect();
    json!({
        "id": root.id,
        "label": root.label,
        "path": root.path.display().to_string(),
        "scope": root.scope.id(),
        "project_id": root.project_id,
        "exists": root.exists,
        "install_target": root.install_target,
        "loads": loads,
        "skill_count": root.skill_count,
        "error_count": root.error_count,
        "skipped": skipped,
    })
}

fn skills_json(inventory: &Inventory, latest: &HashMap<String, SkillAuditRow>) -> Vec<Value> {
    inventory
        .skills
        .iter()
        .map(|skill| skill_json(&inventory.roots, skill, latest))
        .collect()
}

fn skill_json(roots: &[Root], skill: &Skill, latest: &HashMap<String, SkillAuditRow>) -> Value {
    let path = skill.path.display().to_string();
    let loaded_by: Vec<Value> = skill
        .loaded_by
        .iter()
        .map(|(agent, levels)| {
            let levels: Vec<&str> = levels.iter().map(|level| level.id()).collect();
            json!({"agent": agent.id(), "levels": levels})
        })
        .collect();
    let shadowed_by: Vec<Value> = skill
        .shadowed_by
        .iter()
        .map(|shadow| {
            json!({
                "agent": shadow.agent.id(),
                "root_id": roots[shadow.root].id,
                "path": shadow.path.display().to_string(),
                "effect": shadow.effect.id(),
            })
        })
        .collect();
    // The install record for this path, when its newest row is an install.
    let installed = latest
        .get(&path)
        .filter(|row| row.event == "install")
        .map(history_json);
    json!({
        "name": skill.name,
        "description": skill.description,
        "root_id": roots[skill.root].id,
        "path": path,
        "loaded_by": loaded_by,
        "shadowed_by": shadowed_by,
        "description_tokens": skill.description_tokens,
        "errors": issues_json(&skill.errors),
        "warnings": issues_json(&skill.warnings),
        "installed": installed,
    })
}

fn issues_json(issues: &[SkillIssue]) -> Vec<Value> {
    issues
        .iter()
        .map(|issue| json!({"code": issue.code, "message": issue.message}))
        .collect()
}

fn history_json(row: &SkillAuditRow) -> Value {
    json!({
        "event": row.event,
        "name": row.name,
        "root_id": row.root_id,
        "path": row.path,
        "source_kind": row.source_kind,
        "source": row.source,
        "commit": row.commit,
        "digest": row.digest,
        "replaced": row.replaced,
        "at_ms": row.at_ms,
    })
}

fn stage_json(staged: &Staged) -> Value {
    let record = &staged.record;
    let description = staged.check.description.as_deref().map_or("", str::trim);
    let files: Vec<Value> = staged
        .files
        .iter()
        .map(|file| {
            json!({
                "path": file.path,
                "bytes": file.bytes,
                "executable": file.executable,
                "text": file.text,
            })
        })
        .collect();
    let warnings: Vec<Value> = staged
        .files
        .iter()
        .filter(|file| file.executable)
        .map(|file| {
            json!({"code": "executable_file", "message": format!("{} is executable", file.path)})
        })
        .collect();
    let conflicts: Vec<Value> = staged
        .conflicts
        .iter()
        .map(|conflict| {
            json!({"root_id": conflict.root_id, "path": conflict.path.display().to_string()})
        })
        .collect();
    json!({
        "stage_id": record.id,
        "name": record.name,
        "description": description,
        "commit": record.commit,
        "digest": record.digest,
        "files": files,
        "errors": issues_json(&staged.check.errors),
        "warnings": warnings,
        "conflicts": conflicts,
        "expires_at_ms": record.expires_at_ms,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn a_skipped_entry_is_reported_by_its_full_path_and_reason() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let homes = Homes {
            claude: home.join(".claude"),
            agents: home.join(".agents"),
            omp: home.join(".omp"),
            omp_agent: home.join(".omp").join("agent"),
            codex: home.join(".codex"),
            copilot: home.join(".copilot"),
            home: home.clone(),
        };
        let hidden = homes.agents.join("skills").join(".archive");
        fs::create_dir_all(&hidden).unwrap();
        let inventory = skill_inventory::inventory(Some(&homes), &[], None);
        let agents = inventory
            .roots
            .iter()
            .find(|root| root.id == "user:agents")
            .unwrap();

        assert_eq!(
            root_json(agents)["skipped"],
            json!([{"path": hidden.display().to_string(), "reason": "hidden"}])
        );
    }
}
