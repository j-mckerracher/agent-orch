-- DPES-1105 part 3b: a turn that started a web fetch or search.
--
-- conversation_turns.read_web is set when the turn starts a tool that fetches or searches the
-- web. Web content is untrusted input, so a turn with read_web set may not act on its own (the
-- same rule as read_report, in migration 0044, made stricter). The column is set on the event
-- path and is not capped like the stored tool rows, so the mark is not lost when a turn runs
-- many tools.
ALTER TABLE conversation_turns ADD COLUMN read_web INTEGER NOT NULL DEFAULT 0 CHECK (read_web IN (0, 1));
