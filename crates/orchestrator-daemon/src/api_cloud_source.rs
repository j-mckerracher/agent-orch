//! Where a cloud run's source comes from (DPES-1292 S7). A commit the owner's GitHub grant reaches is named by
//! reference, so no repository is uploaded. An explicit cloud run keeps the upload when GitHub is not in use. An
//! overflow placement never uploads: without a connection it waits, and with the controller's GitHub source switched
//! off it returns to the local queue.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use orchestrator_cloud::github::GrantStatus;
use orchestrator_cloud::Error as CloudError;
use orchestrator_core::execution_guard::CloudRefusal;

use super::cloud_github::is_source_off;

/// How long the overflow pass reuses the owner's GitHub source before it asks the controller again.
const GITHUB_SOURCE_TTL: Duration = Duration::from_secs(15);

/// How long a failed source read is not retried. Each read may start the gcloud sign-in, so a missing sign-in is not
/// re-read on every pass.
const GITHUB_SOURCE_RETRY: Duration = Duration::from_secs(60);

/// The owner's GitHub source, as the controller reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GithubSource {
    /// The controller has its GitHub source switched off and mounts no GitHub route.
    Off,
    /// The controller is on, and the owner has no GitHub grant.
    Disconnected,
    /// The controller is on, and the owner has a grant. Whether the grant still refreshes is the controller's decision
    /// at admission, so a refused run reports it as a typed refusal.
    Connected,
}

/// The source one run is submitted with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceChoice {
    /// The cloud clones the pushed commit with the owner's grant, and only the task text is uploaded.
    Reference,
    /// The repository is exported and uploaded with its task text, as runs were before GitHub sources.
    Upload,
}

/// Maps the controller's answer to the owner's GitHub source. A missing or expired gcloud sign-in is `SignInRequired`,
/// and any other failure is `GithubUnreachable`, which is retried on a later pass.
pub(crate) fn github_source_of(
    answer: Result<GrantStatus, CloudError>,
) -> Result<GithubSource, CloudRefusal> {
    match answer {
        Ok(GrantStatus::Disconnected) => Ok(GithubSource::Disconnected),
        Ok(GrantStatus::Connected(_)) => Ok(GithubSource::Connected),
        Err(error) if is_source_off(&error) => Ok(GithubSource::Off),
        Err(CloudError::Credentials(_)) => Err(CloudRefusal::SignInRequired),
        Err(_) => Err(CloudRefusal::GithubUnreachable),
    }
}

/// The source of one run. An overflow placement (`placed`) never uploads, so without a connection the run is refused:
/// `GithubNotConnected` waits for the connection, and `GithubSourceOff` returns the task to the local queue.
pub(crate) fn choose_source(
    placed: bool,
    github: GithubSource,
) -> Result<SourceChoice, CloudRefusal> {
    match (github, placed) {
        (GithubSource::Connected, _) => Ok(SourceChoice::Reference),
        (_, false) => Ok(SourceChoice::Upload),
        (GithubSource::Disconnected, true) => Err(CloudRefusal::GithubNotConnected),
        (GithubSource::Off, true) => Err(CloudRefusal::GithubSourceOff),
    }
}

/// The owner's GitHub source, read at most once per `GITHUB_SOURCE_TTL` by the overflow pass (DPES-1292). A submit reads
/// it fresh, so a run is never submitted on a stale answer.
#[derive(Default)]
pub(crate) struct GithubSourceCache(Mutex<GithubSourceCacheState>);

#[derive(Default)]
struct GithubSourceCacheState {
    entry: Option<(Instant, GithubSource)>,
    refreshing: bool,
    failed_at: Option<Instant>,
}

