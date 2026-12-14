import pkg from "../package.json" with { type: "json" };
import { expect, test, type Page } from "@playwright/test";

const vitePort = Number(process.env.VITE_PORT);
if (!Number.isInteger(vitePort) || vitePort < 1 || vitePort > 65_535) {
  throw new Error("Playwright did not capture Vite's assigned port");
}
test.use({ baseURL: `http://127.0.0.1:${vitePort}` });

const viewport = { width: 960, height: 900 };
const resourceLabels = ["CPU", "Memory", "GPU", "Disk"] as const;

async function openFixture(page: Page, width: number, height = viewport.height) {
  await page.setViewportSize({ width, height });
  await page.goto("/?fixture=1#/workspace");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
}

test("worker question labels sit beside their radios at narrow and wide desktop widths", async ({ page }) => {
  await page.goto("/?fixture=1#/settings?page=permissions");
  const group = page.getByRole("radiogroup", { name: "How orchestrators handle worker questions" });
  const radios = group.getByRole("radio");
  await expect(radios).toHaveCount(4);

  for (const width of [760, 1568]) {
    await page.setViewportSize({ width, height: viewport.height });
    const offsets = await radios.evaluateAll((inputs) => inputs.map((input) => {
      const text = input instanceof HTMLInputElement && input.labels?.[0]?.querySelector("span");
      if (!text) throw new Error("Worker question radio has no visible label text");
      return text.getBoundingClientRect().left - input.getBoundingClientRect().left;
    }));
    for (const offset of offsets) {
      expect(offset).toBeGreaterThan(0);
      expect(offset).toBeLessThanOrEqual(40);
    }
  }
});

for (const { width, area } of [{ width: 960, area: "text" }, { width: 1280, area: "padding" }]) {
  test(`conversation target rows load the selected conversation via ${area} at ${width} CSS px`, async ({ page }) => {
    await openFixture(page, width);
    const picker = page.getByRole("button", { name: /Choose conversation target/ });
    const globalMessage = "Which workstreams need attention today?";
    const workstreamMessage = "Please split the docs work into smaller tasks.";
    await page.getByRole("textbox", { name: "Message Global orchestrator", exact: true }).fill("global draft");

    for (const label of ["Auth hardening orchestrator", "Global orchestrator", "Docs refresh orchestrator"]) {
      await picker.click();
      const row = page.locator(".ws-target-option").filter({ hasText: label });
      if (area === "text") {
        await row.locator(":scope > span").click();
      } else {
        const bounds = await row.boundingBox();
        if (!bounds) throw new Error(`Missing conversation row: ${label}`);
        await row.click({ position: { x: bounds.width - 12, y: bounds.height / 2 } });
      }
      await expect(page.getByRole("heading", { name: `Talking to: ${label}`, exact: true })).toBeVisible();
      const log = page.getByRole("log", { name: `Conversation with ${label}`, exact: true });
      const global = label === "Global orchestrator";
      await expect(log).toContainText(global ? globalMessage : workstreamMessage);
      await expect(log).not.toContainText(global ? workstreamMessage : globalMessage);
      await expect(page.getByRole("textbox", { name: `Message ${label}`, exact: true }))
        .toHaveValue(global ? "global draft" : "");
      await expect(picker).toHaveAttribute("aria-expanded", "false");
      await expect(picker).toBeFocused();
    }
  });
}

// Rendered bounds must not overlap, and each control must be the element a pointer hits along its centre line,
// inset 2 px from both ends. The expand button is round, so the sampled points stay inside its circle.
async function expectSidebarToggleSeparate(page: Page, otherSelector: string): Promise<void> {
  const geometry = await page.evaluate((otherSelector) => {
    const control = (selector: string) => {
      const element = document.querySelector<HTMLElement>(selector);
      if (!element) throw new Error(`Missing control: ${selector}`);
      const box = element.getBoundingClientRect();
      const hitsSelf = (x: number) => {
        const hit = document.elementFromPoint(x, box.top + box.height / 2);
        return hit !== null && (hit === element || element.contains(hit));
      };
      const { left, right, top, bottom, width, height } = box;
      const hitTarget = [left + 2, left + width / 2, right - 2].every(hitsSelf);
      return { left, right, top, bottom, width, height, hitTarget };
    };
    const sidebar = control(".shell-splitter-toggle");
    const other = control(otherSelector);
    return {
      sidebar,
      other,
      overlap:
        sidebar.left < other.right &&
        sidebar.right > other.left &&
        sidebar.top < other.bottom &&
        sidebar.bottom > other.top,
    };
  }, otherSelector);

  expect(geometry.sidebar.width).toBeGreaterThan(0);
  expect(geometry.other.width).toBeGreaterThan(0);
  expect(geometry.overlap, JSON.stringify(geometry)).toBe(false);
  expect(geometry.sidebar.hitTarget, JSON.stringify(geometry)).toBe(true);
  expect(geometry.other.hitTarget, JSON.stringify(geometry)).toBe(true);
}

