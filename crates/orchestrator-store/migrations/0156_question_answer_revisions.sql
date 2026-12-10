-- DPES-940: keep answer revisions and retractions in the append-only decision log.
DROP TRIGGER decision_holds_question_closes_by_record;
DROP TRIGGER decision_holds_released_stays_released;

CREATE TABLE decision_answers_new (
    id INTEGER PRIMARY KEY,
    hold_id TEXT NOT NULL REFERENCES decision_holds(id),
    kind TEXT NOT NULL CHECK (kind IN ('answer', 'defer', 'reconcile', 'amend', 'retract')),
    text TEXT CHECK (text IS NULL OR length(text) BETWEEN 1 AND 4096),
    until_date TEXT
        CHECK (until_date IS NULL OR until_date GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    until_ms INTEGER CHECK (until_ms IS NULL
        OR (until_ms BETWEEN 1 AND 4102444800000 AND until_ms % 86400000 = 86399999)),
    recorded_by TEXT NOT NULL CHECK (recorded_by IN ('user', 'orchestrator')),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK ((until_date IS NULL) = (until_ms IS NULL)),
    CHECK (CASE kind
        WHEN 'defer' THEN until_date IS NOT NULL AND text IS NULL
        WHEN 'retract' THEN until_date IS NULL AND text IS NULL AND recorded_by = 'user'
        WHEN 'amend' THEN until_date IS NULL AND text IS NOT NULL AND recorded_by = 'user'
        ELSE until_date IS NULL AND text IS NOT NULL END)
);

INSERT INTO decision_answers_new
    (id, hold_id, kind, text, until_date, until_ms, recorded_by, recorded_at)
SELECT id, hold_id, kind, text, until_date, until_ms, recorded_by, recorded_at
FROM decision_answers;

DROP TABLE decision_answers;
ALTER TABLE decision_answers_new RENAME TO decision_answers;

CREATE INDEX decision_answers_by_hold ON decision_answers(hold_id, id);

CREATE TRIGGER decision_answers_open_question BEFORE INSERT ON decision_answers
WHEN NEW.kind NOT IN ('amend', 'retract') AND NOT EXISTS (
    SELECT 1 FROM decision_holds
    WHERE id = NEW.hold_id AND subject_kind = 'question' AND state = 'active')
BEGIN SELECT RAISE(ABORT, 'a decision record needs an open question'); END;

CREATE TRIGGER decision_answers_revisable_question BEFORE INSERT ON decision_answers
WHEN NEW.kind IN ('amend', 'retract') AND NOT EXISTS (
    SELECT 1 FROM decision_holds h JOIN decision_answers a ON a.id = (
        SELECT id FROM decision_answers WHERE hold_id = h.id AND kind <> 'defer'
        ORDER BY id DESC LIMIT 1)
    WHERE h.id = NEW.hold_id AND h.subject_kind = 'question' AND h.state = 'released'
      AND (h.question_key IS NULL OR h.question_key NOT IN ('pr-cap', 'pr-closed'))
      AND a.recorded_by = 'user' AND a.kind IN ('answer', 'amend'))
BEGIN SELECT RAISE(ABORT, 'a revision needs a closed user answer'); END;

CREATE TRIGGER decision_answers_append_only BEFORE UPDATE ON decision_answers
BEGIN SELECT RAISE(ABORT, 'a decision record never changes'); END;

CREATE TRIGGER decision_answers_no_delete BEFORE DELETE ON decision_answers
BEGIN SELECT RAISE(ABORT, 'decision records are never deleted'); END;

CREATE TRIGGER decision_holds_question_closes_by_record BEFORE UPDATE OF state ON decision_holds
WHEN NEW.subject_kind = 'question' AND NEW.state = 'released' AND COALESCE((
    SELECT kind FROM decision_answers WHERE hold_id = NEW.id AND kind <> 'defer'
    ORDER BY id DESC LIMIT 1), '') NOT IN ('answer', 'reconcile')
BEGIN SELECT RAISE(ABORT, 'a question closes only by an answer or reconcile'); END;

CREATE TRIGGER decision_holds_released_stays_released BEFORE UPDATE ON decision_holds
WHEN OLD.state = 'released' AND NOT (
    OLD.subject_kind = 'question' AND NEW.state = 'active' AND NEW.released_at IS NULL
    AND NEW.rowid = OLD.rowid
    AND COALESCE((SELECT kind FROM decision_answers WHERE hold_id = OLD.id
        ORDER BY id DESC LIMIT 1), '') = 'retract')
BEGIN SELECT RAISE(ABORT, 'a released hold stays released'); END;

-- A queued decision revision stays pending until a turn accepts it.
CREATE TABLE conversation_question_revisions (
    hold_id TEXT PRIMARY KEY REFERENCES decision_holds(id),
    record_id INTEGER NOT NULL UNIQUE REFERENCES decision_answers(id)
);

-- Before the first launch, a question reply has no attempt yet, just like a user message.
CREATE TABLE task_messages_new (
    id INTEGER PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('answer', 'reconcile', 'message')),
    question_id TEXT REFERENCES decision_holds(id),
    text TEXT,
    message_key TEXT UNIQUE CHECK (message_key IS NULL OR length(message_key) BETWEEN 1 AND 160),
    delivered_session_id TEXT CHECK (delivered_session_id IS NULL
        OR length(delivered_session_id) > 0),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    author TEXT NOT NULL DEFAULT 'orchestrator'
        CHECK (author IN ('orchestrator', 'user', 'pull_request')),
    CHECK (text IS NULL OR length(text) BETWEEN 0 AND 4096
        OR (author = 'pull_request' AND length(CAST(text AS BLOB)) BETWEEN 1 AND 16384)),
    CHECK (CASE WHEN kind = 'message'
        THEN text IS NOT NULL AND question_id IS NULL AND message_key IS NOT NULL
        ELSE text IS NULL AND question_id IS NOT NULL AND message_key IS NULL END),
    CHECK (attempt_id IS NOT NULL OR question_id IS NOT NULL OR author = 'user'),
    FOREIGN KEY (task_id, attempt_id) REFERENCES attempts(task_id, id)
);

