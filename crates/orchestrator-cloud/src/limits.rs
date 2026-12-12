//! The named bounds of cloud execution (DPES-882). Every cap the daemon enforces is one of these, so
//! a change is made here and reviewed as a policy change.

/// Cloud runs in flight at once. The daemon may override it from `AGENT_ORCH_CLOUD_MAX_CONCURRENT_RUNS`,
/// up to `CLOUD_OVERRIDE_CEILING_FACTOR` times this value.
pub const CLOUD_MAX_CONCURRENT_RUNS: usize = 1000;
/// Cloud tasks waiting to dispatch at once. The daemon may override it from
/// `AGENT_ORCH_CLOUD_MAX_QUEUED_TASKS`, up to `CLOUD_OVERRIDE_CEILING_FACTOR` times this value.
pub const CLOUD_MAX_QUEUED_TASKS: usize = 100_000;
/// Uploads in flight at once, with no daemon override. `submit` reads the whole archive, and any dependency bundle, into
/// memory, so each in-flight upload may hold up to `CLOUD_SOURCE_MAX_BYTES` plus `MAX_DEPENDENCY_BYTES`. Two bounds the
/// peak to twice that.
pub const CLOUD_SUBMIT_CONCURRENCY: usize = 2;
/// Queued cloud tasks the dispatcher reads per keyset page.
pub const CLOUD_DISPATCH_PAGE_SIZE: usize = 256;
/// Request rows the dispatcher reads per tick while it releases the rows of finished cloud tasks. Each tick reads one
/// page, so the work per tick is fixed however many cloud tasks the store holds.
pub const CLOUD_REQUEST_SWEEP_PAGE: usize = 1024;
/// The default budget of every cloud run, in seconds. The protocol accepts 60 to 7200.
pub const CLOUD_RUNTIME_SECONDS: u64 = 1800;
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
/// Cloud runs the reconciler polls in one tick: a tick never issues more status reads than this.
pub const CLOUD_RECONCILE_POLLS_PER_TICK: usize = 32;
/// Running cloud tasks the reconciler reads per keyset page.
pub const CLOUD_RECONCILE_PAGE_SIZE: usize = 256;
/// Seconds between reconciler ticks: a run is not polled more often than this.
pub const CLOUD_RECONCILE_INTERVAL_SECS: u64 = 15;
/// Result imports in flight at once. Each downloads and verifies a bundle, so the bound caps
/// peak disk use.
pub const CLOUD_IMPORT_CONCURRENCY: usize = 2;
/// Approved candidate checks in flight at once. A check resets a treehouse slot and runs the contract
/// checks locally, so the bound caps local load.
pub const CLOUD_CHECK_CONCURRENCY: usize = 1;
