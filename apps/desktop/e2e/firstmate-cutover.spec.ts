import { expect, test } from "@playwright/test";

const vitePort = Number(process.env.VITE_PORT);
if (!Number.isInteger(vitePort) || vitePort < 1 || vitePort > 65_535) {
  throw new Error("Playwright did not capture Vite's assigned port");
}

test.use({ baseURL: `http://127.0.0.1:${vitePort}`, viewport: { width: 1280, height: 900 } });

test("firstmate cutover: workspace switches to a workstream orchestrator and shows its routed request and caveat report", async ({
  page,
}) => {
  await page.goto("/?fixture=1#/workspace");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  await expect(page.getByRole("button", { name: /Chat mode:/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /^Model settings/ })).toBeVisible();
  await expect(page.locator(".ws-composer .ws-send")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Talking to: Global orchestrator", exact: true })).toBeVisible();

  // Switch from Global orchestrator to a workstream orchestrator and verify its read-only strip.
  const picker = page.getByRole("button", { name: /Choose conversation target/ });
  await picker.click();
  await page.locator(".ws-target-option").filter({ hasText: "Docs refresh orchestrator" }).click();
  await expect(page.getByRole("heading", { name: "Talking to: Docs refresh orchestrator", exact: true })).toBeVisible();

  // The strip sits in the conversation's actions menu, so open that menu to read it.
  await page.getByRole("button", { name: "Conversation actions for Docs refresh orchestrator" }).click();
  const strip = page.getByRole("region", { name: "Coordinator scope and work", exact: true });
  await expect(strip).toBeVisible();
  await expect(strip).toContainText("Scope: Owns the user documentation: install guide, troubleshooting and release notes.");
  await expect(strip.getByRole("list", { name: "Open routed requests" })).toContainText(
    "r-0123456789abcdef: Write the troubleshooting page for sign-in failures.",
  );
  await expect(strip.getByRole("list", { name: "Latest reports" })).toContainText(
    "Coordinator: Caveat, request r-0123456789abcdef",
  );
  await expect(strip.getByRole("list", { name: "Latest reports" })).toContainText(
    "The sign-in page changes next week, so the screenshots may go stale.",
  );
  // The strip is read-only: it has no scope editor, save or remove control.
  await expect(strip.locator("button, input, textarea, select")).toHaveCount(0);

  await page.keyboard.press("Escape");
  await picker.click();
  await page.locator(".ws-target-option").filter({ hasText: "Global orchestrator" }).click();
  await expect(page.getByRole("heading", { name: "Talking to: Global orchestrator", exact: true })).toBeVisible();

  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(1);
});

test("firstmate cutover: settings orchestrator rules section renders input and validation limits", async ({
  page,
}) => {
  await page.goto("/?fixture=1#/settings?page=orchestrator");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Orchestrator rules" })).toBeVisible();
  await expect(page.getByLabel("Global orchestrator rules")).toBeVisible();
});

test("firstmate cutover: review queue renders fixture decision items and PR health rows without overflow", async ({
  page,
}) => {
  await page.goto("/?fixture=1#/review");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  await expect(page.locator("body")).toContainText("Sample: tidy the docs");
  await expect(page.locator("body")).toContainText("orchestrator/docs-1");
  await expect(page.locator("body")).toContainText("Sample: retry the sync call");
  await expect(page.locator("body")).toContainText("orchestrator/api-2");
  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(1);
});

test("review explains a cloud candidate check and shows its pinned changes", async ({ page }) => {
  await page.setViewportSize({ width: 760, height: 820 });
  await page.goto("/?fixture=1&evidence=candidate-check#/review");
  const approval = page.getByRole("listitem").filter({ hasText: "Cloud candidate check" });
  await expect(approval).toContainText("Waiting for permission to run local checks");
  const details = approval.locator("summary").filter({ hasText: "Review details" });
  await details.focus();
  await details.press("Enter");
  await expect(approval).toContainText("This does not publish or merge the changes.");
  await expect(approval).toContainText("Verification commands can execute code from the candidate.");
  await expect(approval).toContainText("Keep the greeting polite");
  await expect(approval).toContainText("cargo test --locked");
  await expect(approval).toContainText("1111111111111111111111111111111111111111");
  await expect(approval).toContainText("2222222222222222222222222222222222222222");
  await expect(approval.getByText("src/lib.rs", { exact: true })).toBeVisible();
  const diff = approval.locator("summary").filter({ hasText: "Show diff" });
  await diff.focus();
  await diff.press("Enter");
  await expect(approval.getByLabel("Candidate diff")).toContainText('+    "hello, review"');
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(overflow).toBeLessThanOrEqual(1);
});

for (const [action, receipt] of [
  ["Allow local verification", "Local verification approved"],
  ["Reject candidate", "Candidate rejected"],
] as const) {
  test(`review records the cloud candidate decision: ${action}`, async ({ page }) => {
    await page.goto("/?fixture=1&evidence=candidate-check#/review");
    const approval = page.getByRole("listitem").filter({ hasText: "Cloud candidate check" });
    await approval.getByText("Review details", { exact: true }).click();
    await expect(approval).toContainText("cargo test --locked");
    const control = approval.getByRole("button", { name: action, exact: true });
    await control.focus();
    await control.press("Enter");
    await expect(approval).toHaveCount(0);
    await expect(page.getByRole("tab", { name: /Needs you/ })).toBeFocused();
    await page.getByRole("tab", { name: "Resolved" }).click();
    await expect(approval).toContainText(receipt);
    await expect(approval.getByRole("button", { name: action, exact: true })).toHaveCount(0);
  });
}

test("review keeps a cloud check reachable after the daemon records the decision but loses its reply", async ({ page }) => {
  const now = Date.now();
  await page.clock.install({ time: now });
  await page.clock.pauseAt(now + 10_000);
  await page.goto("/?fixture=1&evidence=candidate-check-lost-reply#/review");
  const approval = page.getByRole("listitem").filter({ hasText: "Cloud candidate check" });
  const details = approval.getByText("Review details", { exact: true });
  const allow = approval.getByRole("button", { name: "Allow local verification", exact: true });
  await details.click();
  await expect(allow).toBeEnabled();
  await allow.focus();
  await allow.press("Enter");
  await expect(allow).toHaveAttribute("aria-busy", "true");
  await expect(allow).toBeFocused();
  await page.clock.fastForward(250);
  await expect(approval.getByRole("alert")).toContainText("Retry the same decision");
  await expect(allow).toBeFocused();
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await details.click();
  await details.click();
  await expect(approval.getByRole("button", { name: "Reject candidate", exact: true })).toBeDisabled();
  await allow.click();
  await expect(allow).toHaveAttribute("aria-busy", "true");
  await page.clock.fastForward(250);
  await page.getByRole("tab", { name: "Resolved" }).click();
  await expect(approval).toContainText("Local verification approved");
});

test("review shows evidence without enabling cloud check decisions for a read-only session", async ({ page }) => {
  await page.goto("/?fixture=1&evidence=candidate-check-read-only#/review");
  const approval = page.getByRole("listitem").filter({ hasText: "Cloud candidate check" });
  await approval.getByText("Review details", { exact: true }).click();
  await expect(approval).toContainText("cargo test --locked");
  await expect(approval.getByRole("button", { name: "Allow local verification", exact: true })).toBeDisabled();
  await expect(approval.getByRole("button", { name: "Reject candidate", exact: true })).toBeDisabled();
  await expect(approval.getByRole("status")).toContainText("cannot approve or reject for it");
});

test("review refuses to authorize a cloud candidate whose task was cancelled", async ({ page }) => {
  await page.goto("/?fixture=1&evidence=candidate-check-stale#/review");
  const approval = page.getByRole("listitem").filter({ hasText: "Cloud candidate check" });
  await approval.getByText("Review details", { exact: true }).click();
  await approval.getByRole("button", { name: "Allow local verification", exact: true }).click();
  await expect(approval.getByRole("alert")).toContainText("The candidate or its evidence changed.");
});

test("review lets keyboard users scroll a long changed-file list", async ({ page }) => {
  await page.goto("/?fixture=1&evidence=candidate-check-many-files#/review");
  const approval = page.getByRole("listitem").filter({ hasText: "Cloud candidate check" });
  const details = approval.locator("summary").filter({ hasText: "Review details" });
  await details.press("Enter");
  const list = approval.getByRole("region", { name: "Changed files" }).getByRole("list");
  await expect(list).toContainText("src/generated-59.ts");
  await expect(approval).toContainText("The diff is too large to show here.");
  await page.keyboard.press("Tab");
  await expect(list).toBeFocused();
  await expect(list).toHaveAccessibleName("Changed file paths");
  await page.keyboard.press("PageDown");
  await expect.poll(() => list.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
});

test("firstmate cutover: workstreams and agents views render fixture items without overflow", async ({
  page,
}) => {
  await page.goto("/?fixture=1#/workstreams");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  await expect(page.locator("body")).toContainText(/Auth hardening|Docs refresh/);

  await page.goto("/?fixture=1#/agents");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(1);
});
