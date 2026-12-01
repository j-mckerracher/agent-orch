-- DPES-1108: a message MCAO writes from what reviewers and CI said about a worker's pull request.
--
-- The author `pull_request` is the only one whose text may run past an answer: up to 16 KiB, counted in
-- bytes, because one message gathers every event of a pull request. The other authors keep the 4096
-- character limit. SQLite cannot alter a CHECK, so task_messages is rebuilt as migration 0075 did.
-- Every row keeps its id and its author, and the delivered-once and gated-delete triggers are created
-- again unchanged.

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
    CHECK (text IS NULL OR length(text) BETWEEN 1 AND 4096
        OR (author = 'pull_request' AND length(CAST(text AS BLOB)) BETWEEN 1 AND 16384)),
    CHECK (CASE WHEN kind = 'message'
        THEN text IS NOT NULL AND question_id IS NULL AND message_key IS NOT NULL
        ELSE text IS NULL AND question_id IS NOT NULL AND message_key IS NULL END),
    CHECK (attempt_id IS NOT NULL OR (kind = 'message' AND author = 'user')),
    FOREIGN KEY (task_id, attempt_id) REFERENCES attempts(task_id, id)
);

INSERT INTO task_messages_new
    (id, task_id, attempt_id, kind, question_id, text, message_key, delivered_session_id,
     created_at, author)
SELECT id, task_id, attempt_id, kind, question_id, text, message_key, delivered_session_id,
       created_at, author
FROM task_messages;

DROP TABLE task_messages;
ALTER TABLE task_messages_new RENAME TO task_messages;

CREATE INDEX task_messages_undelivered
    ON task_messages(task_id) WHERE delivered_session_id IS NULL;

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
