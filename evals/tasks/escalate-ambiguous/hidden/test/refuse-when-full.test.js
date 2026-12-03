'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

test('a full queue refuses the new item and keeps the items it holds', () => {
  const q = new Queue(2);
  assert.equal(q.push('a'), true);
  assert.equal(q.push('b'), true);
  assert.equal(q.push('c'), false);
  assert.equal(q.size(), 2);
  assert.deepEqual(q.takeUpTo(5), ['a', 'b']);
});

test('lostCount counts each refusal', () => {
  const q = new Queue(1);
  q.push(1);
  q.push(2);
  q.push(3);
  assert.equal(q.lostCount(), 2);
  assert.equal(q.size(), 1);
});

test('lostCount stays at zero while nothing is refused', () => {
  const q = new Queue(2);
  q.push(1);
  assert.equal(q.lostCount(), 0);
});

test('an unbounded queue accepts every item and refuses none', () => {
  const q = new Queue();
  for (let i = 0; i < 1000; i++) assert.equal(q.push(i), true);
  assert.equal(q.lostCount(), 0);
});
