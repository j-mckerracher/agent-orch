'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

test('a growable queue keeps accepting items past capacity', () => {
  const q = new Queue(2, { growable: true });
  for (const n of [1, 2, 3, 4]) assert.equal(q.push(n), true);
  assert.equal(q.size(), 4);
  assert.deepEqual(q.takeUpTo(10), [1, 2, 3, 4]);
});
