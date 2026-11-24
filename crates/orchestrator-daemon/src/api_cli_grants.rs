//! Time-bound CLI permissions: `cli_permissions.list`, `cli_permissions.grant`, and
//! `cli_permissions.revoke`.
//!
//! Write methods are routed user-only in the ipc crate (transport refuses non-approver sessions
//! before any parameter is read). Terms are validated by `orchestrator_core::cli_permission`.

use orchestrator_core::cli_permission::{
    CliDuration, CliGrant, CliGrantRefusal, CliGrantScope, CliGrantTerms, GUARDED_CLIS,
};
use orchestrator_store::CliPermissionStoreError;

use super::actions::project_name;
use super::projects_defaults::project_id_for_code;
use super::*;

const LIST_LIMIT_MAX: usize = 200;
const LIST_LIMIT_DEFAULT: usize = 50;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ScopeParams {
    Machine,
    Project { id: String },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GrantParams {
    cli: String,
    scope: ScopeParams,
    duration: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RevokeParams {
    grant_id: String,
    idempotency_key: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    include_ended: bool,
    #[serde(default)]
    limit: Option<usize>,
}

impl DaemonApi {
    /// `cli_permissions.list`: newest first, with the policy options the UI form offers.
    pub(super) fn cli_permissions_list(&self, params: Value) -> Result<Value, RpcError> {
        let request: ListParams = if params.is_null() {
            ListParams::default()
        } else {
            parse_params(params)?
        };
        let limit = request
            .limit
            .unwrap_or(LIST_LIMIT_DEFAULT)
            .clamp(1, LIST_LIMIT_MAX);
        let now = crate::executor::unix_now_ms();
        let mut grants = self
            .store
            .list_cli_grants(request.include_ended, now, limit + 1)
            .map_err(map_store_error)?;
        let more = grants.len() > limit;
        grants.truncate(limit);
        let wire: Vec<Value> = grants
            .iter()
            .map(|grant| self.cli_grant_wire(grant, now))
            .collect();
        Ok(json!({
            "grants": wire,
            "more": more,
            "policy": cli_permission_policy(),
        }))
    }

    /// `cli_permissions.grant`: grants one guarded CLI on the machine or one project. User-only.
    pub(super) fn cli_permissions_grant(&self, params: Value) -> Result<Value, RpcError> {
        let request: GrantParams = parse_params(params)?;
        let terms = self.cli_grant_terms(&request)?;
        let id = idempotency::stable_id("cli-grant", &request.idempotency_key);
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "cli_permissions.grant",
            &request.idempotency_key,
            &request,
            || {
                let now = crate::executor::unix_now_ms();
                let grant = self
                    .store
                    .create_cli_grant(&id, &terms, now)
                    .map_err(|error| self.map_cli_grant_error(error))?;
                Ok(json!({ "grant": self.cli_grant_wire(&grant, now) }))
            },
        )
    }

    /// `cli_permissions.revoke`: revokes a CLI grant immediately. User-only.
    pub(super) fn cli_permissions_revoke(&self, params: Value) -> Result<Value, RpcError> {
        let request: RevokeParams = parse_params(params)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "cli_permissions.revoke",
            &request.idempotency_key,
            &request,
            || {
                let now = crate::executor::unix_now_ms();
                let grant = self
                    .store
                    .revoke_cli_grant(&request.grant_id, now)
                    .map_err(|error| self.map_cli_grant_error(error))?
                    .ok_or(RpcError::GrantNotFound)?;
                Ok(json!({ "grant": self.cli_grant_wire(&grant, now) }))
            },
        )
    }

    fn cli_grant_terms(&self, request: &GrantParams) -> Result<CliGrantTerms, RpcError> {
        let duration = CliDuration::parse(&request.duration).ok_or(RpcError::GrantInvalid)?;
        let scope = match &request.scope {
            ScopeParams::Machine => CliGrantScope::Machine,
            ScopeParams::Project { id } => {
                project_id_for_code(&self.store, id).ok_or(RpcError::GrantNotFound)?;
                CliGrantScope::Project { id: id.clone() }
            }
        };
        let terms = CliGrantTerms {
            cli: request.cli.clone(),
            scope,
            duration,
        };
        terms
            .validate_terms()
            .map_err(|refusal| self.cli_grant_refused(refusal))?;
        Ok(terms)
    }

    fn cli_grant_refused(&self, refusal: CliGrantRefusal) -> RpcError {
        self.config
            .diagnostics
            .warn("api", "cli_grant_refused", &[("code", refusal.code())]);
        RpcError::GrantInvalid
    }

    fn map_cli_grant_error(&self, error: StoreError) -> RpcError {
        match CliPermissionStoreError::of(&error) {
            Some(CliPermissionStoreError::NotFound) => RpcError::GrantNotFound,
            Some(CliPermissionStoreError::Invalid(refusal)) => self.cli_grant_refused(refusal),
            Some(CliPermissionStoreError::IdInUse) => RpcError::Conflict,
            Some(CliPermissionStoreError::BadInput) => RpcError::InvalidParams,
            None => map_store_error(error),
        }
    }

    fn cli_grant_wire(&self, grant: &CliGrant, now_ms: u64) -> Value {
        let scope = match &grant.scope {
            CliGrantScope::Machine => json!({ "kind": "machine" }),
            CliGrantScope::Project { id } => {
                let label = project_id_for_code(&self.store, id)
                    .and_then(|project_id| project_name(&project_id).map(str::to_owned));
                json!({ "kind": "project", "id": id, "label": label })
            }
        };
        json!({
            "id": grant.id,
            "cli": grant.cli,
            "scope": scope,
            "duration": grant.duration.as_str(),
            "created_at_ms": grant.created_at_ms,
            "expires_at_ms": grant.expires_at_ms,
            "revoked_at_ms": grant.revoked_at_ms,
            "status": grant.status(now_ms).as_str(),
        })
    }
}

fn cli_permission_policy() -> Value {
    json!({
        "guarded_clis": GUARDED_CLIS,
        "durations": CliDuration::ALL.iter().map(|d| d.as_str()).collect::<Vec<_>>(),
    })
}
