//! Operator steering of running agent sessions (DPES-1095).
//!
//! A running session has at most one steer writer: the IPC connection that holds its claim.
//! Every other connection observes the session and cannot steer it. The executor opens a
//! route when a session's agent starts and removes it when the monitor that owns the agent
//! handle returns, so a claim never outlives its session. Only that monitor touches the
//! handle, so the agent receives operator messages from one writer, in order.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use orchestrator_agents::SteerDisposition;

use crate::executor::log_safe;

/// Longest steer message accepted, in bytes. Bounds the line the adapter writes to the agent.
pub(crate) const MAX_STEER_BYTES: usize = 8192;

/// How long the monitor waits for an agent's answer before it reports delivery unknown.
pub(crate) const STEER_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a steer request waits for its monitor. Longer than [`STEER_ANSWER_TIMEOUT`], so
/// the monitor's answer decides the outcome. Shorter than the desktop's request timeout.
pub(crate) const STEER_REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// Longest agent refusal reason passed to the caller, in characters.
const MAX_REASON_CHARS: usize = 200;

/// The refusal for a steer sent while another still waits for the monitor.
pub(crate) const STEER_PENDING: &str = "a steer is already pending";

/// What the monitor learned about one steer.
pub(crate) enum SteerAnswer {
    /// The agent acknowledged the message with this disposition.
    Delivered(SteerDisposition),
    /// The agent refused the message, so it was not delivered. The reason is already bounded.
    Refused(String),
    /// The agent takes no operator input, so the message was not sent.
    Unsupported,
    /// The route closed before the monitor took the message, so it was not sent.
    Undelivered,
    /// No usable acknowledgement arrived. The agent may or may not have the message.
    Unconfirmed,
}

/// One operator message on its way to the monitor that owns the agent handle.
pub(crate) struct SteerRequest {
    pub(crate) message: String,
    pub(crate) reply: Sender<SteerAnswer>,
    /// Runs on the monitor after delivery and before the requester is answered.
    pub(crate) on_delivered: Option<Box<dyn FnOnce() -> bool + Send>>,
}

/// Why a steer or claim was refused, or what became of a steer that was sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SteerError {
    /// No agent is running for the session.
    NotRunning,
    /// The session's harness takes no operator input. Carries the harness name.
    NotAccepted(String),
    /// The connection does not hold the session's writer claim.
    NotWriter,
    /// The agent refused the message, so it was not delivered. Carries the bounded reason.
    Refused(String),
    /// The harness takes no operator input here, so the message was not sent.
    Unsupported,
    /// The route closed before its monitor took the message, so it was not sent.
    Undelivered,
    /// The steer asks for a launch other than the one the route records, so it was not sent.
    Mismatch,
    /// The agent gave no usable answer, so delivery is unknown.
    Unconfirmed,
}

struct Route {
    /// The connection holding the writer claim, if any.
    writer: Option<u64>,
    /// The harness name, so a refusal can say which harness the session runs.
    agent: String,
    /// Whether the harness takes operator input at all.
    accepts: bool,
    /// The launch the session's agent runs under, when the caller records one.
    launch: Option<String>,
    requests: SyncSender<SteerRequest>,
}

/// Steer routes and writer claims of the running sessions, keyed by session id. The API
/// takes claims and sends steers; each session's monitor answers them.
#[derive(Default)]
pub(crate) struct SteerRoutes {
    routes: Mutex<HashMap<String, Route>>,
}

impl SteerRoutes {
    /// Opens the route of a session whose agent just started. The receiver belongs to that
    /// session's monitor, which must answer every request it takes. The route holds one waiting
    /// steer at most, so the monitor never works through a backlog.
    pub(crate) fn register(
        &self,
        session_id: &str,
        agent: &str,
        accepts: bool,
    ) -> Receiver<SteerRequest> {
        self.insert(session_id, agent, accepts, None)
    }

    /// As [`SteerRoutes::register`], for a session whose agent runs under `launch`. A steer that
    /// asks for another launch is refused, so it never reaches a process launched differently.
    pub(crate) fn register_launch(
        &self,
        session_id: &str,
        agent: &str,
        accepts: bool,
        launch: String,
    ) -> Receiver<SteerRequest> {
        self.insert(session_id, agent, accepts, Some(launch))
    }

