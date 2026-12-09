-- DPES-1359: the daemon's record of what became of each action in a turn's block, in block order.
--
-- Written with the block, in the turn's completion transaction. An action that became a proposal is
-- stored as a link to it, and its outcome is read from that proposal's current state, so it follows a
-- later approval or execution. An action the daemon refused at once, and a whole block it could not
-- read, is stored with its disposition and reason. A JSON array, so the ledger is read with its turn.
-- NULL means the turn had no action block.
ALTER TABLE conversation_turns ADD COLUMN action_outcomes TEXT
    CHECK (action_outcomes IS NULL OR (json_valid(action_outcomes) AND length(action_outcomes) <= 8192));
