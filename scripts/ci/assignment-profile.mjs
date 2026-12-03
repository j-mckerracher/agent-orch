// The assignment-profile policy's runtime owner (docs/assignment-profile-policy-v1.md, sections 2, 3 and 5): the reason
// code floors and surface-code tables, and the classification that decides whether CI runs the test jobs. The contract
// checker (docs/fixtures/check-assignment-profile-cases-v1.mjs) imports these tables, so the policy has one copy.
//
// The policy classifies by content and CI sees paths only. A path no rule below recognizes is unknown and keeps the
// change unresolved, never guessed into ordinary prose. A change is docs-only only when every path is ordinary prose;
// every other change, and every unresolved one, runs every gate.

export const RANK = { "docs-only": 0, small: 1, standard: 2, "high-risk": 3 };
export const UNRESOLVED_CODES = ["UNKNOWN_SURFACE", "INCOMPLETE_DIFF_EVIDENCE", "UNTRUSTED_POLICY_PROVENANCE", "MISSING_CHANGE_BASE"];
export const HIGH_RISK_CODES = [
  "AUTHORIZATION_CHANGE",
  "SECURITY_SENSITIVE_CHANGE",
  "DATA_PRIVACY_CHANGE",
  "IRREVERSIBLE_SIDE_EFFECT",
  "SAFETY_CRITICAL_CHANGE",
  "SUPPLY_CHAIN_TRUST_CHANGE",
  "POLICY_SELF_CHANGE",
  "RISK_OR_UNCERTAINTY_ESCALATION",
];

// Section 5: the floor each reason code sets.
export const CODE_FLOOR = {
  ORDINARY_PROSE_ONLY: "docs-only",
  BOUNDED_LOW_RISK: "small",
  NONTRIVIAL_BEHAVIOR: "standard",
  CROSS_SURFACE_COUPLING: "standard",
  BEHAVIORAL_MARKDOWN_SURFACE: "standard",
  CONFIGURATION_SURFACE: "standard",
  EXECUTABLE_SURFACE: "standard",
  GENERATED_CODE_SURFACE: "standard",
  ...Object.fromEntries(HIGH_RISK_CODES.map((code) => [code, "high-risk"])),
};
export const RISK_FLOOR = { low: null, moderate: "standard", high: "high-risk", critical: "high-risk" };
export const UNCERTAINTY_FLOOR = { low: null, moderate: "standard", high: "high-risk" };

// Section 5: the reason code each surface kind requires.
export const SURFACE_CODE = {
  behavioral_markdown: "BEHAVIORAL_MARKDOWN_SURFACE",
  configuration: "CONFIGURATION_SURFACE",
  executable: "EXECUTABLE_SURFACE",
  executable_example: "EXECUTABLE_SURFACE",
  generated_code: "GENERATED_CODE_SURFACE",
  authorization_policy: "AUTHORIZATION_CHANGE",
  security_sensitive: "SECURITY_SENSITIVE_CHANGE",
  policy_definition: "POLICY_SELF_CHANGE",
};

// Source code carries NONTRIVIAL_BEHAVIOR, the code the decision fixtures record for it. Section 5 names none.
const CLASSIFIED_CODE = { ...SURFACE_CODE, source_code: "NONTRIVIAL_BEHAVIOR" };

export const highest = (profiles) => profiles.reduce((a, b) => (RANK[b] > RANK[a] ? b : a));

// Section 2: paths are repository-relative with forward slashes; no drive, leading slash, backslash or `..` segment.
export const isNonPortable = (path) =>
  path.startsWith("/") || /^[A-Za-z]:/.test(path) || path.includes("\\") || path.split("/").includes("..");

const POLICY_FILE = /^(?:docs\/(?:fixtures\/)?|scripts\/ci\/)(?:check-)?assignment-profile[^/]*$/;
const GENERATED = /(?:^|[/._-])generated(?:$|[/._-])|^docs\/evidence\//;
const SUPPLY_CHAIN =
  /^(?:\.github\/|\.cargo\/|apps\/desktop\/src-tauri\/sidecars\/)|^deny\.toml$|(?:^|\/)(?:Cargo\.(?:toml|lock)|package(?:-lock)?\.json|rust-toolchain(?:\.toml)?)$/;
