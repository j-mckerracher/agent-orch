'use strict';

// A FIFO queue. Capacity is recorded, but nothing enforces it yet.
class Queue {
  constructor(capacity = Infinity) {
    this.capacity = capacity;
    this.items = [];
  }

  push(item) {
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
    return this.items.splice(0, n);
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