    fn insert(
        &self,
        session_id: &str,
        agent: &str,
        accepts: bool,
        launch: Option<String>,
    ) -> Receiver<SteerRequest> {
        let (requests, inbox) = mpsc::sync_channel(1);
        lock(&self.routes).insert(
            session_id.to_owned(),
            Route {
                writer: None,
                agent: agent.to_owned(),
                accepts,
                launch,
                requests,
            },
        );
        inbox
    }

    /// Closes the route when the monitor returns. The claim goes with it.
    pub(crate) fn forget(&self, session_id: &str) {
        lock(&self.routes).remove(session_id);
    }

    /// Closes the route of a session whose monitor is returning, and answers every request still
    /// queued as undelivered. Its requester then takes the follow-up path instead of reporting a
    /// delivery nobody can confirm. No request can queue after the route is removed, so none is missed.
    pub(crate) fn close(&self, session_id: &str, inbox: &Receiver<SteerRequest>) {
        self.forget(session_id);
        for request in inbox.try_iter() {
            let _ = request.reply.send(SteerAnswer::Undelivered);
        }
    }

    /// Claims the writer for `connection` unless another connection holds it. Returns whether
    /// `connection` is the writer afterwards. A claim held elsewhere is not an error.
    pub(crate) fn attach(&self, session_id: &str, connection: u64) -> Result<bool, SteerError> {
        let mut routes = lock(&self.routes);
        let route = routes.get_mut(session_id).ok_or(SteerError::NotRunning)?;
        if !route.accepts {
            return Err(SteerError::NotAccepted(route.agent.clone()));
        }
        Ok(*route.writer.get_or_insert(connection) == connection)
    }

    /// Releases the claim if `connection` holds it, and reports whether it did. Any other caller
    /// changes nothing.
    pub(crate) fn detach(&self, session_id: &str, connection: u64) -> bool {
        let mut routes = lock(&self.routes);
        match routes.get_mut(session_id) {
            Some(route) if route.writer == Some(connection) => {
                route.writer = None;
                true
            }
            _ => false,
        }
    }

    /// Drops every claim `connection` holds, when that connection closes.
    pub(crate) fn release_connection(&self, connection: u64) {
        for route in lock(&self.routes).values_mut() {
            if route.writer == Some(connection) {
                route.writer = None;
            }
        }
    }

    /// Sends `message` to the session's agent on behalf of the writer `connection`, then waits
    /// up to `wait` for the monitor's answer.
    pub(crate) fn steer(
        &self,
        session_id: &str,
        connection: u64,
        message: String,
        wait: Duration,
    ) -> Result<SteerDisposition, SteerError> {
        self.steer_with(session_id, connection, message, wait, None, None)
    }

    /// As [`SteerRoutes::steer`]. `launch`, when given, must match the launch the route records,
    /// and `on_delivered` runs on the monitor after delivery and before the requester is answered.
    pub(crate) fn steer_with(
        &self,
        session_id: &str,
        connection: u64,
        message: String,
        wait: Duration,
        launch: Option<&str>,
        on_delivered: Option<Box<dyn FnOnce() -> bool + Send>>,
    ) -> Result<SteerDisposition, SteerError> {
        let answer = self.enqueue(session_id, connection, message, launch, on_delivered)?;
        await_answer(&answer, wait)
    }

    /// Queues a steer for the session's monitor and returns the receiver of its answer. The
    /// request is queued under the routes lock, so a route that closes next finds it in the inbox.
    pub(crate) fn enqueue(
        &self,
        session_id: &str,
        connection: u64,
        message: String,
        launch: Option<&str>,
        on_delivered: Option<Box<dyn FnOnce() -> bool + Send>>,
    ) -> Result<Receiver<SteerAnswer>, SteerError> {
        let (reply, answer) = mpsc::channel();
        let routes = lock(&self.routes);
        let route = routes.get(session_id).ok_or(SteerError::NotRunning)?;
        if !route.accepts {
            return Err(SteerError::NotAccepted(route.agent.clone()));
        }
        if route.writer != Some(connection) {
            return Err(SteerError::NotWriter);
        }
        if let (Some(recorded), Some(requested)) = (route.launch.as_deref(), launch) {
            if recorded != requested {
                return Err(SteerError::Mismatch);
            }
        }
        route
            .requests
            .try_send(SteerRequest {
                message,
                reply,
                on_delivered,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => SteerError::Refused(STEER_PENDING.to_owned()),
                TrySendError::Disconnected(_) => SteerError::NotRunning,
            })?;
        Ok(answer)
    }
}

