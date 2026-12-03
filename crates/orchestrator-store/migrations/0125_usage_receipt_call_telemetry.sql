-- DPES-1106: Record how many API calls a Claude Code turn made, and how large its prompts were.
--
-- api_calls counts the top-level assistant messages of one turn. first_prompt_tokens is the prompt
-- size of its first call, which holds the startup context (hooks, skill listing, instructions).
-- peak_prompt_tokens is the largest prompt size of any call, which shows the growth. A prompt size
-- is input plus cache reads plus cache writes of one call. NULL is unknown, never zero: every
-- adapter other than Claude Code leaves all three NULL, and existing receipts stay unknown without
-- a backfill. Forward-only: there is no down migration.

ALTER TABLE usage_receipts ADD COLUMN api_calls INTEGER
    CHECK (api_calls IS NULL OR api_calls >= 0);

ALTER TABLE usage_receipts ADD COLUMN first_prompt_tokens INTEGER
    CHECK (first_prompt_tokens IS NULL OR first_prompt_tokens >= 0);

ALTER TABLE usage_receipts ADD COLUMN peak_prompt_tokens INTEGER
    CHECK (peak_prompt_tokens IS NULL OR peak_prompt_tokens >= 0);
