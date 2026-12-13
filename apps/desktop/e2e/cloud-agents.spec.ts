import { expect, test } from "@playwright/test";

test.use({ baseURL: `http://127.0.0.1:${Number(process.env.VITE_PORT)}` });

test("opens Cloud agents from the sidebar and Workspace activity without changing local navigation", async ({ page }) => {
  await page.goto("/?fixture=1#/workspace");
  const navigation = page.getByRole("navigation", { name: "Primary views" });
  const activity = page.getByTestId("workspace-activity");
  const main = page.getByRole("main");

  await expect(activity.getByText("Local agents", { exact: true })).toBeVisible();
  await activity.getByText("Cloud agents", { exact: true }).click();
  await activity.getByRole("link", { name: "Open Cloud agents" }).click();
  await expect(main.getByRole("heading", { name: "Cloud Agents", exact: true })).toBeVisible();
  await expect(main.getByText("Cloud task counts unavailable", { exact: true })).toBeVisible();
  await expect(navigation.getByRole("link", { name: "Cloud agents", exact: true })).toHaveAttribute("aria-current", "page");

  await navigation.getByRole("link", { name: /^Local agents/ }).click();
  await expect(main.getByRole("heading", { name: "Local agents", exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#\/agents$/);
  await navigation.getByRole("link", { name: "Cloud agents", exact: true }).click();
  await expect(page).toHaveURL(/#\/cloud-agents$/);
});
