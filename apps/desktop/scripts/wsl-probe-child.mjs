// Child process for WSL probe P1 (see probe-wsl-adapter.ps1). Runs inside the distro.
import fs from "node:fs";

const logIdx = process.argv.indexOf("--log");
if (logIdx === -1 || !process.argv[logIdx + 1]) {
  process.stderr.write("missing --log\n");
  process.exit(2);
}
const logPath = process.argv[logIdx + 1];

function record(event, extra = {}) {
  fs.appendFileSync(logPath, JSON.stringify({ event, ts_ms: Date.now(), ...extra }) + "\n");
}

record("started", { pid: process.pid });
process.stdout.write(JSON.stringify({ pid: process.pid }) + "\n");

process.stdin.resume();
process.stdin.on("end", () => record("stdin_end"));
process.stdin.on("close", () => record("stdin_close"));
process.on("SIGTERM", () => {
  record("sigterm");
  process.exit(0);
});

// Outlives the harness's 30 s liveness check, then exits on its own.
setTimeout(() => {
  record("timeout_exit");
  process.exit(0);
}, 35_000);
