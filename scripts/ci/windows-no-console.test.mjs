// Permanent guard against Windows console-window popups (DPES-1106).
//
// In a GUI-subsystem Windows app (`windows_subsystem = "windows"`), every spawned console child
// process allocates a visible terminal window unless it sets `CREATE_NO_WINDOW` (0x0800_0000) or
// `DETACHED_PROCESS` via `CommandExt::creation_flags`, or routes through `run_bounded` (which sets
// `CREATE_NO_WINDOW` centrally) or `detach`.
//
// This test scans every non-test Rust source file under `crates/` and `apps/desktop/src-tauri/`
// and fails if any non-test `Command::new` call lacks a Windows console-suppression mechanism
// bound to that specific command before it is executed.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const REPO_ROOT = resolve(fileURLToPath(new URL("../..", import.meta.url)));
const SCAN_ROOTS = [
  join(REPO_ROOT, "crates"),
  join(REPO_ROOT, "apps", "desktop", "src-tauri", "src"),
];

// Matches `Command::new(`, `ProcessCommand::new(`, `std::process::Command::new(`,
// `tokio::process::Command::new(`.
const COMMAND_NEW_RE = /\b(?:Process)?Command::new\s*\(/;

// Extracts the variable name when bound as `let [mut] <name> = ...Command::new(`.
const COMMAND_BINDING_RE = /\blet\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*(?::[^=]+)?=\s*[^;]*\b(?:Process)?Command::new\s*\(/;

// Flags known to suppress a Windows console window.
const SUPPRESSING_FLAG_RE =
  /\b(?:0x0*800_?0000|CREATE_NO_WINDOW|DETACHED_PROCESS|PROCESS_CREATION_FLAGS)\b/;

// `#[cfg(unix)]`, `#[cfg(target_os = "macos")]`, or `#[cfg(all(..., unix, ...))]` do not compile on Windows.
const NON_WINDOWS_CFG_RE =
  /^\s*#\[cfg\((?:unix|target_os\s*=\s*"(?:macos|linux)"|all\([^)]*\b(?:unix|target_os\s*=\s*"(?:macos|linux)")\b[^)]*\))\)\]/;

// Test-only files or inline `#[cfg(test)]` sections are excluded.
const TEST_FILE_RE = /(?:^|\/)(?:tests\/|.*_tests\.rs$|test_support\.rs$)/;
const CFG_TEST_RE = /^\s*#\[cfg\((?:test|all\([^)]*\btest\b[^)]*\))\)\]/;

function walkRsFiles(dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "target" || entry.name === "tests") continue;
      walkRsFiles(full, out);
    } else if (entry.isFile() && entry.name.endsWith(".rs")) {
      out.push(full);
    }
  }
  return out;
}

// Strips line comments (`//...`) outside string literals so commented-out text does not
// trigger false matches or bypasses.
function stripLineComment(line) {
  let inString = false;
  let escaped = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (inString) {
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
    } else if (ch === '"') {
      inString = true;
    } else if (ch === "/" && line[i + 1] === "/") {
      return line.slice(0, i);
    }
  }
  return line;
}

// Counts net `{` minus `}` on a code line (ignoring string literals and char literals).
function braceDelta(code) {
  let delta = 0;
  let inString = false;
  let escaped = false;
  for (let i = 0; i < code.length; i++) {
    const ch = code[i];
    if (inString) {
      if (escaped) escaped = false;
      else if (ch === "\\") escaped = true;
      else if (ch === '"') inString = false;
    } else if (ch === '"') {
      inString = true;
    } else if (ch === "'") {
      // Skip char literals like `'{'` or `'\''`, but not lifetimes like `'a`.
      if (code[i + 1] === "\\" && code[i + 3] === "'") i += 3;
      else if (code[i + 2] === "'") i += 2;
    } else if (ch === "{") {
      delta += 1;
    } else if (ch === "}") {
      delta -= 1;
    }
  }
  return delta;
}

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

// Returns true if `expr` applies a console-suppressing `creation_flags`, `run_bounded`, or `detach`
// specifically to `varName` (or directly on a chained expression when `varName` is null).
function suppressesCommand(text, varName) {
  if (varName) {
    const v = escapeRegExp(varName);
    const helperRe = new RegExp(`\\b(?:run_bounded|detach)\\s*\\(\\s*&mut\\s+${v}\\b`);
    if (helperRe.test(text)) return true;

    const methodRe = new RegExp(`\\b${v}\\s*\\.\\s*creation_flags\\s*\\(([^)]*)\\)`);
    const methodMatch = methodRe.exec(text);
    if (methodMatch && SUPPRESSING_FLAG_RE.test(methodMatch[1])) return true;

    const extRe = new RegExp(`\\bcreation_flags\\s*\\(\\s*&mut\\s+${v}\\s*,([^)]*)\\)`);
    const extMatch = extRe.exec(text);
    if (extMatch && SUPPRESSING_FLAG_RE.test(extMatch[1])) return true;

    return false;
  }

  // Anonymous chained `Command::new(...).creation_flags(0x0800_0000).output()`.
  const chainedRe = /\.\s*creation_flags\s*\(([^)]*)\)/;
  const chainedMatch = chainedRe.exec(text);
  return Boolean(chainedMatch && SUPPRESSING_FLAG_RE.test(chainedMatch[1]));
}

