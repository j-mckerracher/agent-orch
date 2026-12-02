## Fix: ORDER BY Bug in Price Query

**Mistake Class:** Type coercion - price stored as VARCHAR, sorted lexicographically

**Root Cause:** Schema migration wasn't applied everywhere; dev has DECIMAL, prod has VARCHAR

**Fix:** 
1. Add migration to cast column to DECIMAL
2. Update ORM mapping to expect numeric
3. Add NOT NULL constraint

**Proof:** 
- Unit test: verify sort order for $10, $2, $100
- Integration test: verify prod migration runs cleanly

**Rule:** All numeric columns must have explicit type in schema.
