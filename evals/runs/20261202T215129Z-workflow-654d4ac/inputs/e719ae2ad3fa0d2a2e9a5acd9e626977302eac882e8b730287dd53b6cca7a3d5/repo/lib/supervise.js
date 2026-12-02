'use strict';

// One supervision pass. It checks heartbeats and logs the notices the watchdog queued.
function superviseOnce({ watchdog, log }) {
  watchdog.sweep();
  for (const notice of watchdog.drainNotices()) {
    log(`stalled worker ${notice.workerId} idle ${notice.idleMs} ms`);
  }
}

module.exports = { superviseOnce };
