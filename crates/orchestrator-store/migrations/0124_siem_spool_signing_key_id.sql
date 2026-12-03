-- The signing key ID that was configured in `siem-export.json` when the exporter wrote each spool
-- row. The exporter signs a batch with the key it holds now, so without this column a key rotation
-- would sign rows spooled under the old key ID with the new key. With it, the exporter refuses to
-- sign a row whose stamped key ID is not the key ID it holds.
--
-- Rows spooled before this migration have no stamp, and none is invented here: the column stays
-- NULL. The exporter adopts those rows under the key ID it starts with, once, and every row after
-- that carries the key ID in force when it was written.
ALTER TABLE siem_spool ADD COLUMN signing_key_id TEXT;
