**Before applying locks:**
1. Can each worker own its own config section?
2. Can they write to separate files, then merge?
3. Can they push updates to a message queue instead?

**Only if none work:**
- Implement locking/mutexes as a last resort
- But first, eliminate the sharing

**Result:** No locking complexity; workers operate independently
