**Design idempotent operations:**
1. Check if record already exists before inserting
2. Use UPDATE or UPSERT instead of INSERT
3. Store checksums to detect duplicate processing
4. Tag each operation with a unique request ID

**Result:** Retrying a failed sync is safe—running it twice produces the same state as running it once.
