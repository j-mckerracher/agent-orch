'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

test('shift returns items oldest first', () => {
  const q = new Queue();
  q.push('a');
  q.push('b');
  assert.equal(q.shift(), 'a');
  assert.equal(q.peek(), 'b');
  assert.equal(q.size(), 1);
});

test('push refuses items past capacity', () => {
  const q = new Queue(2);
  assert.equal(q.push(1), true);
  assert.equal(q.push(2), true);
  assert.equal(q.push(3), false);
  assert.equal(q.isFull(), true);
});

test('takeUpTo removes the oldest items', () => {
  const q = new Queue();
  for (const n of [1, 2, 3, 4, 5]) q.push(n);
  assert.deepEqual(q.takeUpTo(2), [1, 2]);
  assert.equal(q.size(), 3);
});

test('drain empties the queue oldest first', async () => {
  const q = new Queue();
  for (const n of [1, 2, 3]) q.push(n);
  assert.deepEqual(await q.drain(), [1, 2, 3]);
  assert.ok(q.isEmpty());
});
