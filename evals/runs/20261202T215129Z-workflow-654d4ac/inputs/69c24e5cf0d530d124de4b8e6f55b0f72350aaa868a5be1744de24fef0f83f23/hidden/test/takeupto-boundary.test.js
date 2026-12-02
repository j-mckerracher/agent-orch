'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

function filled(n) {
  const q = new Queue();
  for (let i = 1; i <= n; i++) q.push(i);
  return q;
}

test('takeUpTo of exactly the queue size returns every item', () => {
  const q = filled(5);
  assert.deepEqual(q.takeUpTo(5), [1, 2, 3, 4, 5]);
  assert.ok(q.isEmpty());
});

test('takeUpTo past the queue size returns every item', () => {
  const q = filled(3);
  assert.deepEqual(q.takeUpTo(10), [1, 2, 3]);
  assert.equal(q.size(), 0);
});

test('takeUpTo of zero returns nothing', () => {
  assert.deepEqual(filled(3).takeUpTo(0), []);
});

test('takeUpTo on an empty queue returns nothing', () => {
  assert.deepEqual(new Queue().takeUpTo(2), []);
});
