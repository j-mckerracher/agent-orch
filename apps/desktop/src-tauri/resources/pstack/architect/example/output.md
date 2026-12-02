## Architecture: Real-time Notification System

**Problem:** Design a scalable notification system handling millions of subscribers with <100ms latency.

**Constraints:** 
- 10M+ subscribers
- Multiple notification types (email, SMS, push)
- Must support filtering by subscriber preferences
- Single source of truth for state

**Sketch:**
- Event Bus (Kafka/RabbitMQ) for ingest
- Fan-out service for type-specific delivery
- Preference cache (Redis) for filtering
- Dead-letter queue for failures

**Trade-offs:**
- Strong consistency vs. eventual consistency → chose eventual for latency
- Monolithic vs. microservice → monolithic first, fan-out services later

**Next:** Build Phase D prototype with one event type.
