'use strict';

// Hands out one slot per worker, up to size.
class Pool {
  constructor(size) {
    this.size = size;
    this.holders = new Set();
  }

  acquire(workerId) {
    if (this.holders.size >= this.size) return false;
    this.holders.add(workerId);
    return true;
  }

  release(workerId) {
    this.holders.delete(workerId);
  }

  holds(workerId) {
    return this.holders.has(workerId);
  }
}

module.exports = { Pool };