const CONFIGURATION = /^config\/|\.(?:toml|ya?ml|json)$/;
const MARKDOWN = /^(?:docs\/.+|[^/]+)\.md$/;
const CODE = /\.(?:rs|tsx?|jsx?|cjs|mjs|css|html|py|sh|ps1)$/;
const AUTHORIZATION = /(?:^|[/._-])(?:auth|authz|authorization|permissions?|rbac|acl|privileges?)(?:$|[/._-])/i;
const SECURITY =
  /(?:^|[/._-])(?:authn|authentication|oauth|login|secrets?|tokens?|credentials?|crypto|passwords?|keychain)(?:$|[/._-])/i;
const BEHAVIORAL_NAME = /agent|claude|polic|prompt|instruction|contract|skill|release|command|runbook|changelog/i;

const basename = (path) => path.slice(path.lastIndexOf("/") + 1);

function markdownKind(path) {
  if (path.startsWith("docs/third-party/")) return "behavioral_markdown";
  if (/example/i.test(basename(path))) return "executable_example";
  return BEHAVIORAL_NAME.test(basename(path)) ? "behavioral_markdown" : "ordinary_prose";
}

function codeKind(path) {
  if (AUTHORIZATION.test(path)) return "authorization_policy";
  return SECURITY.test(path) ? "security_sensitive" : "source_code";
}

// The first matching rule decides the kind: policy files, generated output, supply-chain files, other configuration,
// Markdown, then code.
const RULES = [
  { match: POLICY_FILE, kind: () => "policy_definition" },
  { match: GENERATED, kind: () => "generated_code" },
  { match: SUPPLY_CHAIN, kind: () => "configuration", extraCodes: ["SUPPLY_CHAIN_TRUST_CHANGE"] },
  { match: CONFIGURATION, kind: () => "configuration" },
  { match: MARKDOWN, kind: markdownKind },
  { match: CODE, kind: codeKind },
  // Harness content no earlier rule classifies is treated as code, so security and authorization names stay
  // high-risk and nothing under evals/ is ordinary prose.
  { match: /^evals\//, kind: codeKind },
];

// The surface kind and reason codes of one repository path, or null when no rule recognizes it.
export function surfaceOf(path) {
  if (isNonPortable(path)) return null;
  const rule = RULES.find(({ match }) => match.test(path));
  if (!rule) return null;
  const kind = rule.kind(path);
  return { kind, codes: [CLASSIFIED_CODE[kind], ...(rule.extraCodes ?? [])].filter(Boolean) };
}

const unresolved = (code, unknown) => ({
  status: "unresolved",
  profile: null,
  codes: [code],
  unknown,
  reason: `unresolved: ${code}${unknown.length > 0 ? ` (${unknown.join(", ")})` : ""}`,
});

// The profile a change set needs. An empty or unreadable change set, and any path no rule recognizes, is unresolved.
export function classifyChangedPaths(paths) {
  if (!Array.isArray(paths) || paths.length === 0) return unresolved("INCOMPLETE_DIFF_EVIDENCE", []);
  const found = paths.map((path) => ({ path, surface: surfaceOf(path) }));
  const unknown = found.filter(({ surface }) => surface === null).map(({ path }) => path);
  if (unknown.length > 0) return unresolved("UNKNOWN_SURFACE", unknown);
  const proseOnly = found.every(({ surface }) => surface.kind === "ordinary_prose");
  const codes = proseOnly ? ["ORDINARY_PROSE_ONLY"] : [...new Set(found.flatMap(({ surface }) => surface.codes))].sort();
  const floors = codes.map((code) => CODE_FLOOR[code]).filter(Boolean);
  const profile = floors.length > 0 ? highest(floors) : "standard";
  return { status: "classified", profile, codes, unknown: [], reason: `${profile}: ${codes.join(", ")}` };
}
