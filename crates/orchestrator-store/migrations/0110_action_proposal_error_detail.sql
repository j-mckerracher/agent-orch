-- DPES-1106: Keep why a failed action failed.
--
-- error_code is a stable word such as `invalid`, which tells the orchestrator and the user
-- nothing they can act on. error_detail holds the rule that refused the action and the next
-- step. The store redacts and bounds it before writing, so the column only ever holds text
-- that is safe to show. Null for every proposal without a detail, including the rows that
-- existed before this migration. No trigger names this column, so ALTER is enough.
-- Forward-only: there is no down migration.

ALTER TABLE action_proposals ADD COLUMN error_detail TEXT
    CHECK (error_detail IS NULL OR length(error_detail) BETWEEN 1 AND 1024);