// Returns the line numbers (1-based) of non-test, Windows-compiled `Command::new(` calls that
// do not apply console-suppressing flags to that specific command before it executes.
export function findUnprotectedCommandSpawns(source) {
  const lines = source.split(/\r?\n/);
  const violations = [];

  let depth = 0;
  let pendingSkip = false;
  let skipUntilDepth = null;

  for (let i = 0; i < lines.length; i++) {
    const raw = lines[i];
    const code = stripLineComment(raw);

    if (skipUntilDepth === null) {
      if (CFG_TEST_RE.test(code) || NON_WINDOWS_CFG_RE.test(code)) {
        pendingSkip = true;
      }
    }

    const openBrace = code.includes("{");
    const delta = braceDelta(code);

    if (pendingSkip && openBrace) {
      skipUntilDepth = depth;
      pendingSkip = false;
    } else if (pendingSkip && code.trim().endsWith(";")) {
      // Attribute applied to a single item like `#[cfg(test)] mod tests;`
      pendingSkip = false;
    }

    const inSkipped = skipUntilDepth !== null;
    if (!inSkipped && COMMAND_NEW_RE.test(code)) {
      const binding = COMMAND_BINDING_RE.exec(code);
      const varName = binding ? binding[1] : null;
      const execRe = varName
        ? new RegExp(`\\b${escapeRegExp(varName)}\\s*\\.\\s*(?:spawn|output|status)\\s*\\(`)
        : /\.\s*(?:spawn|output|status)\s*\(/;

      const windowEnd = Math.min(lines.length, i + 45);
      let scanDepth = depth + delta;
      let protectedCall = false;
      let chunk = "";

      for (let j = i; j < windowEnd; j++) {
        const scanCode = stripLineComment(lines[j]);

        // Stop scanning if another `Command::new` starts after line `i` so a later command
        // cannot mask an unprotected earlier one.
        if (j > i && COMMAND_NEW_RE.test(scanCode)) {
          break;
        }

        // If execution happens on this line, only suppression appearing BEFORE the execution
        // call on the same line counts.
        const execMatch = execRe.exec(scanCode);
        if (execMatch) {
          const beforeExec = `${chunk}\n${scanCode.slice(0, execMatch.index)}`;
          if (suppressesCommand(beforeExec, varName)) {
            protectedCall = true;
          }
          break;
        }

        chunk = chunk ? `${chunk}\n${scanCode}` : scanCode;
        if (suppressesCommand(chunk, varName)) {
          protectedCall = true;
          break;
        }

        // Anonymous command chain ends at the first `;`.
        if (!varName && scanCode.includes(";")) {
          break;
        }

        if (j > i) {
          scanDepth += braceDelta(scanCode);
          if (scanDepth < depth) break;
        }
      }

      if (!protectedCall) {
        violations.push({ line: i + 1, text: raw.trim() });
      }
    }

    depth += delta;
    if (skipUntilDepth !== null && depth <= skipUntilDepth) {
      skipUntilDepth = null;
    }
  }

  return violations;
}

test("findUnprotectedCommandSpawns catches bare, wrong-flag, adjacent, and late-flag commands", () => {
  const sample = `
fn bad_anonymous() {
    let _ = std::process::Command::new("git").arg("status").output();
}
fn bad_wrong_flag() {
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0000_0200);
    let _ = cmd.output();
}
fn bad_adjacent() {
    let _ = std::process::Command::new("git").arg("status").output();
    let mut second = std::process::Command::new("git");
    #[cfg(windows)]
    second.creation_flags(0x0800_0000);
    let _ = second.output();
}
fn bad_late_flag() {
    let mut cmd = std::process::Command::new("git");
    let _ = cmd.spawn();
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
}
fn good_flags() {
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let _ = cmd.output();
}
fn good_bounded() {
    let mut cmd = std::process::Command::new("git");
    let _ = run_bounded(&mut cmd, timeout, 1024);
}
#[cfg(unix)]
fn unix_only() {
    let _ = std::process::Command::new("kill").status();
}
#[cfg(test)]
mod tests {
    fn test_helper() {
        let _ = std::process::Command::new("git").status();
    }
}
`;
  const hits = findUnprotectedCommandSpawns(sample);
  assert.deepEqual(
    hits.map((h) => h.line),
    [3, 6, 12, 19],
    `expected lines 3, 6, 12, 19 to be flagged, got ${JSON.stringify(hits)}`,
  );
});

test("every Windows-compiled production Command::new sets CREATE_NO_WINDOW (or routes through run_bounded/detach)", () => {
  const violations = [];
  for (const root of SCAN_ROOTS) {
    for (const file of walkRsFiles(root)) {
      const rel = relative(REPO_ROOT, file).replaceAll("\\", "/");
      if (TEST_FILE_RE.test(rel)) continue;
      // Only check files under a `src/` directory.
      if (!rel.includes("/src/")) continue;
      const source = readFileSync(file, "utf8");
      for (const hit of findUnprotectedCommandSpawns(source)) {
        violations.push(`${rel}:${hit.line}: ${hit.text}`);
      }
    }
  }
  assert.deepEqual(
    violations,
    [],
    `Found Windows-compiled Command::new without CREATE_NO_WINDOW (0x0800_0000):\n${violations.join("\n")}`,
  );
});