/// Waits up to `wait` for the monitor's answer to a queued steer.
pub(crate) fn await_answer(
    answer: &Receiver<SteerAnswer>,
    wait: Duration,
) -> Result<SteerDisposition, SteerError> {
    match answer.recv_timeout(wait) {
        Ok(SteerAnswer::Delivered(disposition)) => Ok(disposition),
        Ok(SteerAnswer::Refused(reason)) => Err(SteerError::Refused(reason)),
        Ok(SteerAnswer::Unsupported) => Err(SteerError::Unsupported),
        Ok(SteerAnswer::Undelivered) => Err(SteerError::Undelivered),
        // A monitor that drops a request without answering it leaves delivery unknown.
        Ok(SteerAnswer::Unconfirmed)
        | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
            Err(SteerError::Unconfirmed)
        }
    }
}

/// The text a caller may read from an agent's refusal: control characters become `?`, and the
/// result is cut to [`MAX_REASON_CHARS`] characters.
pub(crate) fn bounded_reason(text: &str) -> String {
    log_safe(text).chars().take(MAX_REASON_CHARS).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    const UNANSWERED: Duration = Duration::from_millis(20);
    const ANSWERED: Duration = Duration::from_secs(5);

    #[test]
    fn one_connection_holds_the_writer_claim_and_others_observe() {
        let routes = SteerRoutes::default();
        let _inbox = routes.register("s1", "pi", true);
        assert_eq!(routes.attach("s1", 1), Ok(true));
        assert_eq!(routes.attach("s1", 2), Ok(false));
        assert_eq!(routes.attach("s1", 1), Ok(true));
        routes.detach("s1", 2);
        assert_eq!(
            routes.attach("s1", 2),
            Ok(false),
            "a non-holder cannot release the claim"
        );
        routes.detach("s1", 1);
        assert_eq!(routes.attach("s1", 2), Ok(true));
    }

    #[test]
    fn steer_needs_the_claim_and_reaches_the_monitor() {
        let routes = SteerRoutes::default();
        let inbox = routes.register("s1", "pi", true);
        routes.attach("s1", 1).unwrap();
        assert_eq!(
            routes.steer("s1", 2, "change course".to_owned(), ANSWERED),
            Err(SteerError::NotWriter)
        );
        assert!(
            inbox.try_recv().is_err(),
            "a refused steer never reaches the monitor"
        );
        let monitor = thread::spawn(move || {
            let request = inbox.recv().unwrap();
            assert_eq!(request.message, "change course");
            request
                .reply
                .send(SteerAnswer::Delivered(SteerDisposition::Queued))
                .unwrap();
        });
        assert_eq!(
            routes.steer("s1", 1, "change course".to_owned(), ANSWERED),
            Ok(SteerDisposition::Queued)
        );
        monitor.join().unwrap();
    }

    #[test]
    fn a_steer_is_refused_while_another_waits_for_the_monitor() {
        let routes = SteerRoutes::default();
        let inbox = routes.register("s1", "pi", true);
        routes.attach("s1", 1).unwrap();
        assert_eq!(
            routes.steer("s1", 1, "first".to_owned(), UNANSWERED),
            Err(SteerError::Unconfirmed),
            "the first steer waits for a monitor that has not taken it"
        );
        assert_eq!(
            routes.steer("s1", 1, "second".to_owned(), ANSWERED),
            Err(SteerError::Refused("a steer is already pending".to_owned()))
        );
        assert_eq!(inbox.try_recv().unwrap().message, "first");
        assert!(
            inbox.try_recv().is_err(),
            "the refused steer never reaches the monitor"
        );
        let monitor = thread::spawn(move || {
            inbox
                .recv()
                .unwrap()
                .reply
                .send(SteerAnswer::Delivered(SteerDisposition::Handled))
                .unwrap();
        });
        assert_eq!(
            routes.steer("s1", 1, "third".to_owned(), ANSWERED),
            Ok(SteerDisposition::Handled),
            "a taken steer frees the slot"
        );
        monitor.join().unwrap();
    }

    #[test]
    fn an_agent_refusal_and_silence_are_reported_apart() {
        let routes = SteerRoutes::default();
        let refusing = routes.register("refusing", "pi", true);
        let silent = routes.register("silent", "pi", true);
        routes.attach("refusing", 1).unwrap();
        routes.attach("silent", 1).unwrap();
        let monitor = thread::spawn(move || {
            refusing
                .recv()
                .unwrap()
                .reply
                .send(SteerAnswer::Refused("no open turn".to_owned()))
                .unwrap();
        });
        assert_eq!(
            routes.steer("refusing", 1, "x".to_owned(), ANSWERED),
            Err(SteerError::Refused("no open turn".to_owned()))
        );
        monitor.join().unwrap();
        // The monitor keeps its receiver open and never answers.
        assert_eq!(
            routes.steer("silent", 1, "x".to_owned(), UNANSWERED),
            Err(SteerError::Unconfirmed)
        );
        drop(silent);
    }

    #[test]
    fn a_request_the_monitor_drops_unanswered_is_unconfirmed() {
        let routes = SteerRoutes::default();
        let inbox = routes.register("s1", "pi", true);
        routes.attach("s1", 1).unwrap();
        let monitor = thread::spawn(move || drop(inbox.recv().unwrap()));
        assert_eq!(
            routes.steer("s1", 1, "x".to_owned(), ANSWERED),
            Err(SteerError::Unconfirmed)
        );
        monitor.join().unwrap();
    }

    #[test]
    fn an_unaccepted_harness_is_refused_by_name() {
        let routes = SteerRoutes::default();
        let _inbox = routes.register("codex", "codex", false);
        assert_eq!(
            routes.attach("codex", 1),
            Err(SteerError::NotAccepted("codex".to_owned()))
        );
        assert_eq!(
            routes.steer("codex", 1, "x".to_owned(), UNANSWERED),
            Err(SteerError::NotAccepted("codex".to_owned()))
        );
    }

    #[test]
    fn unknown_or_finished_sessions_are_not_running() {
        let routes = SteerRoutes::default();
        assert_eq!(routes.attach("nope", 1), Err(SteerError::NotRunning));
        assert_eq!(
            routes.steer("nope", 1, "x".to_owned(), UNANSWERED),
            Err(SteerError::NotRunning)
        );
        let inbox = routes.register("done", "pi", true);
        routes.attach("done", 1).unwrap();
        drop(inbox);
        assert_eq!(
            routes.steer("done", 1, "x".to_owned(), UNANSWERED),
            Err(SteerError::NotRunning)
        );
    }

    #[test]
    fn forgetting_a_session_or_closing_a_connection_releases_claims() {
        let routes = SteerRoutes::default();
        let _first = routes.register("s1", "pi", true);
        let _second = routes.register("s2", "pi", true);
        routes.attach("s1", 1).unwrap();
        routes.attach("s2", 1).unwrap();
        routes.release_connection(1);
        assert_eq!(routes.attach("s1", 2), Ok(true));
        assert_eq!(routes.attach("s2", 2), Ok(true));
        routes.forget("s1");
        assert_eq!(routes.attach("s1", 2), Err(SteerError::NotRunning));
    }

    #[test]
    fn an_agent_reason_is_bounded_for_the_caller() {
        assert_eq!(bounded_reason("no open\nturn"), "no open?turn");
        assert_eq!(
            bounded_reason(&"x".repeat(500)).chars().count(),
            MAX_REASON_CHARS
        );
    }
    #[test]
    fn a_steer_queued_when_its_route_closes_is_reported_undelivered() {
        let routes = SteerRoutes::default();
        let inbox = routes.register("s1", "omp", true);
        routes.attach("s1", 1).unwrap();
        let answer = routes
            .enqueue("s1", 1, "change course".to_owned(), None, None)
            .unwrap();
        routes.close("s1", &inbox);
        assert_eq!(await_answer(&answer, ANSWERED), Err(SteerError::Undelivered));
        assert_eq!(routes.attach("s1", 2), Err(SteerError::NotRunning));
    }

    #[test]
    fn a_steer_for_another_launch_is_refused_before_it_is_queued() {
        let routes = SteerRoutes::default();
        let inbox = routes.register_launch("s1", "omp", true, "full".to_owned());
        routes.attach("s1", 1).unwrap();
        assert_eq!(
            routes
                .enqueue("s1", 1, "x".to_owned(), Some("restricted"), None)
                .map(drop),
            Err(SteerError::Mismatch)
        );
        assert!(inbox.try_recv().is_err());
        assert!(routes
            .enqueue("s1", 1, "x".to_owned(), Some("full"), None)
            .is_ok());
    }

}
