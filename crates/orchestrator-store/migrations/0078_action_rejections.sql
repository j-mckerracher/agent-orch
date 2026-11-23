-- DPES-1105: the actions of a turn's block that were refused, so the next turn's snapshot can say
-- which action failed and why.
--
-- A block with some refused actions still proceeds: its valid actions are stored and this column
-- lists the refused ones, one line each, such as "action 3 memory.set: invalid_field:key". Each
-- line holds only the position, the action kind and a code, never the action's text, so a refused
-- entry or objective is not stored or shown again. NULL means the turn had no refused action.
ALTER TABLE conversation_turns ADD COLUMN action_rejections TEXT
    CHECK (action_rejections IS NULL OR length(action_rejections) <= 4096);
