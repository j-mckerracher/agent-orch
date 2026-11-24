-- DPES-1105: the read-only report tools are enabled by default, for every install.
--
-- Why this overwrites stored values. Migration 0039 inserts the one settings row before
-- migration 0049 adds `mcp_server_enabled DEFAULT 0`. So a fresh install and an existing install
-- hold the same 0 in that column, and an explicit "off" from 0.1.41 looks the same as a switch the
-- user never touched. Changing the default alone would leave the existing row at 0, and would
-- leave a fresh install at 0 too. The UPDATE below therefore sets every row to 1. That overwrites
-- an explicit "off" from 0.1.41, and the previous value cannot be recovered afterwards. The user
-- chose the default with this overwrite explained.
--
-- It runs once. After it, a user who disables the switch in Settings stays disabled: the
-- migration does not run again, and the settings patch is the only writer after that.
--
-- SQLite cannot change a column's default in place, so the table is rebuilt with the new default
-- under the same CHECK constraints, every other column copied as it was, and the keep-row trigger
-- recreated.

CREATE TABLE orchestrator_settings_next (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    load_cpu_percent INTEGER NOT NULL DEFAULT 80
        CHECK (load_cpu_percent BETWEEN 50 AND 100),
    load_memory_percent INTEGER NOT NULL DEFAULT 85
        CHECK (load_memory_percent BETWEEN 50 AND 100),
    load_disk_percent INTEGER NOT NULL DEFAULT 90
        CHECK (load_disk_percent BETWEEN 50 AND 100),
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    monitoring_mode TEXT NOT NULL DEFAULT 'on'
        CHECK (monitoring_mode IN ('on', 'quiet', 'off', 'away')),
    base_interval_secs INTEGER NOT NULL DEFAULT 600
        CHECK (base_interval_secs BETWEEN 60 AND 14400),
    min_interval_secs INTEGER NOT NULL DEFAULT 60
        CHECK (min_interval_secs BETWEEN 10 AND 14400),
    wake_hourly_cap INTEGER DEFAULT 6
        CHECK (wake_hourly_cap IS NULL OR wake_hourly_cap BETWEEN 1 AND 1000),
    wake_daily_cap INTEGER DEFAULT 40
        CHECK (wake_daily_cap IS NULL OR wake_daily_cap BETWEEN 1 AND 10000),
    wake_daily_token_budget INTEGER
        CHECK (wake_daily_token_budget IS NULL OR wake_daily_token_budget > 0),
    attempt_wall_minutes INTEGER NOT NULL DEFAULT 120
        CHECK (attempt_wall_minutes BETWEEN 5 AND 1440),
    wake_cursor INTEGER NOT NULL DEFAULT 0
        CHECK (wake_cursor >= 0),
    chat_pr_delivery INTEGER NOT NULL DEFAULT 0
        CHECK (chat_pr_delivery IN (0, 1)),
    away_since_ms INTEGER
        CHECK (away_since_ms IS NULL OR away_since_ms >= 0),
    brief_from_ms INTEGER
        CHECK (brief_from_ms IS NULL OR brief_from_ms >= 0),
    brief_to_ms INTEGER
        CHECK (brief_to_ms IS NULL OR brief_to_ms >= 0),
    mcp_server_enabled INTEGER NOT NULL DEFAULT 1
        CHECK (mcp_server_enabled IN (0, 1)),
    home_directory TEXT
        CHECK (home_directory IS NULL OR length(home_directory) BETWEEN 1 AND 4096),
    dispatch_defaults TEXT NOT NULL
        DEFAULT '{"default_agent":null,"providers":{}}',
    autonomous_actions INTEGER NOT NULL DEFAULT 1
        CHECK (autonomous_actions IN (0, 1))
);

INSERT INTO orchestrator_settings_next (
    id, load_cpu_percent, load_memory_percent, load_disk_percent, updated_at, monitoring_mode,
    base_interval_secs, min_interval_secs, wake_hourly_cap, wake_daily_cap, wake_daily_token_budget,
    attempt_wall_minutes, wake_cursor, chat_pr_delivery, away_since_ms, brief_from_ms, brief_to_ms,
    mcp_server_enabled, home_directory, dispatch_defaults, autonomous_actions
)
SELECT
    id, load_cpu_percent, load_memory_percent, load_disk_percent, updated_at, monitoring_mode,
    base_interval_secs, min_interval_secs, wake_hourly_cap, wake_daily_cap, wake_daily_token_budget,
    attempt_wall_minutes, wake_cursor, chat_pr_delivery, away_since_ms, brief_from_ms, brief_to_ms,
    mcp_server_enabled, home_directory, dispatch_defaults, autonomous_actions
FROM orchestrator_settings;

DROP TABLE orchestrator_settings;

ALTER TABLE orchestrator_settings_next RENAME TO orchestrator_settings;

CREATE TRIGGER orchestrator_settings_keep_row
BEFORE DELETE ON orchestrator_settings
BEGIN
    SELECT RAISE(ABORT, 'the orchestrator settings row is never deleted');
END;

UPDATE orchestrator_settings SET mcp_server_enabled = 1;
