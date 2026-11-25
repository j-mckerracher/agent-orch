-- Time-bound CLI permissions for guarded external/credentialed CLIs.
--
-- A grant is created once with fixed terms (cli, scope, duration, created_at_ms, expires_at_ms).
-- Only revoked_at_ms can be set, once, and rows are never deleted. Status (active, expired,
-- revoked) is computed on read from caller-supplied now_ms.

CREATE TABLE cli_permissions (
    id TEXT PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 120),
    cli TEXT NOT NULL CHECK (length(cli) BETWEEN 1 AND 64),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('machine', 'project')),
    project_code TEXT,
    duration TEXT NOT NULL CHECK (duration IN ('1h', '1d', '30d', '6m', '1y', 'forever')),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    expires_at_ms INTEGER CHECK (expires_at_ms IS NULL OR expires_at_ms > created_at_ms),
    revoked_at_ms INTEGER CHECK (revoked_at_ms IS NULL OR revoked_at_ms >= created_at_ms),
    CHECK ((duration = 'forever') = (expires_at_ms IS NULL)),
    CHECK (
        (scope_kind = 'machine' AND project_code IS NULL)
        OR (scope_kind = 'project' AND project_code IS NOT NULL AND length(project_code) BETWEEN 1 AND 128)
    )
);

CREATE INDEX cli_permissions_active
    ON cli_permissions(scope_kind, project_code, cli, expires_at_ms)
    WHERE revoked_at_ms IS NULL;

CREATE TRIGGER cli_permissions_fixed_terms
BEFORE UPDATE OF id, cli, scope_kind, project_code, duration, created_at_ms, expires_at_ms
ON cli_permissions
BEGIN
    SELECT RAISE(ABORT, 'cli permission terms never change');
END;

CREATE TRIGGER cli_permissions_revoke_once
BEFORE UPDATE OF revoked_at_ms ON cli_permissions
WHEN OLD.revoked_at_ms IS NOT NULL OR NEW.revoked_at_ms IS NULL
BEGIN
    SELECT RAISE(ABORT, 'a cli permission is revoked once and never restored');
END;

CREATE TRIGGER cli_permissions_no_delete
BEFORE DELETE ON cli_permissions
BEGIN
    SELECT RAISE(ABORT, 'cli permissions are never deleted');
END;