// The toggles stay separate wherever the sidebar can collapse (above 760 px), including the minimum window height.
// Each toggle changes only its own state, by pointer and by keyboard.
const separationSizes = [
  { width: 761, height: 600 },
  { width: 800, height: 900 },
  { width: 960, height: 900 },
  { width: 961, height: 900 },
  { width: 1150, height: 900 },
  { width: 1151, height: 900 },
  { width: 1280, height: 900 },
  { width: 1800, height: 900 },
  { width: 2560, height: 900 },
] as const;

for (const { width, height } of separationSizes) {
  test(`sidebar and connection controls stay separate and independent at ${width}x${height} CSS px`, async ({ page }) => {
    await openFixture(page, width, height);
    const body = page.locator(".shell-body");
    const sidebar = page.getByTestId("shell-sidebar");
    const sidebarToggle = page.getByTestId("shell-sidebar-toggle");
    const connectionToggle = page.getByTestId("connection-toggle");

    await expect(sidebarToggle).toBeVisible();
    await expect(connectionToggle).toBeVisible();
    await expect(sidebarToggle).toHaveAttribute("aria-expanded", "true");
    await expect(connectionToggle).toHaveAttribute("aria-expanded", "true");
    await expectSidebarToggleSeparate(page, ".conn-toggle");

    // The narrowest expanded sidebar leaves the least room between the two toggles.
    await page.getByRole("separator", { name: "Resize sidebar" }).focus();
    await page.keyboard.press("Home");
    await expectSidebarToggleSeparate(page, ".conn-toggle");

    const expandedSidebar = await sidebar.boundingBox();
    await connectionToggle.click();
    await expect(connectionToggle).toHaveAttribute("aria-expanded", "false");
    await expect(sidebarToggle).toHaveAttribute("aria-expanded", "true");
    await expect(body).not.toHaveAttribute("data-sidebar-collapsed");
    expect(await sidebar.boundingBox(), "sidebar box while connection details fold").toEqual(expandedSidebar);

    await sidebarToggle.click();
    await expect(body).toHaveAttribute("data-sidebar-collapsed");
    await expect(connectionToggle).toHaveAttribute("aria-expanded", "false");
    await expectSidebarToggleSeparate(page, ".conn-toggle");

    await connectionToggle.focus();
    await page.keyboard.press("Enter");
    await expect(connectionToggle).toHaveAttribute("aria-expanded", "true");
    await expect(body).toHaveAttribute("data-sidebar-collapsed");

    await sidebarToggle.focus();
    await page.keyboard.press("Enter");
    await expect(body).not.toHaveAttribute("data-sidebar-collapsed");
    await expect(connectionToggle).toHaveAttribute("aria-expanded", "true");

    await connectionToggle.click();
    await expect(connectionToggle).toHaveAttribute("aria-expanded", "false");
    await expect(sidebarToggle).toHaveAttribute("aria-expanded", "true");
    await page.getByRole("navigation", { name: "Primary views" })
      .getByRole("link", { name: /^Local agents/ })
      .click();
    await expect(page).toHaveURL(/#\/agents$/);
    await expect(sidebar).toBeVisible();
    await connectionToggle.click();
    await expect(connectionToggle).toHaveAttribute("aria-expanded", "true");
  });
}

// A healthy connection renders no strip, so the top row starts at the top edge of the content column. The fixture
// build always renders the strip, so these tests empty its header, the same DOM ConnectionStrip leaves when it
// returns null. The expand button must clear the top-bar search field in that state too.
async function emptyConnectionStrip(page: Page): Promise<void> {
  await page.locator(".shell-strip").evaluate((strip) => strip.replaceChildren());
  await expect(page.locator(".shell-strip:empty")).toHaveCount(1);
}

for (const { width, height } of separationSizes) {
  test(`expand button and top-bar search stay separate with the connection strip hidden at ${width}x${height} CSS px`, async ({ page }) => {
    await openFixture(page, width, height);
    await emptyConnectionStrip(page);
    const sidebarToggle = page.getByTestId("shell-sidebar-toggle");
    await expect(sidebarToggle).toHaveAttribute("aria-expanded", "true");
    await expectSidebarToggleSeparate(page, ".top-search-input");

    // The narrowest expanded sidebar leaves the least room between the toggle and the search field.
    await page.getByRole("separator", { name: "Resize sidebar" }).focus();
    await page.keyboard.press("Home");
    await expectSidebarToggleSeparate(page, ".top-search-input");

    await sidebarToggle.click();
    await expect(page.locator(".shell-body")).toHaveAttribute("data-sidebar-collapsed");
    await expectSidebarToggleSeparate(page, ".top-search-input");
  });
}

test("System Usage and agent slots stay reachable and unclipped on the Settings page at 960 CSS px", async ({ page }) => {
  await page.setViewportSize(viewport);
  await page.goto("/?fixture=1#/settings?page=limits");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();

  const section = page.getByTestId("limits-machine-load");
  await expect(section.getByTestId("limits-slots")).toContainText("20 of 24 agent slots in use");
  const usage = section.getByTestId("resource-strip");
  await expect(usage).toHaveAttribute("open", "");
  for (const name of resourceLabels) {
    await expect(usage.getByText(name, { exact: true })).toBeVisible();
  }

  await usage.scrollIntoViewIfNeeded();
  const geometry = await usage.evaluate((element) => ({
    sectionRight: element.closest<HTMLElement>("section")!.getBoundingClientRect().right,
    content: Array.from(element.querySelectorAll<HTMLElement>(".rs-item"), (item) => {
      const rect = item.getBoundingClientRect();
      return { left: rect.left, right: rect.right };
    }),
    width: innerWidth,
  }));
  expect(geometry.content).toHaveLength(resourceLabels.length);
  for (const rect of geometry.content) {
    expect(rect.left).toBeGreaterThanOrEqual(-1);
    expect(rect.right).toBeLessThanOrEqual(Math.min(geometry.width, geometry.sectionRight) + 1);
  }
});

test("System Usage stays reachable and unclipped in the activity card at 960 CSS px", async ({ page }) => {
  await openFixture(page, viewport.width);

  const activity = page.getByTestId("workspace-activity");
  await expect(activity.getByRole("button", { name: /^Workspace activity/ })).toHaveAttribute("aria-expanded", "true");
  const usage = activity.getByTestId("resource-strip");
  await expect(usage).toHaveAttribute("open", "");
  for (const section of ["activity-queue", "activity-slots"]) {
    await expect(activity.getByTestId(section)).not.toHaveAttribute("open");
  }
  await expect(activity.getByTestId("activity-attention")).toHaveAttribute("href", "#/review");

  for (const name of resourceLabels) {
    await expect(usage.getByText(name, { exact: true })).toBeVisible();
  }

  await usage.scrollIntoViewIfNeeded();
  const geometry = await usage.evaluate((element) => {
    const card = element.closest<HTMLElement>(".activity-card");
    if (!card) throw new Error("System Usage is not inside the activity card");
    const bounds = card.getBoundingClientRect();
    return {
      clip: {
        left: Math.max(0, bounds.left),
        top: Math.max(0, bounds.top),
        right: Math.min(innerWidth, bounds.right),
        bottom: Math.min(innerHeight, bounds.bottom),
      },
      content: Array.from(element.querySelectorAll<HTMLElement>(".rs-item"), (item) => {
        const rect = item.getBoundingClientRect();
        return { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom };
      }),
    };
  });

  expect(geometry.content).toHaveLength(resourceLabels.length);
  for (const rect of geometry.content) {
    expect(rect.left).toBeGreaterThanOrEqual(geometry.clip.left - 1);
    expect(rect.top).toBeGreaterThanOrEqual(geometry.clip.top - 1);
    expect(rect.right).toBeLessThanOrEqual(geometry.clip.right + 1);
    expect(rect.bottom).toBeLessThanOrEqual(geometry.clip.bottom + 1);
  }
});

test("top-bar dispatch controls receive pointer input and activate at 760 CSS px", async ({ page }) => {
  await openFixture(page, 760);

  const dispatch = page.getByTestId("top-dispatch");
  const pause = dispatch.getByRole("button", { name: "Pause new dispatch", exact: true });
  const stopMenu = dispatch.getByRole("button", { name: "Stop menu", exact: true });
  await expect(pause).toBeVisible();
  await expect(stopMenu).toBeVisible();

  await stopMenu.click();
  await expect(dispatch.getByRole("button", { name: "Queue settings", exact: true })).toBeVisible();
  await stopMenu.click();

  await expect(pause).toBeEnabled();
  await pause.scrollIntoViewIfNeeded();
  const point = await pause.evaluate((button) => {
    const rect = button.getBoundingClientRect();
    const x = rect.left + rect.width / 2;
    const y = rect.top + rect.height / 2;
    return {
      x,
      y,
      inViewport: x >= 0 && x <= innerWidth && y >= 0 && y <= innerHeight,
    };
  });

  expect(point.inViewport).toBe(true);
  await page.mouse.click(point.x, point.y);
  await expect(dispatch.getByTestId("simulated-receipt")).toHaveCount(1);
});

const censusRoutes = [
  "#/workspace", "#/workstreams", "#/agents", "#/cloud-agents", "#/review", "#/projects",
  "#/settings", "#/settings?page=limits", "#/settings?page=permissions", "#/settings?page=orchestrator",
  "#/settings?page=repositories", "#/settings?page=notifications", "#/settings?page=appearance",
  "#/project/fixture%3Aproject-alpha", "#/project/fixture%3Aproject-alpha/tasks/open",
  "#/project/fixture%3Aproject-alpha/task/fixture%3Atask-auth-1",
  "#/project/fixture%3Aproject-alpha/preview/fixture%3Atask-auth-1",
  "#/project/fixture%3Aproject-alpha/defaults",
  "#/project/fixture%3Aproject-alpha/review/fixture%3Atask-auth-1",
];

for (const width of [760, 761, 960, 961, 1150, 1151]) {
  test(`route census and shell slot geometry at ${width} CSS px`, async ({ page }) => {
    await page.setViewportSize({ width, height: width === 760 ? 600 : 800 });
    for (const fixture of [true, false]) {
      for (const route of censusRoutes) {
        await page.goto(`/${fixture ? "?fixture=1" : ""}${route}`);
        await expect(page.locator("main")).toHaveCount(1);
        await expect(page.getByTestId("shell-connection")).toBeVisible();
        await expect(page.locator("h1")).toHaveCount(1);
        await expect(page.locator('.shell-sidebar [aria-current="page"]').first()).toBeAttached();
        if (route.includes("/review/")) await expect(page).toHaveURL(/#\/review\?task=/);
        await expect(page.locator(".shell")).toHaveAttribute("data-shell-tier",
          width <= 760 ? "narrow" : width <= 960 ? "stacked" : width <= 1150 ? "medium" : "full");
        const geometry = await page.evaluate(() => ({
          width: innerWidth, height: innerHeight,
          stripHeight: document.querySelector(".shell-strip")!.getBoundingClientRect().height,
          sidebarHeight: document.querySelector(".shell-sidebar")!.getBoundingClientRect().height,
          stripLeft: document.querySelector(".shell-strip")!.getBoundingClientRect().left,
          stripBottom: document.querySelector(".shell-strip")!.getBoundingClientRect().bottom,
          sidebarTop: document.querySelector(".shell-sidebar")!.getBoundingClientRect().top,
          sidebarRight: document.querySelector(".shell-sidebar")!.getBoundingClientRect().right,
          sidebarBottom: document.querySelector(".shell-sidebar")!.getBoundingClientRect().bottom,
          slots: [document.documentElement, ...document.querySelectorAll<HTMLElement>(
            ".shell-sidebar,.shell-topbar,.shell-main,main,.shell-content")]
            .map(el => ({ slot: el.className || el.tagName, overflow: el.scrollWidth - el.clientWidth })),
          asides: [...document.querySelectorAll("aside")].map(el => el.getAttribute("aria-label")),
        }));
        console.log(JSON.stringify({ route, fixture, ...geometry }));
        expect(geometry.width).toBe(width);
        for (const slot of geometry.slots) expect.soft(slot.overflow, `${route} fixture=${fixture} ${slot.slot}`).toBeLessThanOrEqual(1);
        if (width === 760) expect(geometry.sidebarHeight).toBeLessThanOrEqual(geometry.height * 0.42 + 1);
        // The sidebar spans the window height and the connection strip sits over the content column; the narrow
        // tier stacks the strip above the sidebar instead.
        if (width > 760) {
          expect.soft(Math.abs(geometry.sidebarBottom - geometry.sidebarTop - geometry.height), `${route} sidebar height`).toBeLessThanOrEqual(1);
          expect.soft(geometry.stripLeft, `${route} strip over content column`).toBeGreaterThanOrEqual(geometry.sidebarRight - 1);
        } else {
          expect.soft(geometry.stripBottom, `${route} strip above sidebar`).toBeLessThanOrEqual(geometry.sidebarTop + 1);
        }
      }
    }
  });
}

test("old task filter links land on the three filters", async ({ page }) => {
  for (const [old, filter] of [["all", "open"], ["blocked", "open"], ["terminal", "done"], ["state%3ASucceeded", "done"], ["review", "review"]]) {
    await page.goto(`/?fixture=1#/project/fixture%3Aproject-alpha/tasks/${old}`);
    await expect(page).toHaveURL(new RegExp(`#/project/fixture%3Aproject-alpha/tasks/${filter}$`));
    await expect(page.getByRole("group", { name: "Task filters" }).locator('[aria-pressed="true"]')).toHaveCount(1);
  }
});

test("Back and Forward traverse canonical and non-canonical routes", async ({ page }) => {
  await page.goto("/?fixture=1#/agents");
  for (const [incoming, canonical] of [
    ["#/project/fixture:project-alpha", "#/project/fixture%3Aproject-alpha"],
    ["#/unknown", "#/workspace"],
  ]) {
    await page.evaluate(hash => { location.hash = hash; }, incoming);
    await expect(page).toHaveURL(new RegExp(canonical.replaceAll("?", "\\?" ) + "$"));
    await page.goBack();
    await expect(page).toHaveURL(/#\/agents$/);
    await page.goForward();
    await expect(page).toHaveURL(new RegExp(canonical + "$"));
    await page.getByRole("navigation", { name: "Primary views" }).getByRole("link", { name: /^Local agents/ }).click();
    await expect(page).toHaveURL(/#\/agents$/);
  }
  // The old project review hash redirects to the Review view, so it is read back as that route.
  const landed = (route: string) => (route.includes("/review/") ? "#/review\\?task=fixture%3Atask-auth-1" : route.replaceAll("?", "\\?"));
  for (const route of censusRoutes) {
    await page.evaluate(hash => { location.hash = hash; }, route);
    await expect(page).toHaveURL(new RegExp(landed(route) + "$"));
  }
  for (const route of [...censusRoutes].reverse().slice(1)) {
    await page.goBack();
    await expect(page).toHaveURL(new RegExp(landed(route) + "$"));
  }
  for (const route of censusRoutes.slice(1)) {
    await page.goForward();
    await expect(page).toHaveURL(new RegExp(landed(route) + "$"));
  }
});


test("keyboard Tab census, reverse traversal and skip link", async ({ page }) => {
  for (const width of [760, 900, 1280]) {
    await page.setViewportSize({ width, height: width === 760 ? 600 : 800 });
    await page.goto("/?fixture=1#/workspace");
    await expect(page.getByRole("heading", { name: "Orchestrator Workspace", exact: true })).toBeVisible();
    const stops: number[] = [];
    const identity = () => page.evaluate(() => Array.from(document.querySelectorAll("*")).indexOf(document.activeElement!));
    for (let i = 0; i < 150; i++) {
      await page.keyboard.press("Tab");
      const id = await identity();
      if (stops.length && id === stops[0]) break;
      // Chrome can focus the browser chrome between document cycles.
      if (await page.evaluate(() => document.activeElement === document.body)) continue;
      expect(stops).not.toContain(id);
      stops.push(id);
    }
    expect(stops.length).toBeGreaterThan(10);
    expect(stops.length).toBeLessThan(150);
    await page.keyboard.press("Shift+Tab");
    if (await page.evaluate(() => document.activeElement === document.body)) await page.keyboard.press("Shift+Tab");
    expect(await identity()).toBe(stops.at(-1));
    console.log(JSON.stringify({ keyboardWidth: width, tabStops: stops.length }));
    await page.getByRole("link", { name: "Skip to main content" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("#shell-main")).toBeFocused();
    await page.getByRole("navigation", { name: "Primary views" }).getByRole("link", { name: /^Local agents/ }).focus();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/#\/agents$/);
  }
});

test("focused main stays below the connection banner at 760x700", async ({ page }) => {
  await page.setViewportSize({ width: 760, height: 700 });
  await page.goto("/#/workspace");

  const skipLink = page.getByRole("link", { name: "Skip to main content" });
  await skipLink.focus();
  await page.keyboard.press("Enter");
  const main = page.locator("#shell-main");
  await expect(main).toBeFocused();
  const geometry = await page.evaluate(() => {
    const banner = document.querySelector<HTMLElement>(".shell-strip");
    const focusedMain = document.querySelector<HTMLElement>("#shell-main");
    if (!banner || !focusedMain) throw new Error("shell banner or main region is missing");
    return {
      bannerBottom: banner.getBoundingClientRect().bottom,
      mainTop: focusedMain.getBoundingClientRect().top,
    };
  });
  expect(geometry.mainTop, "focused main is not obscured by the connection banner").toBeGreaterThanOrEqual(
    geometry.bannerBottom,
  );
});

// DPES-1102: sidebar resizing and window bounds. The window can be as small as 760x600 (tauri.conf.json) and as
// wide as an ultrawide display. The shell fills the window without horizontal scrolling at either sidebar bound
// or when collapsed.
const windowSizes = [
  { width: 760, height: 600 },
  { width: 1280, height: 800 },
  { width: 1800, height: 900 },
  { width: 2560, height: 1080 },
  { width: 3440, height: 1440 },
] as const;
const sidebarStates = ["min", "max", "collapsed"] as const;

async function horizontalOverflow(page: Page) {
  return page.evaluate(() =>
    [".shell", ".shell-body", ".shell-sidebar", ".shell-topbar", ".shell-main", ".shell-content", ".shell-activity"]
      .map((selector) => document.querySelector<HTMLElement>(selector))
      .filter((element): element is HTMLElement => element !== null)
      // scrollWidth ignores clipping; a clipped box (the collapsed 0 px sidebar) cannot scroll or show overflow.
      .filter((element) => !["hidden", "clip"].includes(getComputedStyle(element).overflowX))
      .map((element) => ({ selector: element.className, overflow: element.scrollWidth - element.clientWidth }))
      .concat([{ selector: "document", overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth }]),
  );
}

for (const size of windowSizes) {
  for (const state of sidebarStates) {
    test(`the shell fills ${size.width}x${size.height} without horizontal overflow with the sidebar ${state}`, async ({ page }) => {
      await page.setViewportSize(size);
      await page.goto("/?fixture=1#/workspace");
      await expect(page.getByTestId("fixture-banner")).toBeVisible();

      // 760 px and below the sidebar is a full-width block with no splitter; the state does not apply.
      if (size.width > 760) {
        const splitter = page.getByRole("separator", { name: "Resize sidebar" });
        await splitter.focus();
        await page.keyboard.press(state === "min" ? "Home" : state === "max" ? "End" : "Enter");
      }

      expect(await page.locator(".shell").boundingBox()).toMatchObject({ x: 0, width: size.width });
      for (const { selector, overflow } of await horizontalOverflow(page)) {
        expect(overflow, `${selector} scrolls horizontally`).toBeLessThanOrEqual(1);
      }
    });
  }
}

test("a dragged sidebar width is clamped to 40vw at the minimum window width and survives a reload", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/?fixture=1#/workspace");
  await page.getByRole("separator", { name: "Resize sidebar" }).focus();
  await page.keyboard.press("End");
  const sidebar = page.getByTestId("shell-sidebar");
  expect((await sidebar.boundingBox())?.width).toBeCloseTo(480, 0);

  // Narrow window: the saved 480 px must not take more than 40vw (304 px at 761 px wide).
  await page.setViewportSize({ width: 761, height: 600 });
  expect((await sidebar.boundingBox())?.width).toBeLessThanOrEqual(761 * 0.4 + 1);

  await page.setViewportSize({ width: 1280, height: 800 });
  await page.reload();
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  expect((await sidebar.boundingBox())?.width).toBeCloseTo(480, 0);
});

test("dragging the splitter resizes the sidebar and the toggle collapses it out of the tab order", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/?fixture=1#/workspace");
  const sidebar = page.getByTestId("shell-sidebar");
  const splitter = page.getByRole("separator", { name: "Resize sidebar" });
  const box = await splitter.boundingBox();
  if (!box) throw new Error("splitter has no box");
  const startX = box.x + box.width / 2;
  const startY = box.y + 200;
  await page.mouse.move(startX, startY);
  await page.mouse.down();
  await page.mouse.move(startX + 60, startY, { steps: 5 });
  await page.mouse.up();
  expect((await sidebar.boundingBox())?.width).toBeCloseTo(274, 0);

  await page.getByRole("button", { name: "Collapse sidebar" }).click();
  await expect(sidebar).toBeHidden();
  await page.getByRole("button", { name: "Expand sidebar" }).click();
  await expect(sidebar).toBeVisible();
});

test("workstream rows stay inside the page and titles wrap at words, at 960 and 760 px", async ({ page }) => {
  await page.goto("/?fixture=1#/workstreams");
  for (const width of [960, 760]) {
    await page.setViewportSize({ width, height: viewport.height });
    await expect(page.getByTestId("ws-row").first()).toBeVisible();
    const list = await page.locator(".ws-items").first().boundingBox();
    expect(list, "the row list is laid out").toBeTruthy();
    const rights = await page.getByTestId("ws-row").evaluateAll((els) => els.map((el) => el.getBoundingClientRect().right));
    for (const right of rights) {
      expect(right, `a row stays inside the list at ${width} px`).toBeLessThanOrEqual(list!.x + list!.width + 1);
    }
    const titleLine = parseFloat(await page.locator(".ws-row-name").first().evaluate((el) => getComputedStyle(el).lineHeight));
    const titles = await page.locator(".ws-row-name").evaluateAll((els) => els.map((el) => el.getBoundingClientRect().height));
    for (const height of titles) {
      expect(height, `a row title wraps at words, not per letter, at ${width} px`).toBeLessThanOrEqual(titleLine * 3);
    }
    expect(
      await page.getByTestId("workstreams-view").evaluate((el) => el.scrollWidth <= el.clientWidth),
      `the workstreams page does not scroll sideways at ${width} px`,
    ).toBe(true);
  }
});

test("agents rows stay inside the page at 960 and 760 px, and a task opens as its own view", async ({ page }) => {
  await page.goto("/?fixture=1#/agents");
  for (const width of [960, 760]) {
    await page.setViewportSize({ width, height: viewport.height });
    await expect(page.getByTestId("agents-row").first()).toBeVisible();
    const list = await page.getByTestId("agents-view").locator(".ws-items").first().boundingBox();
    expect(list, "the row list is laid out").toBeTruthy();
    const rights = await page.getByTestId("agents-row").evaluateAll((els) => els.map((el) => el.getBoundingClientRect().right));
    for (const right of rights) {
      expect(right, `a row stays inside the list at ${width} px`).toBeLessThanOrEqual(list!.x + list!.width + 1);
    }
    expect(
      await page.getByTestId("agents-view").evaluate((el) => el.scrollWidth <= el.clientWidth),
      `the agents page does not scroll sideways at ${width} px`,
    ).toBe(true);
  }
  await page.getByTestId("agents-row").first().click();
  await expect(page).toHaveURL(/#\/agents\?task=/);
  await expect(page.getByTestId("agents-detail")).toBeVisible();
  await expect(page.getByTestId("agents-row")).toHaveCount(0);
  await page.locator(".ws-back").click();
  await expect(page).toHaveURL(/#\/agents$/);
});

// DPES-1105: the Workspace activity box has its own 324 px column beside the conversation (a 300 px card and a
// 24 px gutter) at 961 px and up. The conversation must stop short of the card, and the column stays reserved
// whether the card is open or collapsed, so the conversation width never changes.
const ACTIVITY_GAP = 24;
for (const [width, height] of [
  [1440, 900],
  [1920, 1080],
] as const) {
  test(`workspace activity has its own column at ${width} CSS px: the conversation stops short of the open card`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await page.goto("/?fixture=1#/workspace");
    await expect(page.getByTestId("fixture-banner")).toBeVisible();
    await expect(page.locator(".ws-head").getByRole("button", { name: /Choose conversation target/ })).toBeVisible();

    const conversation = page.locator(".ws-conversation");
    const conversationBox = async () => (await conversation.boundingBox())!;
    const trigger = page.getByTestId("workspace-activity").getByRole("button", { name: /^Workspace activity/ });
    const card = page.getByTestId("activity-card");
    await expect(trigger, "open on load").toHaveAttribute("aria-expanded", "true");
    await expect(card).toBeVisible();
    const openBox = await conversationBox();
    const cardBox = (await card.boundingBox())!;
    expect(openBox.x + openBox.width, "conversation right edge vs activity card left edge").toBeLessThanOrEqual(cardBox.x - ACTIVITY_GAP);

    await trigger.click();
    await expect(trigger).toHaveAttribute("aria-expanded", "false");
    const collapsedBox = await conversationBox();
    expect(collapsedBox.width, "column stays reserved: the conversation width is the same collapsed").toBeCloseTo(openBox.width, 0);

    const parts = await page.locator(".ws-conversation > *, .ws-log > *, .ws-composer-row > *").evaluateAll((els) =>
      els.map((el) => {
        const r = el.getBoundingClientRect();
        return { right: r.right, bottom: r.bottom, left: r.left, top: r.top };
      }),
    );
    expect(parts.length, "conversation parts measured").toBeGreaterThan(0);
    for (const part of parts) {
      const overlapsCard =
        part.left < cardBox.x + cardBox.width && part.right > cardBox.x && part.top < cardBox.y + cardBox.height && part.bottom > cardBox.y;
      expect(overlapsCard, "a conversation part runs under the activity card").toBe(false);
    }
  });
}

test("the activity box opens expanded, with System Usage expanded, on every load of the Workspace", async ({ page }) => {
  await openFixture(page, 1440);
  const trigger = page.getByTestId("workspace-activity").getByRole("button", { name: /^Workspace activity/ });
  await expect(trigger).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByTestId("resource-strip")).toHaveAttribute("open", "");
  await trigger.click();
  await expect(trigger).toHaveAttribute("aria-expanded", "false");
  await page.reload();
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  await expect(trigger, "not remembered between loads").toHaveAttribute("aria-expanded", "true");
  await expect(page.getByTestId("resource-strip")).toHaveAttribute("open", "");
});

for (const [width, side] of [
  [1150, "beside"],
  [961, "beside"],
  [960, "above"],
  [761, "above"],
] as const) {
  test(`the activity box sits ${side} the conversation at ${width} CSS px, without horizontal overflow`, async ({ page }) => {
    await openFixture(page, width);
    const activity = (await page.getByTestId("shell-activity").boundingBox())!;
    const main = (await page.locator("#shell-main").boundingBox())!;
    if (side === "beside") expect(activity.x, "activity starts where main ends").toBeGreaterThanOrEqual(main.x + main.width - 1);
    else expect(activity.y + activity.height, "activity ends above main").toBeLessThanOrEqual(main.y + 1);
    expect((await horizontalOverflow(page)).filter((row) => row.overflow > 0)).toEqual([]);
  });
}

// The box grows with its content and shows no scrollbar until it needs more than 90% of the height the column has
// (the visible height of main, which shares the column's grid row). Past that its card scrolls inside itself.
test("the activity box has no scrollbar while it fits, and scrolls inside at 90% of the column when it does not", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/?fixture=1#/workspace");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  const measure = () =>
    page.evaluate(() => {
      const card = document.querySelector<HTMLElement>('[data-testid="activity-card"]')!;
      const box = document.querySelector<HTMLElement>('[data-testid="shell-activity"]')!.getBoundingClientRect();
      const main = document.querySelector<HTMLElement>("#shell-main")!.getBoundingClientRect();
      const conversation = document.querySelector<HTMLElement>(".ws-conversation")!.getBoundingClientRect();
      return {
        scrolls: card.scrollHeight > card.clientHeight + 1,
        height: box.height,
        available: main.height,
        conversationWidth: conversation.width,
        pageScrollsX: document.documentElement.scrollWidth > document.documentElement.clientWidth,
      };
    });

  const tall = await measure();
  expect(tall.scrolls, "content fits in a tall window").toBe(false);
  expect(tall.height).toBeLessThanOrEqual(0.9 * tall.available);

  await page.setViewportSize({ width: 1440, height: 500 });
  const short = await measure();
  expect(short.scrolls, "content overflows in a short window").toBe(true);
  expect(short.height, "capped at 90% of the available height").toBeLessThanOrEqual(0.9 * short.available + 1);
  expect(short.height, "and uses all of that 90%").toBeGreaterThanOrEqual(0.9 * short.available - 2);
  expect(short.conversationWidth, "no layout shift in the conversation column").toBeCloseTo(tall.conversationWidth, 0);
  expect(short.pageScrollsX).toBe(false);

  // Collapsing the card leaves the trigger alone, with no scrollbar.
  await page.getByTestId("workspace-activity").getByRole("button", { name: /^Workspace activity/ }).click();
  expect((await measure()).scrolls).toBe(false);
});

test("the model chip's label and badge are whole and on one line before the send button, at 960 CSS px", async ({ page }) => {
  await openFixture(page, 960);
  const chip = page.locator(".ws-model-root > .ws-chip-button");
  const label = chip.locator(":scope > span").first();
  const badge = chip.locator(".ui-badge");
  await expect(chip).toContainText("Codex · default · medium");
  for (const [name, part] of [
    ["label", label],
    ["badge", badge],
  ] as const) {
    expect(await part.evaluate((el) => el.scrollWidth <= el.clientWidth), `${name} is not clipped`).toBe(true);
    expect((await part.boundingBox())!.height, `${name} is one line`).toBeLessThan(24);
  }
  const chipBox = (await chip.boundingBox())!;
  const sendBox = (await page.locator(".ws-composer .ws-send").boundingBox())!;
  expect(chipBox.x + chipBox.width, "the chip ends before the send button").toBeLessThanOrEqual(sendBox.x);
});

test.describe("connection strip collapse (DPES-1105)", () => {
  for (const width of [1440, 960, 760]) {
    test(`collapsing the strip shortens it and moves the content up at ${width} CSS px`, async ({ page }) => {
      await page.setViewportSize({ width, height: 900 });
      await page.goto("/?fixture=1#/workspace");
      await expect(page.getByTestId("fixture-banner")).toBeVisible();
      const strip = page.getByTestId("shell-connection");
      const content = page.locator("#shell-main");
      const measure = async () => ({
        strip: (await strip.boundingBox())!.height,
        content: (await content.boundingBox())!.y,
      });

      const expanded = await measure();
      await page.getByRole("button", { name: "Collapse connection details" }).click();
      await expect(page.getByRole("button", { name: "Expand connection details" })).toHaveAttribute("aria-expanded", "false");
      const collapsed = await measure();

      expect(collapsed.strip, "collapsed strip height").toBeLessThan(expanded.strip);
      expect(collapsed.content, "content top after collapse").toBeLessThan(expanded.content);
      expect(
        Math.abs(expanded.content - collapsed.content - (expanded.strip - collapsed.strip)),
        "content moves up by the height the strip gave back",
      ).toBeLessThan(1);
    });
  }

  test("the sidebar still spans the full window height with the strip collapsed at 1440 CSS px", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/?fixture=1#/workspace");
    await page.getByRole("button", { name: "Collapse connection details" }).click();
    const sidebar = (await page.getByTestId("shell-sidebar").boundingBox())!;
    expect(sidebar.y, "sidebar top").toBeCloseTo(0, 0);
    expect(sidebar.y + sidebar.height, "sidebar bottom").toBeCloseTo(900, 0);
  });
});

test("splitter and toggle colors resolve from theme tokens in light and dark", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/?fixture=1#/workspace");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  const splitter = page.getByRole("separator", { name: "Resize sidebar" });

  async function colors(theme: "light" | "dark") {
    await page.evaluate((value) => document.documentElement.setAttribute("data-theme", value), theme);
    await splitter.focus();
    return page.evaluate(() => {
      const token = (name: string) => {
        const probe = document.createElement("span");
        probe.style.color = `var(${name})`;
        document.body.append(probe);
        const resolved = getComputedStyle(probe).color;
        probe.remove();
        return resolved;
      };
      const handle = document.querySelector<HTMLElement>(".shell-splitter")!;
      const toggle = getComputedStyle(document.querySelector<HTMLElement>(".shell-splitter-toggle")!);
      return {
        actual: {
          toggleBorder: toggle.borderTopColor,
          toggleBackground: toggle.backgroundColor,
          toggleText: toggle.color,
          handleOutline: getComputedStyle(handle).outlineColor,
          handleBar: getComputedStyle(handle, "::after").backgroundColor,
        },
        expected: {
          toggleBorder: token("--line"),
          toggleBackground: token("--panel"),
          toggleText: token("--muted"),
          handleOutline: token("--blue"),
          handleBar: token("--blue"),
        },
      };
    });
  }

  const light = await colors("light");
  const dark = await colors("dark");
  expect(light.actual).toEqual(light.expected);
  expect(dark.actual).toEqual(dark.expected);
  for (const key of Object.keys(light.actual) as Array<keyof typeof light.actual>) {
    expect(dark.actual[key], key).not.toBe(light.actual[key]);
  }
});

