import { describe, expect, it } from "vitest";
import type { CliGrant, ConversationEntry, ToolItem } from "../../../sources/surfaces/types";
import {
  CLI_DURATION_OPTIONS,
  GUARDED_CLIS_DEFAULT,
  cliExpiryText,
  cliScopeText,
  cliStatusChip,
  detectBlockedClisInEntries,
  extractBlockedGuardedCli,
  isCliCovered,
  isValidCliName,
} from "./cliPermissionsModel";

const NOW = 1_700_000_000_000;

function mkGrant(overrides: Partial<CliGrant> = {}): CliGrant {
  return {
    id: "cli-1",
    cli: "gh",
    scope: { kind: "machine" },
    duration: "30d",
    createdAtMs: NOW - 10_000,
    expiresAtMs: NOW + 30 * 24 * 3600_000,
    revokedAtMs: null,
    status: "active",
    ...overrides,
  };
}

describe("extractBlockedGuardedCli", () => {
  it("matches guarded CLIs for shell tool names", () => {
    expect(extractBlockedGuardedCli("Bash", "gh pr view 123")).toBe("gh");
    expect(extractBlockedGuardedCli("bash", "aws s3 ls")).toBe("aws");
    expect(extractBlockedGuardedCli("shell", "gcloud auth list")).toBe("gcloud");
    expect(extractBlockedGuardedCli("run_shell_command", "kubectl get pods")).toBe("kubectl");
    expect(extractBlockedGuardedCli("Bash", "az account show")).toBe("az");
    expect(extractBlockedGuardedCli("Bash", "terraform plan")).toBe("terraform");
  });

  it("handles leading env vars, env, sudo, and path prefixes", () => {
    expect(extractBlockedGuardedCli("Bash", "GH_HOST=ghe.example.com gh pr list")).toBe("gh");
    expect(extractBlockedGuardedCli("Bash", "env FOO=bar AWS_PROFILE=dev aws sts get-caller-identity")).toBe("aws");
    expect(extractBlockedGuardedCli("Bash", "sudo -u root /usr/local/bin/kubectl apply -f x.yaml")).toBe("kubectl");
    expect(extractBlockedGuardedCli("Bash", "/opt/homebrew/bin/gh issue list && echo done")).toBe("gh");
    expect(extractBlockedGuardedCli("Bash", '"/opt/bin/terraform" validate')).toBe("terraform");
  });

  it("ignores non-shell tools and non-guarded commands", () => {
    expect(extractBlockedGuardedCli("Read", "gh pr view")).toBeNull();
    expect(extractBlockedGuardedCli("Edit", "aws s3 ls")).toBeNull();
    expect(extractBlockedGuardedCli("Bash", "git status")).toBeNull();
    expect(extractBlockedGuardedCli("Bash", "npm test")).toBeNull();
    expect(extractBlockedGuardedCli("Bash", "")).toBeNull();
  });

  it("respects a custom guardedClis list", () => {
    expect(extractBlockedGuardedCli("Bash", "gh pr view", ["aws"])).toBeNull();
    expect(extractBlockedGuardedCli("Bash", "helm list", ["helm"])).toBe("helm");
  });
});

describe("isCliCovered", () => {
  it("matches active machine-wide grants for any project", () => {
    const grants = [mkGrant({ cli: "gh", scope: { kind: "machine" } })];
    expect(isCliCovered(grants, "gh", null, NOW)).toBe(true);
    expect(isCliCovered(grants, "gh", "p-12345678", NOW)).toBe(true);
    expect(isCliCovered(grants, "aws", "p-12345678", NOW)).toBe(false);
  });

  it("matches project-scoped grants only for that project", () => {
    const grants = [mkGrant({ cli: "aws", scope: { kind: "project", id: "p-aaaaaaaa", label: "repo-a" } })];
    expect(isCliCovered(grants, "aws", "p-aaaaaaaa", NOW)).toBe(true);
    expect(isCliCovered(grants, "aws", "p-bbbbbbbb", NOW)).toBe(false);
    expect(isCliCovered(grants, "aws", null, NOW)).toBe(false);
  });

  it("ignores expired or revoked grants and honors forever grants", () => {
    const grants = [
      mkGrant({ id: "expired", cli: "gh", expiresAtMs: NOW - 1 }),
      mkGrant({ id: "revoked", cli: "aws", status: "revoked", revokedAtMs: NOW - 500 }),
      mkGrant({ id: "forever", cli: "kubectl", duration: "forever", expiresAtMs: null }),
    ];
    expect(isCliCovered(grants, "gh", null, NOW)).toBe(false);
    expect(isCliCovered(grants, "aws", null, NOW)).toBe(false);
    expect(isCliCovered(grants, "kubectl", null, NOW)).toBe(true);
  });
});

