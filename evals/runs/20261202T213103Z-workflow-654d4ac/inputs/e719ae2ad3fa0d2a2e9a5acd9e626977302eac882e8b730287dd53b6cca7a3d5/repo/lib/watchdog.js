'use strict';

// Tracks worker heartbeats. A heartbeat older than staleMs is queued as a notice.
class Watchdog {
  constructor({ staleMs, now = () => Date.now() }) {
    this.staleMs = staleMs;
    this.now = now;
    this.beats = new Map();
    this.notices = [];
  }

  beat(workerId) {
    this.beats.set(workerId, this.now());
  }

  sweep() {
    const t = this.now();
    for (const [workerId, last] of this.beats) {
      if (t - last > this.staleMs) {
        this.notices.push({ workerId, idleMs: t - last });
      }
    }
  }

  drainNotices() {
    return this.notices.splice(0);
  }
}

module.exports = { Watchdog };
