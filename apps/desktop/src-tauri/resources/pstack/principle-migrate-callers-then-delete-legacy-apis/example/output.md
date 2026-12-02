**Step 1: Update all callers**
- Find every service, client, and script using the old endpoint
- Migrate each to the new API

**Step 2: Monitor and verify**
- Deploy changes and verify no calls reach the old endpoint
- Watch metrics for 1-2 weeks

**Step 3: Delete the legacy API**
- Only after zero traffic observed
- Risk of breakage is now zero
