// Drives the packaged desktop app's Settings > Repositories page over the WebView2 DevTools port.
// Real mouse and keyboard input events go to the real webview. Prints one JSON object on stdout.
// Modes (exactly one): --read-home | --set-home <path> | --click
// Common: --port N, --timeout-ms N (click settle bound), --shot <png> (page screenshot once the action settles),
//         --shot-opening <png> (page screenshot the first time the startup text shows)
const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i === -1 ? fallback : (args[i + 1] ?? true);
};
const port = Number(opt("port", 9333));
const timeoutMs = Number(opt("timeout-ms", 70000));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function connect() {
  for (let i = 0; i < 120; i++) {
    try {
      const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
      const page = targets.find((t) => t.type === "page");
      if (page) return page.webSocketDebuggerUrl;
    } catch {}
    await sleep(500);
  }
  throw new Error("no DevTools page target");
}

const socket = new WebSocket(await connect());
await new Promise((resolve, reject) => {
  socket.onopen = resolve;
  socket.onerror = () => reject(new Error("websocket failed"));
});
let nextId = 0;
const pending = new Map();
socket.onmessage = (event) => {
  const message = JSON.parse(event.data);
  const waiter = pending.get(message.id);
  if (waiter) {
    pending.delete(message.id);
    message.error ? waiter.reject(new Error(message.error.message)) : waiter.resolve(message.result);
  }
};
const send = (method, params = {}) =>
  new Promise((resolve, reject) => {
    const id = ++nextId;
    pending.set(id, { resolve, reject });
    socket.send(JSON.stringify({ id, method, params }));
  });
const evaluate = async (expression) => {
  const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
  if (exceptionDetails) throw new Error(exceptionDetails.text + " " + (exceptionDetails.exception?.description ?? ""));
  return result.value;
};
const shot = async (path) => {
  if (typeof path !== "string") return;
  const { data } = await send("Page.captureScreenshot", { format: "png" });
  const { writeFileSync } = await import("node:fs");
  writeFileSync(path, Buffer.from(data, "base64"));
};

const ACTION = `(() => {
  const b = [...document.querySelectorAll("button")].find((x) => /^(Open WSL folder|Try again)$/.test(x.textContent.trim()));
  if (!b) return null;
  const row = b.closest(".settings-row");
  const r = b.getBoundingClientRect();
  return {
    label: b.textContent.trim(),
    busy: b.getAttribute("aria-disabled") === "true",
    status: [...row.querySelectorAll('[role="status"]')].map((n) => n.textContent.trim()).join(" | "),
    alert: [...row.querySelectorAll('[role="alert"]')].map((n) => n.textContent.trim()).join(" | "),
    x: r.left + r.width / 2, y: r.top + r.height / 2,
  };
})()`;
const HOME_FIELD = `(() => {
  const l = [...document.querySelectorAll("label")].find((x) => x.textContent.trim() === "Home directory");
  const i = l && document.getElementById(l.htmlFor);
  return i ? { value: i.value, disabled: i.disabled } : null;
})()`;

async function showSettingsPage() {
  const deadline = Date.now() + 90000;
  let lastHash = "";
  while (Date.now() < deadline) {
    lastHash = await evaluate("location.hash");
    if (!lastHash.startsWith("#/settings?page=repositories")) await evaluate('location.hash = "#/settings?page=repositories"');
    if ((await evaluate(HOME_FIELD)) && (await evaluate(ACTION))) return;
    await sleep(500);
  }
  throw new Error(`settings page did not show the home field and the action; hash ${lastHash}; body: ${(await evaluate("document.body.innerText")).slice(0, 400)}`);
}

async function click(x, y) {
  await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  await send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount: 1 });
  await send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount: 1 });
}

const out = { port, started_ms: Date.now() };
await send("Page.enable");
await showSettingsPage();
out.home_before = await evaluate(HOME_FIELD);
out.user_agent = await evaluate("navigator.userAgent");
out.location = await evaluate("location.href");

if (opt("read-home")) {
  out.mode = "read-home";
} else if (opt("set-home")) {
  out.mode = "set-home";
  const field = await evaluate(`(() => { const l = [...document.querySelectorAll("label")].find((x) => x.textContent.trim() === "Home directory"); const i = document.getElementById(l.htmlFor); i.focus(); i.select(); const r = i.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()`);
  await click(field.x, field.y);
  await evaluate(`document.getElementById([...document.querySelectorAll("label")].find((x) => x.textContent.trim() === "Home directory").htmlFor).select()`);
  await send("Input.insertText", { text: String(opt("set-home")) });
  const save = await evaluate(`(() => { const b = [...document.querySelectorAll("button")].find((x) => x.textContent.trim() === "Save changes"); if (!b) return null; const r = b.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()`);
  if (!save) throw new Error("no Save changes button");
  await click(save.x, save.y);
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline) {
    const text = await evaluate('[...document.querySelectorAll(\'[role="status"]\')].map((n) => n.textContent.trim()).join(" | ")');
    if (/Saved\./.test(text)) { out.save_result = text; break; }
    await sleep(100);
  }
  if (!out.save_result) throw new Error("save did not report Saved.");
} else if (opt("click")) {
  out.mode = "click";
  const before = await evaluate(ACTION);
  out.button_before = before.label;
  const timeline = [];
  let last = "";
  const t0 = Date.now();
  await click(before.x, before.y);
  out.click_ms = t0;
  const openingShot = opt("shot-opening");
  let shotTaken = false;
  while (Date.now() - t0 < timeoutMs) {
    const now = await evaluate(ACTION);
    const key = JSON.stringify([now.busy, now.status, now.alert, now.label]);
    if (key !== last) {
      timeline.push({ t_ms: Date.now() - t0, busy: now.busy, label: now.label, status: now.status, alert: now.alert });
      last = key;
      if (!shotTaken && /Opening\./.test(now.status)) { shotTaken = true; await shot(openingShot); }
    }
    if (!now.busy && (now.alert || /Asked Explorer/.test(now.status))) { out.settled_ms = Date.now() - t0; break; }
    await sleep(25);
  }
  out.timeline = timeline;
  out.settled = out.settled_ms !== undefined;
  out.button_after = (await evaluate(ACTION))?.label;
} else {
  throw new Error("pick --read-home, --set-home <path> or --click");
}
out.home_after = await evaluate(HOME_FIELD);
await shot(opt("shot"));
console.log(JSON.stringify(out));
socket.close();
