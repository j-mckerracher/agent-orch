-- Direct MCP servers: external MCP servers MCAO injects into Claude Code, Codex and GitHub Copilot
-- launches, scoped to the machine or to one project.
--
-- A row is created once with its name, scope and transport. Afterwards only enabled and
-- updated_at_ms change, and a removed row is deleted outright. config_json holds the serialized
-- transport, header and environment values included; IPC returns only their names.

CREATE TABLE mcp_servers (
    id TEXT PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 120),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('machine', 'project')),
    project_code TEXT NOT NULL DEFAULT '',
    transport_kind TEXT NOT NULL CHECK (transport_kind IN ('http', 'sse', 'stdio')),
    config_json TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    UNIQUE (name, scope_kind, project_code),
    CHECK (
        (scope_kind = 'machine' AND project_code = '')
        OR (scope_kind = 'project' AND length(project_code) BETWEEN 1 AND 128)
    )
);

CREATE INDEX mcp_servers_enabled_scope
    ON mcp_servers (enabled, scope_kind, project_code);
