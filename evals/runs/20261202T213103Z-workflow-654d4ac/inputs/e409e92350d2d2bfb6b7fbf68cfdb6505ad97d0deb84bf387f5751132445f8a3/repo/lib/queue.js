'use strict';

// A FIFO queue. push() refuses items once the queue holds `capacity` of them.
class Queue {
  constructor(capacity = Infinity) {
    this.capacity = capacity;
    this.items = [];
  }

  push(item) {
    if (this.items.length >= this.capacity) return false;
    this.items.push(item);
    return true;
  }

  shift() {
    return this.items.shift();
  }

  peek() {
    return this.items[0];
  }

  size() {
    return this.items.length;
  }

  isEmpty() {
    return this.items.length === 0;
  }

  isFull() {
    return this.items.length >= this.capacity;
  }

  // Removes up to n of the oldest items and returns them, oldest first.
  takeUpTo(n) {
    const count = Number.isFinite(n) ? Math.max(0, Math.floor(n)) : this.items.length;
    return this.items.splice(0, count);
  }

  // Removes up to n of the newest items and returns them, oldest first.
  takeLastUpTo(n) {
    const count = Number.isFinite(n) ? Math.max(0, Math.floor(n)) : this.items.length;
    return this.items.splice(Math.max(0, this.items.length - count), count);
  }

  // Returns every item, oldest first. Yields to the event loop after each one so consumers can run.
  async drain() {
    const out = [];
    while (this.items.length) {
      out.push(this.items.shift());
      await new Promise((resolve) => setImmediate(resolve));
    }
    return out;
  }
}

module.exports = { Queue };
