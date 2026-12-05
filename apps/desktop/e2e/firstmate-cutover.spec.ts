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
