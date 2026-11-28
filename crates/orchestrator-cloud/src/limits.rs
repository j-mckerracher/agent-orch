//! The named bounds of cloud execution (DPES-882). Every cap the daemon enforces is one of these, so
//! a change is made here and reviewed as a policy change.

/// Cloud runs in flight at once. The daemon may override it from `AGENT_ORCH_CLOUD_MAX_CONCURRENT_RUNS`,
/// up to `CLOUD_OVERRIDE_CEILING_FACTOR` times this value.
pub const CLOUD_MAX_CONCURRENT_RUNS: usize = 1000;
/// Cloud tasks waiting to dispatch at once. The daemon may override it from
/// `AGENT_ORCH_CLOUD_MAX_QUEUED_TASKS`, up to `CLOUD_OVERRIDE_CEILING_FACTOR` times this value.
pub const CLOUD_MAX_QUEUED_TASKS: usize = 100_000;
/// Uploads in flight at once, with no daemon override. `submit` reads the whole archive into memory,
/// so each in-flight upload may hold up to `CLOUD_SOURCE_MAX_BYTES`. Two bounds the peak to twice that.
pub const CLOUD_SUBMIT_CONCURRENCY: usize = 2;
/// Queued cloud tasks the dispatcher reads per keyset page.
pub const CLOUD_DISPATCH_PAGE_SIZE: usize = 256;
/// Finished cloud tasks whose request row the dispatcher deletes per tick. A finished task is never queued again,
/// so its row is released; one page per tick bounds each tick's write on a large backlog.
pub const CLOUD_REQUEST_PURGE_PAGE: usize = 1024;
/// The budget of every cloud run, in seconds. The protocol accepts 60 to 7200.
pub const CLOUD_RUNTIME_SECONDS: u64 = 7200;
/// The largest source archive a cloud run may upload.
pub const CLOUD_SOURCE_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// A daemon override may raise a count to at most this many times its default.
pub const CLOUD_OVERRIDE_CEILING_FACTOR: usize = 10;
/// Submits one task makes before it fails, counting the first. A submit whose answer was lost, or
/// whose request id expired, takes the next attempt (DPES-882 decision 002-3).
pub const CLOUD_SUBMIT_ATTEMPTS: u32 = 3;
/// The sleep before the first retry of a submit, in seconds. Each later retry doubles it. It runs on
/// the upload worker, never on the executor tick.
pub const CLOUD_SUBMIT_BACKOFF_SECS: u64 = 2;
