//! External MCP servers: `mcp_servers.list`, `mcp_servers.add`, `mcp_servers.set_enabled`,
//! `mcp_servers.remove`, and `mcp_servers.discover`, which reads the servers other tools configure
//! on this computer (`mcp_discover.rs`). All five are user-only in the ipc crate.
//!
//! A reply names each header and variable but never gives its value. A launch reads the values from
//! the store, and a diagnostic records only the refusal code.

use orchestrator_core::mcp_server::{McpServerRecord, McpServerScope, McpServerSpec, McpTransport};
use orchestrator_store::McpServerStoreError;

use super::mcp_discover::{default_sources, discover_from_sources};
use super::projects_defaults::project_id_for_code;
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AddParams {
    idempotency_key: String,
    name: String,
    transport: McpTransport,
    scope: McpServerScope,
    enabled: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SetEnabledParams {
    idempotency_key: String,
    server_id: String,
    enabled: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RemoveParams {
    idempotency_key: String,
    server_id: String,
}

impl DaemonApi {
    /// `mcp_servers.list`: every server, oldest first.
    pub(super) fn mcp_servers_list(&self, params: Value) -> Result<Value, RpcError> {
        if !params.is_null() {
            let _: ListParams = parse_params(params)?;
        }
        let servers = self.store.list_mcp_servers().map_err(map_store_error)?;
        let wire: Vec<Value> = servers.iter().map(server_wire).collect();
        Ok(json!({ "servers": wire }))
    }

    /// `mcp_servers.discover`: the MCP servers other AI tools on this computer configure, read
    /// from their config files. Nothing is stored.
    pub(super) fn mcp_servers_discover(&self, params: Value) -> Result<Value, RpcError> {
        if !params.is_null() {
            let _: ListParams = parse_params(params)?;
        }
        Ok(discover_from_sources(&default_sources()))
    }

    /// `mcp_servers.add`: stores a definition. A project scope must name a registered project.
    pub(super) fn mcp_servers_add(&self, params: Value) -> Result<Value, RpcError> {
        let request: AddParams = parse_params(params)?;
        let spec = McpServerSpec {
            name: request.name.clone(),
            transport: request.transport.clone(),
            scope: request.scope.clone(),
            enabled: request.enabled.unwrap_or(true),
        };
        if let Some(code) = spec.scope.project_code() {
            project_id_for_code(&self.store, code).ok_or(RpcError::NotFound)?;
        }
        let id = idempotency::stable_id("mcp-srv", &request.idempotency_key);
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "mcp_servers.add",
            &request.idempotency_key,
            &request,
            || {
                let now = crate::executor::unix_now_ms();
                let (record, created) = self
                    .store
                    .create_mcp_server(&id, &spec, now)
                    .map_err(|error| self.map_mcp_server_error(error))?;
                Ok(json!({ "server": server_wire(&record), "created": created }))
            },
        )
    }

    /// `mcp_servers.set_enabled`: turns a stored server on or off.
    pub(super) fn mcp_servers_set_enabled(&self, params: Value) -> Result<Value, RpcError> {
        let request: SetEnabledParams = parse_params(params)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "mcp_servers.set_enabled",
            &request.idempotency_key,
            &request,
            || {
                let now = crate::executor::unix_now_ms();
                let record = self
                    .store
                    .set_mcp_server_enabled(&request.server_id, request.enabled, now)
                    .map_err(|error| self.map_mcp_server_error(error))?;
                Ok(json!({ "server": server_wire(&record) }))
            },
        )
    }

    /// `mcp_servers.remove`: deletes a stored server. An unknown id gives `removed: false`.
    pub(super) fn mcp_servers_remove(&self, params: Value) -> Result<Value, RpcError> {
        let request: RemoveParams = parse_params(params)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "mcp_servers.remove",
            &request.idempotency_key,
            &request,
            || {
                let removed = self
                    .store
                    .remove_mcp_server(&request.server_id)
                    .map_err(map_store_error)?;
                Ok(json!({ "removed": removed, "server_id": request.server_id }))
            },
        )
    }

    fn map_mcp_server_error(&self, error: StoreError) -> RpcError {
        match McpServerStoreError::of(&error) {
            Some(McpServerStoreError::Invalid(refusal)) => {
                self.config.diagnostics.warn(
                    "api",
                    "mcp_server_refused",
                    &[("code", refusal.code())],
                );
                RpcError::InvalidParamsDetail(refusal.message().to_owned())
            }
            Some(McpServerStoreError::DuplicateName | McpServerStoreError::IdInUse) => {
                RpcError::Conflict
            }
            Some(McpServerStoreError::BadInput) => RpcError::InvalidParams,
            Some(McpServerStoreError::NotFound) => RpcError::NotFound,
            None => map_store_error(error),
        }
    }
}

/// A server on the wire: its transport with header and variable names only, never their values.
fn server_wire(record: &McpServerRecord) -> Value {
    let transport = match &record.transport {
        McpTransport::Http { url, .. } => json!({
            "kind": "http",
            "url": url,
            "header_names": record.redacted_header_names(),
        }),
        McpTransport::Sse { url, .. } => json!({
            "kind": "sse",
            "url": url,
            "header_names": record.redacted_header_names(),
        }),
        McpTransport::Stdio { command, args, .. } => json!({
            "kind": "stdio",
            "command": command,
            "args": args,
            "env_names": record.redacted_env_names(),
        }),
    };
    json!({
        "id": record.id,
        "name": record.name,
        "enabled": record.enabled,
        "scope": record.scope,
        "transport": transport,
        "created_at_ms": record.created_at_ms,
        "updated_at_ms": record.updated_at_ms,
    })
}
