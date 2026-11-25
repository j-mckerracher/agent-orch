import { expect, test } from "@playwright/test";

const vitePort = Number(process.env.VITE_PORT);
if (!Number.isInteger(vitePort) || vitePort < 1 || vitePort > 65_535) {
  throw new Error("Playwright did not capture Vite's assigned port");
}

test.use({ baseURL: `http://127.0.0.1:${vitePort}` });

// Above 960px the shell main is the page's scroll container; below it the shell content scrolls instead.
const WINDOWS = [
  { width: 1000, height: 620 },
  { width: 1333, height: 829 },
  { width: 1440, height: 700 },
];

for (const { width, height } of WINDOWS) {
  test(`pins the composer to the bottom of a ${width}x${height} window`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await page.goto("/?fixture=1#/workspace");
    await expect(page.locator(".ws-composer")).toBeVisible();

    const measured = await page.evaluate(() => {
      const main = document.querySelector<HTMLElement>(".shell-main")!;
      const composer = document.querySelector<HTMLElement>(".ws-composer")!.getBoundingClientRect();
      return {
        overflow: main.scrollHeight - main.clientHeight,
        gapBelowComposer: main.getBoundingClientRect().bottom - composer.bottom,
      };
    });

    expect(measured.overflow).toBeLessThanOrEqual(1); // the main column never scrolls, so nothing passes under the composer
    expect(measured.gapBelowComposer).toBeLessThanOrEqual(36); // main's 24px bottom padding plus the 10px gap above the empty feedback row
  });
}

test("does not overflow shell-main when an activity tool row sits below the chat log fold", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 800 });
  await page.goto("/?fixture=1#/workspace");
  await expect(page.locator(".ws-composer")).toBeVisible();

  const measured = await page.evaluate(() => {
    const main = document.querySelector<HTMLElement>(".shell-main")!;
    const log = document.querySelector<HTMLElement>(".ws-log")!;
    const spacer = document.createElement("div");
    spacer.style.minHeight = "1200px";
    const tool = document.createElement("div");
    tool.className = "act-tool";
    tool.innerHTML =
      '<button type="button" class="act-tool-head"><span class="act-mark" aria-hidden="true"></span><span class="ui-visually-hidden">Finished: </span><span class="act-tool-name">Read</span></button>';
    log.replaceChildren(spacer, tool);
    log.scrollTop = 0;
    main.scrollTop = 9999;
    return {
      overflow: main.scrollHeight - main.clientHeight,
      mainScrollTop: main.scrollTop,
    };
  });

  expect(measured.overflow).toBeLessThanOrEqual(1);
  expect(measured.mainScrollTop).toBe(0);
});

test("shows at least 3 lines at rest and resizes the composer via its top handle", async ({ page }) => {
  await page.setViewportSize({ width: 1333, height: 829 });
  await page.goto("/?fixture=1#/workspace");
  const handle = page.locator(".ws-composer-resize");
  await expect(handle).toBeVisible();

  const initial = await page.evaluate(() => {
    const textarea = document.querySelector<HTMLTextAreaElement>(".ws-composer textarea")!;
    return {
      height: textarea.getBoundingClientRect().height,
      lineHeight: parseFloat(getComputedStyle(textarea).lineHeight),
    };
  });
  expect(initial.height).toBeGreaterThanOrEqual(3 * initial.lineHeight - 1);

  const box = (await handle.boundingBox())!;
  const cx = box.x + box.width / 2;
  const cy = box.y + box.height / 2;
  await page.mouse.move(cx, cy);
  await page.mouse.down();
  await page.mouse.move(cx, cy - 100, { steps: 5 });
  await page.mouse.up();

  const resized = await page.evaluate(() => {
    const main = document.querySelector<HTMLElement>(".shell-main")!;
    const textarea = document.querySelector<HTMLTextAreaElement>(".ws-composer textarea")!;
    return {
      height: textarea.getBoundingClientRect().height,
      overflow: main.scrollHeight - main.clientHeight,
    };
  });
  expect(resized.height).toBeGreaterThan(initial.height + 50);
  expect(resized.overflow).toBeLessThanOrEqual(1);

  await handle.dblclick();
  const resetHeight = await page.evaluate(
    () => document.querySelector<HTMLTextAreaElement>(".ws-composer textarea")!.getBoundingClientRect().height,
  );
  expect(Math.abs(resetHeight - initial.height)).toBeLessThanOrEqual(1);
});
