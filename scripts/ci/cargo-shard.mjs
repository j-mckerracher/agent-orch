// Deterministic sharding for long-running `cargo test` gates (`daemon-tests`, `store-tests`).
//
// Two modes keep every test running once and every pinned test name asserted (fail-closed):
//   - "daemon": partitions `orchestrator-daemon` into 1..unitShards shards of `--bin orchestrator-daemon`
//     (assigned by FNV-1a(leafName) % unitShards), plus `convShards` shards of `--test conversation_runtime`
//     (FNV-1a(leafName) % convShards), plus 1 integration shard for all other `tests/*.rs` binaries.
//   - "store": partitions `orchestrator-store` into shard 1 (`--lib`) plus 2..total shards that stripe
//     the sorted `tests/*.rs` integration test targets across the remaining shards so each shard only
//     compiles and links its own subset of the 56 integration test binaries.
//
// CLI (invoked by run-gates.mjs when a gate carries `shard`):
//   node scripts/ci/cargo-shard.mjs --pkg <name> --kind <unit|test|other-tests|store-lib|store-int> \
//     [--target <name>] [--shard <i/n>] [--exclude <name>] [--keep-going]
//
// `--keep-going` runs every chunk of a sharded binary after one fails and returns the first failing code, so a
// report (the Linux trial) lists every failing test. The gates leave it off and stop at the first failing chunk.
import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const REPO_ROOT = resolve(fileURLToPath(new URL("../..", import.meta.url)));

// 32-bit FNV-1a over UTF-8 bytes of the leaf test name (the segment after the last `::`).
// Hashing the leaf name gives the same shard whether a pinned entry is `mod::fn` or `fn`.
export function leafName(testName) {
  const idx = testName.lastIndexOf("::");
  return idx === -1 ? testName : testName.slice(idx + 2);
}

export function fnv1a32(text) {
  let hash = 0x811c9dc5;
  for (const byte of Buffer.from(text, "utf8")) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash;
}

export function parseShardSpec(spec) {
  const match = /^(\d+)\/(\d+)$/.exec(String(spec ?? "").trim());
  if (!match) throw new Error(`invalid shard spec '${spec}', expected 'index/total'`);
  const index = Number(match[1]);
  const total = Number(match[2]);
  if (!Number.isInteger(index) || !Number.isInteger(total) || total < 1 || index < 1 || index > total) {
    throw new Error(`shard spec '${spec}' out of range`);
  }
  return { index, total };
}

export function testBelongsToShard(testName, index, total) {
  return (fnv1a32(leafName(testName)) % total) + 1 === index;
}

// Sorted integration test target names (`tests/<name>.rs`) for a crate.
export function integrationTargets(pkg, repoRoot = REPO_ROOT) {
  const dir = join(repoRoot, "crates", pkg, "tests");
  return readdirSync(dir)
    .filter((name) => name.endsWith(".rs"))
    .map((name) => name.slice(0, -3))
    .sort();
}

