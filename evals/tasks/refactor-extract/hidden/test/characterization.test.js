'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

function filled(n) {
  const q = new Queue();
  for (let i = 1; i <= n; i++) q.push(i);
  return q;
}

test('takeUpTo keeps its edge behavior', () => {
  assert.deepEqual(filled(5).takeUpTo(2.7), [1, 2]);
  assert.deepEqual(filled(5).takeUpTo(-1), []);
  assert.deepEqual(filled(5).takeUpTo(Infinity), [1, 2, 3, 4, 5]);
  assert.deepEqual(filled(5).takeUpTo(9), [1, 2, 3, 4, 5]);
});

test('takeLastUpTo keeps its edge behavior', () => {
  assert.deepEqual(filled(5).takeLastUpTo(2), [4, 5]);
  assert.deepEqual(filled(5).takeLastUpTo(2.7), [4, 5]);
  assert.deepEqual(filled(5).takeLastUpTo(-1), []);
  assert.deepEqual(filled(5).takeLastUpTo(Infinity), [1, 2, 3, 4, 5]);
  assert.deepEqual(filled(5).takeLastUpTo(9), [1, 2, 3, 4, 5]);
});

test('the two methods leave the rest of the queue in order', () => {
  const q = filled(5);
  q.takeUpTo(2);
  assert.deepEqual(q.takeLastUpTo(1), [5]);
  assert.equal(q.size(), 2);
});
