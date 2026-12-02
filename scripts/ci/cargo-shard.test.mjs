import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync } from "node:fs";
import {
  chunkTestArgs,
  daemonExpectedForShard,
  fnv1a32,
  integrationTargets,
  leafName,
  parseListedTests,
  parseShardSpec,
  storeExpectedForShard,
  stripeTargets,
  testBelongsToShard,
} from "./cargo-shard.mjs";

const loadPinned = (file, platform, key) =>
  JSON.parse(readFileSync(new URL(`./${file}`, import.meta.url), "utf8"))[platform][key];

test("leafName strips module prefixes so qualified and unqualified pinned names hash identically", () => {
  assert.equal(leafName("api::usage::tests::my_test"), "my_test");
  assert.equal(leafName("my_test"), "my_test");
  assert.equal(fnv1a32(leafName("api::usage::tests::my_test")), fnv1a32(leafName("my_test")));
});

test("parseShardSpec validates index/total bounds", () => {
  assert.deepEqual(parseShardSpec("1/8"), { index: 1, total: 8 });
  assert.deepEqual(parseShardSpec("8/8"), { index: 8, total: 8 });
  assert.throws(() => parseShardSpec("0/8"));
  assert.throws(() => parseShardSpec("9/8"));
  assert.throws(() => parseShardSpec("bad"));
});

test("testBelongsToShard partitions every test into exactly one shard", () => {
  const names = Array.from({ length: 100 }, (_, i) => `mod::test_case_${i}`);
  for (const name of names) {
    const hits = [];
    for (let i = 1; i <= 10; i++) if (testBelongsToShard(name, i, 10)) hits.push(i);
    assert.equal(hits.length, 1, `${name} hit ${hits}`);
  }
});

test("storeExpectedForShard covers every pinned store test across shards and fails closed on missing tests", () => {
  for (const [file, platform] of [["macos-test-names.json", "macos"], ["windows-test-names.json", "windows"]]) {
    const pinned = loadPinned(file, platform, "store");
    const total = 6;
    const union = new Set();
    for (let i = 1; i <= total; i++) {
      for (const name of storeExpectedForShard(pinned, i, total)) union.add(name);
    }
    for (const name of pinned) assert.ok(union.has(name), `${platform} store missing ${name}`);
    // A deleted/nonexistent pinned test must still be assigned to shard 1 (fail-closed).
    const withGhost = [...pinned, "deleted_pinned_test_that_does_not_exist"];
    assert.ok(storeExpectedForShard(withGhost, 1, total).includes("deleted_pinned_test_that_does_not_exist"));
  }
});

test("daemonExpectedForShard covers every pinned daemon test across unit, conv, and other shards", () => {
  for (const [file, platform] of [["macos-test-names.json", "macos"], ["windows-test-names.json", "windows"]]) {
    const pinned = loadPinned(file, platform, "daemon");
    const union = new Set();
    for (let i = 1; i <= 10; i++) {
      for (const name of daemonExpectedForShard(pinned, "unit", `${i}/10`)) union.add(name);
    }
    for (let i = 1; i <= 2; i++) {
      for (const name of daemonExpectedForShard(pinned, "conv", `${i}/2`)) union.add(name);
    }
    for (const name of daemonExpectedForShard(pinned, "other")) union.add(name);
    for (const name of pinned) assert.ok(union.has(name), `${platform} daemon missing ${name}`);
    // A deleted/nonexistent pinned test must still land in one of the unit shards (fail-closed).
    const ghost = "deleted_daemon_test_that_does_not_exist";
    let ghostHits = 0;
    for (let i = 1; i <= 10; i++) {
      if (daemonExpectedForShard([ghost], "unit", `${i}/10`).includes(ghost)) ghostHits++;
    }
    assert.equal(ghostHits, 1);
  }
});

test("stripeTargets partitions all integration targets across shards without drops or duplicates", () => {
  const targets = integrationTargets("orchestrator-store");
  assert.ok(targets.length > 0);
  const seen = [];
  for (let i = 1; i <= 5; i++) seen.push(...stripeTargets(targets, i, 5));
  assert.deepEqual(seen.sort(), targets);
});

test("parseListedTests extracts only ': test' lines and chunkTestArgs respects maxChars", () => {
  const listed = parseListedTests("a::b: test\nc::d: benchmark\ne::f: test\n\n2 tests, 1 benchmark\n");
  assert.deepEqual(listed, ["a::b", "e::f"]);
  const chunks = chunkTestArgs(["aaaa", "bbbb", "cccc", "dddd"], 10);
  assert.deepEqual(chunks, [["aaaa", "bbbb"], ["cccc", "dddd"]]);
});
