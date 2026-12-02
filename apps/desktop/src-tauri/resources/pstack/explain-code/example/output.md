## How Redis Pub/Sub Differs from Kafka

**Scope:** Message queue and streaming architectures

**Complexity:** Low (well-documented systems)

**Key Differences:**

| Aspect | Redis Pub/Sub | Kafka |
|--------|--------------|-------|
| Persistence | No | Yes (configurable retention) |
| Ordering | Per channel | Per partition |
| Replay | No | Yes (offset-based) |
| Scalability | Single server | Cluster-distributed |
| Use Case | Real-time notifications | Event streams, analytics |

**Summary:** Use Redis for ephemeral real-time updates; use Kafka when you need durability, replay, and partitioned throughput.
