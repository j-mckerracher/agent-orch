/**
 * Node e2e harness: spawns the REAL M5-02 daemon and implements the host side
 * of `DaemonConnector` (read token, framed handshake) over a Unix socket.
 *
 * Unix only. The Windows named pipe (M5-01b) and the Tauri host are NOT
 * exercised here; they need native Windows proof.
 */
import { spawn, execFileSync, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { DaemonError } from "../src/daemon/errors";
import type { DaemonConnector, OpenedChannel, RpcChannel } from "../src/daemon/session";
import type { Capability, Welcome } from "../src/daemon/types";

const VERSION = 1;

/**
 * The approver secret of the daemon last started on each data directory, as the desktop host holds it
 * (DPES-1105). A restart replaces it, so a connector reads it again on every open. Memory only.
 */
const approverSecrets = new Map<string, string>();

export function daemonBinary(): string {
  const path = process.env.ORCH_DAEMON_BIN;
  if (!path) throw new Error("set ORCH_DAEMON_BIN to the orchestrator-daemon binary");
  return path;
}

/** Unix socket paths are limited to ~104 bytes, so work dirs live under a short home path. */
export function workRoot(): string {
  const root = process.env.E2E_WORK_DIR ?? join(homedir(), ".m5-03-e2e");
  mkdirSync(root, { recursive: true });
  return root;
}

function frame(message: unknown): Buffer {
  const body = Buffer.from(JSON.stringify(message), "utf8");
  const header = Buffer.alloc(6);
  header.writeUInt16BE(VERSION, 0);
  header.writeUInt32BE(body.length, 2);
  return Buffer.concat([header, body]);
}

export class SocketChannel implements RpcChannel {
  private buffer = Buffer.alloc(0);
  private messageListeners: Array<(message: unknown) => void> = [];
  private closeListeners: Array<(reason: DaemonError | null) => void> = [];
  private closed = false;

  constructor(private readonly socket: net.Socket) {
    socket.on("data", (chunk: Buffer) => this.onData(chunk));
    socket.on("close", () => this.finish(null));
    socket.on("error", () => this.finish(new DaemonError("disconnected", "socket error")));
  }

  private onData(chunk: Buffer): void {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    while (this.buffer.length >= 6) {
      const length = this.buffer.readUInt32BE(2);
      if (this.buffer.length < 6 + length) return;
      const body = this.buffer.subarray(6, 6 + length);
      this.buffer = this.buffer.subarray(6 + length);
      let message: unknown;
      try {
        message = JSON.parse(body.toString("utf8"));
      } catch {
        this.socket.destroy();
        return;
      }
      for (const listener of this.messageListeners) listener(message);
    }
  }

  private finish(reason: DaemonError | null): void {
    if (this.closed) return;
    this.closed = true;
    for (const listener of this.closeListeners) listener(reason);
  }

  send(message: unknown): void {
    if (this.closed) throw new DaemonError("disconnected", "channel closed");
    this.socket.write(frame(message));
  }

  onMessage(listener: (message: unknown) => void): void {
    this.messageListeners.push(listener);
  }

  onClose(listener: (reason: DaemonError | null) => void): void {
    this.closeListeners.push(listener);
  }

  close(): void {
    this.socket.destroy();
    this.finish(null);
  }

  /** Test hook: drop the connection as a crash would. */
  sever(): void {
    this.socket.destroy();
  }
}

export class NodeConnector implements DaemonConnector {
  readonly opened: SocketChannel[] = [];
  /** Test hook: overrides the token sent, to prove auth failure handling. */
  tokenOverride: string | null = null;
  /** Test hook: overrides the versions offered, to prove incompatible handling. */
  versions: number[] = [VERSION];
  /** Test hook: false connects with the token only, as a process that lacks the approver secret would. */
  presentApprover = true;

  constructor(private readonly dataDir: string) {}

  async open(requested: readonly Capability[]): Promise<OpenedChannel> {
    const token = this.tokenOverride ?? readFileSync(join(this.dataDir, "daemon.token"), "utf8").trim();
    const socket = await new Promise<net.Socket>((resolve, reject) => {
      const s = net.createConnection(join(this.dataDir, "ipc", "daemon.sock"));
      s.once("connect", () => resolve(s));
      s.once("error", () => reject(new DaemonError("disconnected", "cannot reach the daemon socket")));
    });
    const channel = new SocketChannel(socket);
    this.opened.push(channel);
    const welcome = await new Promise<Welcome>((resolve, reject) => {
      channel.onMessage((message) => {
        const m = message as { result?: Welcome; error?: { code: number; message: string } };
        if (m.error) reject(DaemonError.fromRpc(m.error.code, m.error.message));
        else if (m.result) resolve(m.result);
      });
      channel.onClose(() => reject(new DaemonError("disconnected", "closed during handshake")));
      channel.send({
        jsonrpc: "2.0",
        id: 0,
        method: "handshake",
        params: { token, versions: this.versions, capabilities: requested, ...this.approverParam() },
      });
    }).catch((error) => {
      channel.close();
      throw error;
    });
    // The handshake listener stays attached; the session ignores id 0 responses.
    return { channel, welcome };
  }

  private approverParam(): { approver?: string } {
    const secret = this.presentApprover ? approverSecrets.get(this.dataDir) : undefined;
    return secret === undefined ? {} : { approver: secret };
  }
}

export interface SeededReview {
  project_id: string;
  task_id: string;
  workspace_id: string;
  verification_run_id: string;
  base_commit: string;
  candidate_commit: string;
  worktree: string;
}

export interface RunningDaemon {
  dataDir: string;
  repo: string;
  process: ChildProcess;
  stderr: () => string;
  stop(): Promise<void>;
  workDir: string;
  /** Stops the process but keeps the data directory. */
  halt(): Promise<void>;
  /** Starts a new process over the same data directory; `resetStore` first deletes the store files. */
  restart(options?: { resetStore?: boolean }): Promise<void>;
  /** Seeds a reviewable task (see the `seed_review` example) while the daemon is stopped, then restarts. */
  seedReview(taskId?: string): Promise<SeededReview>;
}

/** Defaults to the `seed_review` example next to the daemon binary (`cargo build --examples`). */
export function seedBinary(): string {
  return process.env.ORCH_SEED_BIN ?? join(dirname(daemonBinary()), "examples", "seed_review");
}

export function git(cwd: string, ...args: string[]): void {
  execFileSync(
    "git",
    ["-c", "user.name=e2e", "-c", "user.email=e2e@example.invalid", "-c", "commit.gpgsign=false", ...args],
    { cwd, stdio: "pipe" },
  );
}

export function initRepo(path: string): void {
  mkdirSync(path, { recursive: true });
  git(path, "init", "-q", "-b", "main");
  writeFileSync(join(path, "README.md"), "e2e fixture repository\n");
  git(path, "add", "README.md");
  git(path, "commit", "-q", "-m", "init");
}

function probe(dataDir: string): Promise<boolean> {
  return new Promise((resolve) => {
    const s = net.createConnection(join(dataDir, "ipc", "daemon.sock"));
    s.once("connect", () => {
      s.destroy();
      resolve(true);
    });
    s.once("error", () => resolve(false));
  });
}

/** Defaults to the `fake_agent` example next to the daemon binary (`cargo build --examples`). */
export function fakeAgentBinary(): string {
  return process.env.ORCH_FAKE_AGENT_BIN ?? join(dirname(daemonBinary()), "examples", "fake_agent");
}

/**
 * A program path that does not exist. Every catalogued agent is pinned to it, because the daemon probes
 * all of them on each catalog and capabilities read, and it serves a connection's requests one at a time:
 * an installed CLI on the developer's machine (a local `pi` or `copilot`) would make those probes slow and
 * hold up the next request, which is how the composer check timed out locally and not on CI.
 */
function absentAgent(): string {
  return join(workRoot(), "no-such-agent");
}

/** Environment under which the daemon finds no installed agent, wherever the tests run. */
export function noAgentsEnv(): Record<string, string> {
  const missing = absentAgent();
  return {
    AGENT_ORCH_CODEX_PROGRAM: missing,
    AGENT_ORCH_CLAUDE_PROGRAM: missing,
    AGENT_ORCH_PI_PROGRAM: missing,
    AGENT_ORCH_COPILOT_PROGRAM: missing,
    AGENT_ORCH_OMP_PROGRAM: missing,
  };
}

/**
 * The fake agent as an OMP program. Its `--version` answers in OMP's banner at a version the launch gate accepts
 * (19.3.0 or later). The fake's own banner names codex, and it reads one version for the whole daemon, which the codex
 * pin in fakeAgentEnv depends on, so only the OMP program carries this banner.
 */
export function fakeOmpProgram(dir = workRoot()): string {
  const program = join(dir, "fake-omp");
  const script = `#!/bin/sh
case "$1" in
  --version) echo "omp/19.4.0"; exit 0 ;;
  --help) printf '  %s <value>\\n' --mode --approval-mode --tools --config --model --thinking --session-dir --resume --plan --append-system-prompt; exit 0 ;;
esac
exec "${fakeAgentBinary()}" "$@"
`;
  writeFileSync(program, script, { mode: 0o700 });
  return program;
}

/** Environment that makes the deterministic fake the only installed agent, pinned at its version. */
export function fakeAgentEnv(): Record<string, string> {
  const missing = absentAgent();
  return {
    AGENT_ORCH_CODEX_PROGRAM: fakeAgentBinary(),
    AGENT_ORCH_CLAUDE_PROGRAM: missing,
    AGENT_ORCH_PI_PROGRAM: missing,
    AGENT_ORCH_COPILOT_PROGRAM: missing,
    AGENT_ORCH_OMP_PROGRAM: fakeOmpProgram(),
    AGENT_ORCH_CONVERSATION_PINS: "codex@0.0.0-fake",
  };
}

async function launch(
  dataDir: string,
  env: Record<string, string>,
): Promise<{ child: ChildProcess; stderr: () => string }> {
  // The daemon seeds the claude-code dispatch default (DPES-776) only when it creates the store. Tests
  // drive fake agents and name their own, so each start finds a store already there (an empty file is one).
  const store = join(dataDir, "store.sqlite");
  if (!existsSync(store)) writeFileSync(store, "", { mode: 0o600 });
  // The daemon takes its approver secret on stdin, as the desktop host gives it (DPES-1105); a new one per start.
  const secret = randomBytes(32).toString("hex");
  const child = spawn(daemonBinary(), ["--data-dir", dataDir, "--approver-stdin"], {
    stdio: ["pipe", "pipe", "pipe"],
    // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
    env: { ...process.env, ...env, AGENT_ORCH_LOAD_GATE: env.AGENT_ORCH_LOAD_GATE ?? "off" },
  });
  // A daemon that exits before it reads its stdin must surface through the early-exit check below, not as EPIPE.
  child.stdin?.on("error", () => undefined);
  child.stdin?.end(secret);
  approverSecrets.set(dataDir, secret);
  let stderr = "";
  child.stderr?.on("data", (chunk) => (stderr += String(chunk)));
  const deadline = Date.now() + 15_000;
  while (!(await probe(dataDir))) {
    if (child.exitCode !== null) throw new Error(`daemon exited early: ${stderr}`);
    if (Date.now() > deadline) throw new Error(`daemon did not become ready: ${stderr}`);
    await new Promise((r) => setTimeout(r, 50));
  }
  return { child, stderr: () => stderr };
}

async function terminate(child: ChildProcess): Promise<void> {
  if (child.exitCode === null) {
    child.kill("SIGTERM");
    await new Promise((r) => child.once("exit", r));
  }
}

export async function startDaemon(env: Record<string, string> = {}): Promise<RunningDaemon> {
  const workDir = mkdtempSync(join(workRoot(), "r-"));
  const dataDir = join(workDir, "d");
  const repo = join(workDir, "repo");
  mkdirSync(dataDir, { recursive: true });
  initRepo(repo);
  let running = await launch(dataDir, env);
  const daemon: RunningDaemon = {
    dataDir,
    repo,
    workDir,
    get process() {
      return running.child;
    },
    stderr: () => running.stderr(),
    async halt() {
      await terminate(running.child);
    },
    async restart(options = {}) {
      await terminate(running.child);
      if (options.resetStore) {
        for (const suffix of ["", "-wal", "-shm"]) rmSync(join(dataDir, `store.sqlite${suffix}`), { force: true });
      }
      running = await launch(dataDir, env);
    },
    async seedReview(taskId = "e2e-task") {
      await terminate(running.child);
      const out = execFileSync(
        seedBinary(),
        [dataDir, realpathSync(repo), join(workDir, "worktrees"), taskId],
        { encoding: "utf8" },
      );
      running = await launch(dataDir, env);
      return JSON.parse(out) as SeededReview;
    },
    async stop() {
      await terminate(running.child);
      // The daemon's own children can still be writing (a worktree being created) when it exits; Node retries
      // ENOTEMPTY for this, so a late write does not fail the test during teardown.
      rmSync(workDir, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
    },
  };
  return daemon;
}
