-- DPES-1105: Show the orchestrator's reason on a review card.
--
-- why is the one-line reason the person reads on a card, written by the orchestrator for its
-- action. It is display text only: params_json, the digest and the subject never include it, so
-- approval binds the same parameters with or without a reason. Null for every proposal whose
-- block gave no reason, including the rows that existed before this migration. No trigger names
-- this column, so ALTER is enough. Forward-only: there is no down migration.

ALTER TABLE action_proposals ADD COLUMN why TEXT
    CHECK (why IS NULL OR length(why) BETWEEN 1 AND 280);
