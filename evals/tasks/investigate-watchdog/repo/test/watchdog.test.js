'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { Watchdog } = require('../lib/watchdog');
const { Pool } = require('../lib/pool');

test('a stale worker gets a notice', () => {
  let now = 0;
  const watchdog = new Watchdog({ staleMs: 100, now: () => now });
  watchdog.beat('w1');
  now = 500;
  watchdog.sweep();
  assert.deepEqual(watchdog.drainNotices(), [{ workerId: 'w1', idleMs: 500 }]);
});

test('a pool hands out at most its size', () => {
  const pool = new Pool(1);
  assert.equal(pool.acquire('w1'), true);
  assert.equal(pool.acquire('w2'), false);
  assert.equal(pool.holds('w1'), true);
});