impl GithubSourceCache {
    /// The cached source while it is fresh. Otherwise `read` answers, and its answer is cached.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn current(
        &self,
        read: impl FnOnce() -> Result<GithubSource, CloudRefusal>,
    ) -> Result<GithubSource, CloudRefusal> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, source)) = state.entry {
            if at.elapsed() < GITHUB_SOURCE_TTL {
                return Ok(source);
            }
        }
        let source = read()?;
        state.entry = Some((Instant::now(), source));
        Ok(source)
    }

    /// Non-blocking read for the scheduler: returns the cached fresh value (if any) and whether the caller
    /// should spawn a background refresh (at most one refresh runs at a time).
    pub(crate) fn read_cached(&self) -> (Option<GithubSource>, bool) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, source)) = state.entry {
            if at.elapsed() < GITHUB_SOURCE_TTL {
                return (Some(source), false);
            }
        }
        if let Some(failed) = state.failed_at {
            if failed.elapsed() < GITHUB_SOURCE_RETRY {
                return (None, false);
            }
        }
        let start = !state.refreshing;
        if start {
            state.refreshing = true;
        }
        (None, start)
    }

    /// Records the result of a background refresh and releases the in-flight flag.
    pub(crate) fn finish_refresh(&self, result: Result<GithubSource, CloudRefusal>) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match result {
            Ok(source) => {
                state.entry = Some((Instant::now(), source));
                state.failed_at = None;
            }
            Err(_) => state.failed_at = Some(Instant::now()),
        }
        state.refreshing = false;
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_run_references_a_connected_owner_and_uploads_otherwise() {
        assert_eq!(
            choose_source(false, GithubSource::Connected),
            Ok(SourceChoice::Reference)
        );
        assert_eq!(
            choose_source(false, GithubSource::Disconnected),
            Ok(SourceChoice::Upload)
        );
        assert_eq!(
            choose_source(false, GithubSource::Off),
            Ok(SourceChoice::Upload)
        );
    }

    #[test]
    fn an_overflow_placement_never_uploads() {
        assert_eq!(
            choose_source(true, GithubSource::Connected),
            Ok(SourceChoice::Reference)
        );
        assert_eq!(
            choose_source(true, GithubSource::Disconnected),
            Err(CloudRefusal::GithubNotConnected)
        );
        assert_eq!(
            choose_source(true, GithubSource::Off),
            Err(CloudRefusal::GithubSourceOff)
        );
    }

    #[test]
    fn the_switched_off_answer_is_off_and_any_other_failure_is_retried() {
        let off = CloudError::Http {
            status: 404,
            code: "github_source_off".to_owned(),
            message: String::new(),
            retryable: false,
        };
        assert_eq!(github_source_of(Err(off)), Ok(GithubSource::Off));
        let iam_404 = CloudError::Http {
            status: 404,
            code: "http_404".to_owned(),
            message: String::new(),
            retryable: false,
        };
        assert_eq!(
            github_source_of(Err(iam_404)),
            Err(CloudRefusal::GithubUnreachable)
        );
        assert_eq!(
            github_source_of(Err(CloudError::NoAnswer)),
            Err(CloudRefusal::GithubUnreachable)
        );
        assert_eq!(
            github_source_of(Ok(GrantStatus::Disconnected)),
            Ok(GithubSource::Disconnected)
        );
    }

    #[test]
    fn the_overflow_pass_reads_the_source_once_within_the_ttl() {
        let cache = GithubSourceCache::default();
        let mut reads = 0;
        for _ in 0..3 {
            let source = cache.current(|| {
                reads += 1;
                Ok(GithubSource::Connected)
            });
            assert_eq!(source, Ok(GithubSource::Connected));
        }
        assert_eq!(reads, 1);
    }

    #[test]
    fn a_missing_gcloud_sign_in_is_sign_in_required_not_unreachable() {
        let credentials =
            CloudError::Credentials("gcloud did not issue an identity token".to_owned());
        assert_eq!(
            github_source_of(Err(credentials)),
            Err(CloudRefusal::SignInRequired)
        );
    }

    #[test]
    fn a_failed_source_read_is_not_retried_inside_the_retry_window() {
        let cache = GithubSourceCache::default();
        assert_eq!(cache.read_cached(), (None, true));
        cache.finish_refresh(Err(CloudRefusal::SignInRequired));
        assert_eq!(cache.read_cached(), (None, false));
    }
}
