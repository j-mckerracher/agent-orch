**Move approval off the critical path:**
1. Start deployment immediately (with feature flags off)
2. Notify user asynchronously
3. User approves in parallel while system prepares
4. Complete the final step (flip feature flag)

**Result:** Users unblocked; approval happens in background
