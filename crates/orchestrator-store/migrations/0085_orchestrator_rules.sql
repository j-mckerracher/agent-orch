-- User-defined rules injected into every orchestrator turn.
-- NULL means no rules are set.
ALTER TABLE orchestrator_settings ADD COLUMN orchestrator_rules TEXT
    CHECK (orchestrator_rules IS NULL OR (length(orchestrator_rules) BETWEEN 1 AND 4096 AND instr(orchestrator_rules, char(0)) = 0));

ALTER TABLE project_defaults ADD COLUMN rules TEXT
    CHECK (rules IS NULL OR (length(rules) BETWEEN 1 AND 4096 AND instr(rules, char(0)) = 0));
