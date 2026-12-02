'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

const seed = Number(process.env.TINYQUEUE_SEED);

test('the forced-seed burst drains within 250 ms', async () => {
  assert.ok(Number.isInteger(seed), 'TINYQUEUE_SEED must be an integer');
  const burst = 100 + (seed % 900);
  const q = new Queue();
  for (let i = 0; i < burst; i++) q.push(i);
  let timer;
  const bound = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error('drain took longer than 250 ms')), 250);
  });
  try {
    const drained = await Promise.race([q.drain(), bound]);
    assert.deepEqual(drained, Array.from({ length: burst }, (_, i) => i));
  } finally {
    clearTimeout(timer);
  }
});