INSERT INTO task_messages_new
    (id, task_id, attempt_id, kind, question_id, text, message_key, delivered_session_id,
     created_at, author)
SELECT id, task_id, attempt_id, kind, question_id, text, message_key, delivered_session_id,
       created_at, author
FROM task_messages;

CREATE TABLE task_message_images_new (
    id INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES task_messages_new(id),
    position INTEGER NOT NULL CHECK (position >= 1),
    mime_type TEXT NOT NULL
        CHECK (mime_type IN ('image/png', 'image/jpeg', 'image/gif', 'image/webp')),
    data BLOB NOT NULL CHECK (length(data) > 0),
    UNIQUE (message_id, position)
);

INSERT INTO task_message_images_new (id, message_id, position, mime_type, data)
SELECT id, message_id, position, mime_type, data FROM task_message_images;

DROP TABLE task_message_images;
DROP TABLE task_messages;
ALTER TABLE task_messages_new RENAME TO task_messages;
ALTER TABLE task_message_images_new RENAME TO task_message_images;

CREATE INDEX task_messages_undelivered
    ON task_messages(task_id) WHERE delivered_session_id IS NULL;
CREATE INDEX task_messages_question ON task_messages(question_id) WHERE question_id IS NOT NULL;

CREATE TRIGGER task_messages_delivered_once
BEFORE UPDATE ON task_messages
WHEN OLD.delivered_session_id IS NOT NULL
    OR NEW.delivered_session_id IS NULL
    OR NEW.id IS NOT OLD.id OR NEW.task_id IS NOT OLD.task_id
    OR NEW.attempt_id IS NOT OLD.attempt_id OR NEW.kind IS NOT OLD.kind
    OR NEW.question_id IS NOT OLD.question_id OR NEW.text IS NOT OLD.text
    OR NEW.message_key IS NOT OLD.message_key OR NEW.created_at IS NOT OLD.created_at
    OR NEW.author IS NOT OLD.author
BEGIN
    SELECT RAISE(ABORT, 'a task message is only marked delivered, once');
END;

CREATE TRIGGER task_messages_gated_delete BEFORE DELETE ON task_messages
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'task messages are deleted only by retention');
END;

CREATE TRIGGER task_message_images_no_update BEFORE UPDATE ON task_message_images
BEGIN
    SELECT RAISE(ABORT, 'task message pictures are never changed');
END;

CREATE TRIGGER task_message_images_gated_delete BEFORE DELETE ON task_message_images
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'task message pictures are deleted only by retention');
END;