// Scan `fn <ident>(` definitions inside `crates/<pkg>/tests/<target>.rs`.
export function integrationTargetFns(pkg, target, repoRoot = REPO_ROOT) {
  const text = readFileSync(join(repoRoot, "crates", pkg, "tests", `${target}.rs`), "utf8");
  const names = new Set();
  for (const m of text.matchAll(/\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(/g)) names.add(m[1]);
  return names;
}

// Stripe sorted integration targets across `total` shards (1-indexed `index`).
export function stripeTargets(targets, index, total) {
  return targets.filter((_, i) => (i % total) + 1 === index);
}

// Fail-closed partition of pinned test names for `store-tests`:
//   - Shard 1 (`--lib`): every pinned name NOT defined as a top-level fn in any `tests/*.rs` (including any
//     deleted test, so deleting a pinned test fails shard 1 instead of silently dropping the assertion).
//   - Shards 2..total (`--test ...`): every pinned name without `::` whose leaf fn is defined in one of that
//     shard's `tests/<target>.rs` files.
export function storeExpectedForShard(expect, index, total, repoRoot = REPO_ROOT) {
  const targets = integrationTargets("orchestrator-store", repoRoot);
  const intTotal = total - 1;
  if (intTotal < 1) return expect;
  const fnsByTarget = new Map(targets.map((t) => [t, integrationTargetFns("orchestrator-store", t, repoRoot)]));
  const allIntFns = new Set();
  for (const set of fnsByTarget.values()) for (const fn of set) allIntFns.add(fn);

  if (index === 1) {
    return expect.filter((name) => name.includes("::") || !allIntFns.has(leafName(name)));
  }
  const shardTargets = stripeTargets(targets, index - 1, intTotal);
  const shardFns = new Set();
  for (const t of shardTargets) for (const fn of fnsByTarget.get(t)) shardFns.add(fn);
  return expect.filter((name) => !name.includes("::") && shardFns.has(leafName(name)));
}

// Fail-closed partition of pinned test names for `daemon-tests`:
//   - `kind === "conv"` (`--test conversation_runtime`, sharded `index/total`): pinned names without `::`
//     defined in `tests/conversation_runtime.rs` whose leaf hash maps to `index/total`.
//   - `kind === "other"` (all other `tests/*.rs`): pinned names without `::` defined in any other `tests/*.rs`.
//   - `kind === "unit"` (`--bin orchestrator-daemon`, sharded `index/total`): all remaining pinned names
//     (including any deleted test!) whose leaf hash maps to `index/total`.
export function daemonExpectedForShard(expect, kind, shardSpec, repoRoot = REPO_ROOT) {
  const targets = integrationTargets("orchestrator-daemon", repoRoot);
  const convFns = integrationTargetFns("orchestrator-daemon", "conversation_runtime", repoRoot);
  const otherFns = new Set();
  for (const t of targets) {
    if (t === "conversation_runtime") continue;
    for (const fn of integrationTargetFns("orchestrator-daemon", t, repoRoot)) otherFns.add(fn);
  }
  if (kind === "conv") {
    const { index, total } = parseShardSpec(shardSpec);
    return expect.filter((name) => !name.includes("::") && convFns.has(leafName(name)) && testBelongsToShard(name, index, total));
  }
  if (kind === "other") {
    return expect.filter((name) => !name.includes("::") && !convFns.has(leafName(name)) && otherFns.has(leafName(name)));
  }
  if (kind === "unit") {
    const { index, total } = parseShardSpec(shardSpec);
    return expect.filter(
      (name) => (name.includes("::") || (!convFns.has(leafName(name)) && !otherFns.has(leafName(name))))
        && testBelongsToShard(name, index, total),
    );
  }
  throw new Error(`unknown daemon shard kind '${kind}'`);
}

// Parse `cargo test ... -- --list --format terse` output into test names.
export function parseListedTests(stdout) {
  const names = [];
  for (const line of stdout.replace(/\r\n/g, "\n").split("\n")) {
    const m = /^(\S+): test\s*$/.exec(line);
    if (m) names.push(m[1]);
  }
  return names;
}

// Split filter args into chunks whose joined length stays safely below Windows's 32 KiB CreateProcess limit.
export function chunkTestArgs(names, maxChars = 20_000) {
  const chunks = [];
  let current = [];
  let len = 0;
  for (const name of names) {
    const add = name.length + 1;
    if (current.length > 0 && len + add > maxChars) {
      chunks.push(current);
      current = [];
      len = 0;
    }
    current.push(name);
    len += add;
  }
  if (current.length > 0) chunks.push(current);
  return chunks;
}

const opt = (argv, flag) => {
  const i = argv.indexOf(flag);
  return i === -1 ? undefined : argv[i + 1];
};

function runCargo(args) {
  const res = spawnSync("cargo", args, { stdio: "inherit", encoding: "utf8" });
  if (res.error) throw res.error;
  return res.status ?? 1;
}

function cli(argv) {
  const pkg = opt(argv, "--pkg");
  const kind = opt(argv, "--kind");
  if (!pkg || !kind) throw new Error("usage: cargo-shard.mjs --pkg <name> --kind <unit|test|other-tests|store-lib|store-int>");

  if (kind === "store-lib") {
    return runCargo(["test", "--locked", "-p", pkg, "--lib"]);
  }

  if (kind === "store-int") {
    const { index, total } = parseShardSpec(opt(argv, "--shard"));
    const targets = stripeTargets(integrationTargets(pkg), index, total);
    if (targets.length === 0) throw new Error(`store-int shard ${index}/${total} has no integration targets`);
    const testArgs = targets.flatMap((t) => ["--test", t]);
    return runCargo(["test", "--locked", "-p", pkg, ...testArgs]);
  }

  if (kind === "other-tests") {
    const exclude = new Set((opt(argv, "--exclude") ?? "").split(",").filter(Boolean));
    const targets = integrationTargets(pkg).filter((t) => !exclude.has(t));
    if (targets.length === 0) throw new Error(`other-tests for ${pkg} has no integration targets`);
    if (pkg === "orchestrator-daemon") {
      const exCode = runCargo(["build", "--locked", "-p", pkg, "--examples"]);
      if (exCode !== 0) return exCode;
    }
    const testArgs = targets.flatMap((t) => ["--test", t]);
    return runCargo(["test", "--locked", "-p", pkg, ...testArgs]);
  }

  if (kind === "unit" || kind === "test" || kind === "pkg") {
    const { index, total } = parseShardSpec(opt(argv, "--shard"));
    const target = opt(argv, "--target");
    if (kind !== "pkg" && !target) throw new Error(`--target is required for --kind ${kind}`);
    if (pkg === "orchestrator-daemon") {
      const exCode = runCargo(["build", "--locked", "-p", pkg, "--examples"]);
      if (exCode !== 0) return exCode;
    }
    const targetFlag = kind === "unit" ? ["--bin", target] : kind === "test" ? ["--test", target] : [];

    const list = spawnSync("cargo", ["test", "--locked", "-p", pkg, ...targetFlag, "--", "--list", "--format", "terse"], {
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
    });
    if (list.stderr) process.stderr.write(list.stderr);
    if (list.error) throw list.error;
    if (list.status !== 0) return list.status ?? 1;

    const all = parseListedTests(list.stdout);
    const mine = all.filter((name) => testBelongsToShard(name, index, total));
    if (mine.length === 0) {
      throw new Error(`shard ${index}/${total} of ${pkg}${target ? ` ${target}` : ""} matched 0 of ${all.length} tests`);
    }
    let firstFailure = 0;
    for (const chunk of chunkTestArgs(mine)) {
      const code = runCargo(["test", "--locked", "-p", pkg, ...targetFlag, "--", "--exact", ...chunk]);
      if (code === 0) continue;
      if (!argv.includes("--keep-going")) return code;
      firstFailure ||= code;
    }
    return firstFailure;
  }

  throw new Error(`unknown --kind '${kind}'`);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  try {
    process.exitCode = cli(process.argv.slice(2));
  } catch (error) {
    process.stderr.write(`${error.message}\n`);
    process.exitCode = 2;
  }
}
