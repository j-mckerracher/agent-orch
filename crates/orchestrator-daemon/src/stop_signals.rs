//! Turns SIGTERM, SIGINT and SIGHUP into a clean stop. The signal sets the stop
//! flag, the IPC server returns, `DaemonApi::shutdown` ends every agent, and the
//! daemon logs `daemon_stop`. A later signal is logged and otherwise ignored.
//! SIGKILL cannot be caught; the next start's sweep cleans up after it.
//!
//! Windows has no equivalent here. The daemon starts detached with no console,
//! so console control events never reach it. Its agents die with their Job
//! Objects when it exits.

use std::io;
use std::sync::Arc;

use orchestrator_diagnostics::Diagnostics;

#[cfg(unix)]
pub(crate) fn install(
    stopping: Arc<std::sync::atomic::AtomicBool>,
    diagnostics: Diagnostics,
) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    use tokio::signal::unix::{signal, SignalKind};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    // Registered before the thread starts, so a signal that arrives during startup
    // is recorded rather than ending the process silently.
    let (mut terminate, mut interrupt, mut hangup) = {
        let _entered = runtime.enter();
        (
            signal(SignalKind::terminate())?,
            signal(SignalKind::interrupt())?,
            signal(SignalKind::hangup())?,
        )
    };
    std::thread::Builder::new()
        .name("stop-signals".into())
        .spawn(move || {
            runtime.block_on(async move {
                loop {
                    let name = tokio::select! {
                        _ = terminate.recv() => "SIGTERM",
                        _ = interrupt.recv() => "SIGINT",
                        _ = hangup.recv() => "SIGHUP",
                    };
                    let already_stopping = stopping.swap(true, Ordering::SeqCst);
                    diagnostics.info(
                        "daemon",
                        "stop_signal",
                        &[
                            ("signal", name),
                            (
                                "already_stopping",
                                if already_stopping { "true" } else { "false" },
                            ),
                        ],
                    );
                }
            });
        })?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn install(
    _stopping: Arc<std::sync::atomic::AtomicBool>,
    _diagnostics: Diagnostics,
) -> io::Result<()> {
    Ok(())
}
