Before choosing one approach, explore the design space:

- In-memory cache (fast, single-instance, lost on restart)
- Redis (distributed, persistent, external dependency)
- Database-level caching (leverages query engine, harder to invalidate)
- CDN (great for read-heavy assets, not for dynamic data)
- Lazy evaluation (compute on-demand, no stale data)

Evaluate trade-offs for your workload before picking one.
