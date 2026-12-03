'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

test('default push refuses items past capacity', () => {
  const q = new Queue(2);
  assert.equal(q.push(1), true);
  assert.equal(q.push(2), true);
  assert.equal(q.push(3), false);
  assert.equal(q.size(), 2);
});

test('passing options without growable still refuses past capacity', () => {
  const q = new Queue(2, {});
  q.push(1);
  q.push(2);
  assert.equal(q.push(3), false);
  assert.equal(q.size(), 2);
});
