## Debug: 503 Intermittent Failures

**Frame:** Service returns 503 under sustained load (>500 req/s). No error logs.

**Workflow:**
1. Check infrastructure: CPU/memory usage is normal
2. Check database: query times normal, connection pool shows max connections reached
3. Check code: database initialization is sequential, max_pool=10 (too low for load)

**Root Cause:** Connection pool exhausted; queries queue up, timeout hit

**Solution:** Increase pool size to 50, monitor connection count

**Proof:** Reproduce with load test, verify 503s stop, monitor stays under limit