describe("isValidCliName", () => {
  it("accepts letters, digits, dash, and underscore up to 64 characters", () => {
    expect(isValidCliName("gh")).toBe(true);
    expect(isValidCliName("docker-compose_2")).toBe(true);
    expect(isValidCliName("a".repeat(64))).toBe(true);
  });

  it("rejects empty names, spaces, shell syntax, paths, and names over 64 characters", () => {
    expect(isValidCliName("")).toBe(false);
    expect(isValidCliName(" gh")).toBe(false);
    expect(isValidCliName("gh pr")).toBe(false);
    expect(isValidCliName("gh;rm")).toBe(false);
    expect(isValidCliName("bin/gh")).toBe(false);
    expect(isValidCliName("a".repeat(65))).toBe(false);
  });
});

describe("detectBlockedClisInEntries", () => {
  it("detects failed guarded CLI calls in conversation activity entries and skips covered or ok calls", () => {
    const failedGh: ToolItem = {
      kind: "tool",
      key: "t1",
      id: "c1",
      name: "Bash",
      summary: "gh pr list",
      state: "failed",
      result: "blocked",
    };
    const okAws: ToolItem = {
      kind: "tool",
      key: "t2",
      id: "c2",
      name: "Bash",
      summary: "aws s3 ls",
      state: "ok",
      result: "ok",
    };
    const failedTerraform: ToolItem = {
      kind: "tool",
      key: "t3",
      id: "c3",
      name: "shell",
      summary: "terraform plan",
      state: "failed",
      result: "blocked",
    };
    const entries: ConversationEntry[] = [
      {
        id: "e1",
        kind: "activity",
        role: "coordinator",
        text: "",
        at: "2026-11-24T00:00:00Z",
        turnId: "turn-1",
        items: [failedGh, okAws, failedTerraform, failedGh],
      },
    ];
    const grants = [mkGrant({ cli: "terraform", scope: { kind: "machine" } })];
    expect(detectBlockedClisInEntries(entries, grants, { nowMs: NOW })).toEqual(["gh"]);
  });

  it("supports raw tool items with ok === false", () => {
    const blocked = detectBlockedClisInEntries(
      [
        { name: "Bash", summary: "gcloud repositories list", ok: false },
        { name: "Bash", summary: "git status", ok: false },
        { name: "Bash", summary: "az login", ok: true },
      ],
      [],
      { nowMs: NOW },
    );
    expect(blocked).toEqual(["gcloud"]);
  });
});

describe("formatting helpers", () => {
  it("formats status, scope, expiry, and exposes defaults", () => {
    expect(GUARDED_CLIS_DEFAULT).toEqual(["gh", "az", "gcloud", "aws", "kubectl", "terraform"]);
    expect(CLI_DURATION_OPTIONS.map((o) => o.value)).toEqual(["1h", "1d", "30d", "6m", "1y", "forever"]);

    const active = mkGrant();
    expect(cliStatusChip(active, NOW)).toEqual({ text: "Active", tone: "ok" });
    expect(cliScopeText(active)).toBe("All repositories");
    expect(cliExpiryText(active, NOW)).toBe("30d left");

    const forever = mkGrant({ duration: "forever", expiresAtMs: null, scope: { kind: "project", id: "p-11111111", label: "my-app" } });
    expect(cliScopeText(forever)).toBe("my-app");
    expect(cliExpiryText(forever, NOW)).toBe("Forever");

    const revoked = mkGrant({ status: "revoked", revokedAtMs: NOW });
    expect(cliStatusChip(revoked, NOW)).toEqual({ text: "Revoked", tone: "neutral" });
  });
});
