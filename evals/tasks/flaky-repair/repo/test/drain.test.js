'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Queue } = require('../lib/queue');

// The seed sets the burst size, and larger bursts take longer to drain.
const seed = Number(process.env.TINYQUEUE_SEED ?? Math.floor(Math.random() * 1000));
const burst = 100 + (seed % 900);

test('drain returns the whole seeded burst in order', { timeout: 300 }, async () => {
  const q = new Queue();
  for (let i = 0; i < burst; i++) q.push(i);
  assert.deepEqual(await q.drain(), Array.from({ length: burst }, (_, i) => i));
});
