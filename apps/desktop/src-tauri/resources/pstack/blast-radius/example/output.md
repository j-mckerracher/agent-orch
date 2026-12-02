## Blast Radius: MySQL → PostgreSQL Migration

**Confidence:** Medium (one prod incident in similar migration)

**Affected Components:**
- Order service (critical) - 150 read queries, 50 write queries
- Reporting service (non-critical) - 200 read queries
- Admin dashboard (critical) - 30 write queries

**Failure Modes:**
1. Query incompatibility (LIMIT syntax) → 2 queries affected
2. Connection pool exhaustion → mitigation: tune pool size
3. Replication lag → acceptable: async reporting allowed

**Recommendation:** Canary → 10% traffic → full rollout. Rollback plan: snapshot-restore (4hr RTO).