test("app version stays visible in the bottom-left corner across expanded, collapsed, and narrow layouts", async ({ page }) => {
  const expectBottomLeft = async (viewportHeight: number) => {
    const version = page.getByTestId("shell-version");
    await expect(version).toBeVisible();
    await expect(version).toHaveText(`v${pkg.version}`);
    const box = (await version.boundingBox())!;
    const shell = (await page.locator(".shell").boundingBox())!;
    expect(box.x - shell.x, "version near left edge of shell").toBeGreaterThanOrEqual(0);
    expect(box.x - shell.x, "version within left corner").toBeLessThanOrEqual(32);
    expect(box.y + box.height, "version inside viewport bottom").toBeLessThanOrEqual(viewportHeight);
    expect(viewportHeight - (box.y + box.height), "version pinned near viewport bottom").toBeLessThanOrEqual(24);
  };

  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/?fixture=1#/workspace");
  await expect(page.getByTestId("fixture-banner")).toBeVisible();
  await expectBottomLeft(800);

  await page.getByRole("button", { name: "Collapse sidebar" }).click();
  await expect(page.getByTestId("shell-sidebar")).toBeHidden();
  await expectBottomLeft(800);

  await page.setViewportSize({ width: 760, height: 600 });
  await expectBottomLeft(600);
});
