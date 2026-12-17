// Browser-tier regression for the floating phone mirror input path. Real
// page.mouse gestures run against the built SPA in Chromium and (opt-in via
// PW_WEBKIT=1) WebKit, the engine behind the macOS Tauri WKWebView, and the
// exact RemoteInputItem batches posted to /api/v1/remote/session/input are
// asserted so hover never presses and toolbar clicks reach device_action.
import { expect, test, type Page } from "@playwright/test";

type Item = { kind: string; mask?: number; down?: boolean; action?: number; x?: number; y?: number };

const session = {
  ok: true,
  active: true,
  phase: "streaming",
  session_id: "rs_e2e_android",
  peer_id: "d1",
  allow_control: true,
  codec: "zstd",
  rx_frames: 1,
  rx_bytes: 100,
  message: "streaming",
  timestamp_ms: 1,
};

async function mountMirror(page: Page): Promise<Item[][]> {
  const batches: Item[][] = [];
  await page.route("**/api/v1/remote/session/input", async (route) => {
    const body = route.request().postDataJSON() as { events?: Item[] };
    batches.push(body.events ?? []);
    await route.fulfill({ json: { ok: true, sent: body.events?.length ?? 0 } });
  });
  await page.route("**/api/v1/remote/session/audio", (route) =>
    route.fulfill({ json: { enabled: true, muted: false, available: true, backend: "e2e", frames_tx: 0, frames_rx: 0 } }),
  );
  await page.route("**/api/v1/remote/session", (route) => route.fulfill({ json: session }));
  await page.route("**/api/v1/remote/session/start", (route) => route.fulfill({ json: session }));
  await page.route("**/api/v1/screen/keyframe", (route) => route.fulfill({ json: { ok: true } }));
  await page.route("**/api/v1/screen/frame**", async (route) => {
    await new Promise((r) => setTimeout(r, 150));
    await route.fulfill({ status: 204, body: "" });
  });
  await page.goto("/next/#phone-mirror&peer=d1&name=E2E-Phone&attach=1");
  await expect(page.locator('[data-remote-canvas="1"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "返回", exact: true })).toBeEnabled();
  return batches;
}

async function canvasCenter(page: Page): Promise<{ x: number; y: number; w: number; h: number }> {
  const box = await page.locator('[data-remote-canvas="1"]').boundingBox();
  if (!box) throw new Error("canvas has no bounding box");
  return { x: box.x + box.width / 2, y: box.y + box.height / 2, w: box.width, h: box.height };
}

async function settle(page: Page) {
  // Two animation frames plus a short idle so rAF-coalesced moves flush.
  await page.evaluate(
    () => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(r, 50)))),
  );
}

function buttons(batches: Item[][]): Item[] {
  return batches.flat().filter((e) => e.kind === "button");
}

test.beforeEach(async ({ page }, info) => {
  info.annotations.push({ type: "browser", description: page.context().browser()?.browserType().name() ?? "?" });
});

test("mirror: plain hover only sends move, never a button press", async ({ page }) => {
  const batches = await mountMirror(page);
  const c = await canvasCenter(page);
  await page.mouse.move(c.x - c.w / 4, c.y - c.h / 4);
  for (let i = 0; i < 12; i += 1) {
    await page.mouse.move(c.x - c.w / 4 + i * 6, c.y - c.h / 4 + i * 9, { steps: 2 });
  }
  await settle(page);
  const flat = batches.flat();
  console.log(`[hover] ${JSON.stringify(batches)}`);
  expect(flat.length).toBeGreaterThan(0);
  expect(flat.every((e) => e.kind === "move")).toBe(true);
});

test("mirror: click sends exactly one left down/up pair and hover afterwards stays released", async ({ page }) => {
  const batches = await mountMirror(page);
  const c = await canvasCenter(page);
  await page.mouse.move(c.x, c.y);
  await page.mouse.down();
  await page.mouse.up();
  await settle(page);
  for (let i = 0; i < 8; i += 1) {
    await page.mouse.move(c.x + i * 7, c.y + i * 5);
  }
  await settle(page);
  console.log(`[click+hover] ${JSON.stringify(batches)}`);
  expect(buttons(batches)).toEqual([
    { kind: "button", mask: 1, down: true },
    { kind: "button", mask: 1, down: false },
  ]);
});

test("mirror: press-drag-release pairs the left button even when released outside the canvas", async ({ page }) => {
  const batches = await mountMirror(page);
  const c = await canvasCenter(page);
  await page.mouse.move(c.x, c.y);
  await page.mouse.down();
  await page.mouse.move(c.x, c.y + c.h / 3, { steps: 6 });
  // Leave the canvas (over the bottom toolbar) before releasing.
  await page.mouse.move(c.x, c.y + c.h / 2 + 20, { steps: 3 });
  await page.mouse.up();
  await settle(page);
  console.log(`[drag-out] ${JSON.stringify(batches)}`);
  const btn = buttons(batches);
  expect(btn[0]).toEqual({ kind: "button", mask: 1, down: true });
  expect(btn.at(-1)).toEqual({ kind: "button", mask: 1, down: false });
});

test("mirror: pointer event semantics during hover / press / release", async ({ page }) => {
  await mountMirror(page);
  await page.evaluate(() => {
    const log: string[] = [];
    (window as unknown as { __ptrLog: string[] }).__ptrLog = log;
    for (const type of ["pointerdown", "pointermove", "pointerup", "pointercancel", "lostpointercapture", "gotpointercapture"]) {
      window.addEventListener(
        type,
        (e) => {
          const p = e as PointerEvent;
          const t = p.target as Element | null;
          log.push(`${type}:${p.pointerType}:button=${p.button}:buttons=${p.buttons}:target=${t?.tagName ?? "?"}`);
        },
        { capture: true },
      );
    }
  });
  const c = await canvasCenter(page);
  await page.mouse.move(c.x, c.y);
  await page.mouse.move(c.x + 4, c.y + 4);
  await page.mouse.down();
  await page.mouse.move(c.x + 20, c.y + 40);
  await settle(page);
  await page.mouse.move(c.x + 30, c.y + 60);
  await settle(page);
  await page.mouse.up();
  await page.mouse.move(c.x + 34, c.y + 64);
  await settle(page);
  const log = await page.evaluate(() => (window as unknown as { __ptrLog: string[] }).__ptrLog);
  console.log(`[semantics] ${JSON.stringify(log)}`);
  expect(log.some((l) => l.startsWith("pointerdown:mouse:button=0:buttons=1"))).toBe(true);
  expect(log.some((l) => l.startsWith("pointerup:mouse:button=0:buttons=0"))).toBe(true);
  expect(log.filter((l) => l.startsWith("pointermove")).at(-1)).toContain("buttons=0");
});

// Emulates the WKWebView failure mode where the WebView swallows the mouseup of
// a press on the canvas (no `pointerup` reaches the page). Before the fix the
// phone kept the left button held, so every later hover became a drag.
for (const swallowLostCapture of [false, true]) {
  test(`mirror: a lost pointerup is closed before hover turns into a drag (lostpointercapture ${swallowLostCapture ? "also lost" : "delivered"})`, async ({ page }) => {
    const batches = await mountMirror(page);
    await page.evaluate((alsoLost) => {
      const swallow = (e: Event) => e.stopImmediatePropagation();
      window.addEventListener("pointerup", swallow, { capture: true, once: true });
      if (alsoLost) window.addEventListener("lostpointercapture", swallow, { capture: true, once: true });
    }, swallowLostCapture);
    const c = await canvasCenter(page);
    await page.mouse.move(c.x, c.y);
    await page.mouse.down();
    await page.mouse.up();
    await settle(page);
    for (let i = 1; i <= 6; i += 1) {
      await page.mouse.move(c.x + i * 9, c.y + i * 11);
    }
    await settle(page);
    console.log(`[lost-up alsoLostCapture=${swallowLostCapture}] ${JSON.stringify(batches)}`);
    const flat = batches.flat();
    const downIdx = flat.findIndex((e) => e.kind === "button" && e.down === true);
    const upIdx = flat.findIndex((e) => e.kind === "button" && e.down === false);
    expect(downIdx).toBeGreaterThanOrEqual(0);
    expect(upIdx).toBeGreaterThan(downIdx);
    // No hover move may reach the phone while the left button is still held:
    // everything between the down and the up stays at the press point.
    const press = flat[downIdx - 1];
    for (const e of flat.slice(downIdx + 1, upIdx)) {
      expect(e).toEqual({ kind: "move", x: press?.x, y: press?.y });
    }
    expect(buttons(batches)).toEqual([
      { kind: "button", mask: 1, down: true },
      { kind: "button", mask: 1, down: false },
    ]);

    // Toolbar keeps working after the lost release.
    await page.getByRole("button", { name: "主页", exact: true }).click();
    await expect.poll(() => batches.flat().filter((e) => e.kind === "device_action").map((e) => e.action)).toEqual([2]);
  });
}

test("mirror: canvas-only lost pointerup still closes via window mouseup fallback before hover", async ({ page }) => {
  const batches = await mountMirror(page);
  await page.evaluate(() => {
    const canvas = document.querySelector('[data-remote-canvas="1"]');
    canvas?.addEventListener("pointerup", (e) => e.stopImmediatePropagation(), { capture: true, once: true });
    canvas?.addEventListener("lostpointercapture", (e) => e.stopImmediatePropagation(), { capture: true, once: true });
  });
  const c = await canvasCenter(page);
  await page.mouse.move(c.x, c.y);
  await page.mouse.down();
  await page.mouse.up();
  await settle(page);
  await page.mouse.move(c.x + 15, c.y + 15);
  await settle(page);
  expect(buttons(batches)).toEqual([
    { kind: "button", mask: 1, down: true },
    { kind: "button", mask: 1, down: false },
  ]);
});

test("mirror: bottom toolbar buttons send device_action via real mouse clicks", async ({ page }) => {
  const batches = await mountMirror(page);
  // Focus the stage first (as a user would by clicking the phone), then use
  // the toolbar with real mouse clicks.
  const c = await canvasCenter(page);
  await page.mouse.click(c.x, c.y);
  await settle(page);
  for (const [name, action] of [
    ["返回", 1],
    ["主页", 2],
    ["最近应用", 3],
    ["音量加", 7],
  ] as const) {
    const box = await page.getByRole("button", { name, exact: true }).boundingBox();
    if (!box) throw new Error(`no box for ${name}`);
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2, { steps: 3 });
    await page.mouse.down();
    await page.mouse.up();
    await settle(page);
    await expect
      .poll(() => batches.flat().filter((e) => e.kind === "device_action").map((e) => e.action))
      .toContain(action);
  }
  console.log(`[toolbar] ${JSON.stringify(batches)}`);
  const btn = buttons(batches);
  expect(btn).toEqual([
    { kind: "button", mask: 1, down: true },
    { kind: "button", mask: 1, down: false },
  ]);
});

test("mirror: chorded left+right press keeps left held across right release when shortcuts off", async ({ page }) => {
  const batches = await mountMirror(page);
  await page.getByRole("button", { name: "切换 scrcpy 快捷键模式" }).click();
  const c = await canvasCenter(page);
  await page.mouse.move(c.x, c.y);
  await page.mouse.down({ button: "left" });
  await page.mouse.down({ button: "right" });
  await page.mouse.up({ button: "right" });
  await settle(page);
  // Left is still held; moving and releasing left closes bit 1 after bit 2.
  await page.mouse.move(c.x + 12, c.y + 16);
  await page.mouse.up({ button: "left" });
  await settle(page);
  expect(buttons(batches)).toEqual([
    { kind: "button", mask: 1, down: true },
    { kind: "button", mask: 2, down: true },
    { kind: "button", mask: 2, down: false },
    { kind: "button", mask: 1, down: false },
  ]);
});

test("mirror: scrcpy right-click keeps IME focus, compositionend during press keeps canvas focus, and toolbar has no tabindex trap", async ({ page }) => {
  const batches = await mountMirror(page);
  const c = await canvasCenter(page);
  // Focus IME bridge via normal left click.
  await page.mouse.click(c.x, c.y);
  await settle(page);
  expect(await page.evaluate(() => document.activeElement?.getAttribute("data-ime-bridge"))).toBe("1");

  // scrcpy right-click sends BACK without stealing focus from IME bridge onto canvas.
  await page.mouse.click(c.x, c.y, { button: "right" });
  await settle(page);
  expect(batches.flat().some((e) => e.kind === "device_action" && e.action === 1)).toBe(true);
  expect(await page.evaluate(() => document.activeElement?.getAttribute("data-ime-bridge"))).toBe("1");

  // P1-6: compositionend while left mouse press is held does not steal focus away from canvas.
  await page.mouse.move(c.x, c.y);
  await page.mouse.down({ button: "left" });
  expect(await page.evaluate(() => document.activeElement?.getAttribute("data-remote-canvas"))).toBe("1");
  await page.evaluate(() => {
    const ime = document.querySelector('[data-ime-bridge="1"]') as HTMLTextAreaElement | null;
    ime?.dispatchEvent(new CompositionEvent("compositionend", { data: "保持" }));
  });
  await settle(page);
  expect(await page.evaluate(() => document.activeElement?.getAttribute("data-remote-canvas"))).toBe("1");
  await page.mouse.up({ button: "left" });
  await settle(page);
  expect(await page.evaluate(() => document.activeElement?.getAttribute("data-ime-bridge"))).toBe("1");

  // P2-5: bottom toolbar container has no tabindex="-1" focus trap.
  const hasTabIndex = await page.getByRole("toolbar", { name: "手机硬件与导航按键" }).getAttribute("tabindex");
  expect(hasTabIndex).toBeNull();
});

test("mirror: narrow portrait header keeps drag region, Pin, More popover, Close unclipped and text popover emits text", async ({ page }) => {
  await page.setViewportSize({ width: 280, height: 640 });
  const batches = await mountMirror(page);

  const headerBox = await page.locator("header").boundingBox();
  const dragBox = await page.locator("header [data-tauri-drag-region]").first().boundingBox();
  const moreBtn = page.getByTestId("mirror-more-btn");
  const closeBtn = page.getByTestId("mirror-close-btn");
  expect(headerBox).not.toBeNull();
  expect(dragBox).not.toBeNull();
  expect(dragBox!.width).toBeGreaterThanOrEqual(64);
  const moreBox = await moreBtn.boundingBox();
  const closeBox = await closeBtn.boundingBox();
  expect(moreBox!.x + moreBox!.width).toBeLessThanOrEqual(280);
  expect(closeBox!.x + closeBox!.width).toBeLessThanOrEqual(280);

  await moreBtn.click();
  await expect(page.getByTestId("mirror-more-popover")).toBeVisible();
  const input = page.getByPlaceholder("输入中文或 Emoji…");
  await input.fill("你好📱");
  await page.getByTestId("mirror-more-popover").getByRole("button", { name: "发送", exact: true }).click();
  await expect
    .poll(() => batches.flat().some((e) => (e as { kind: string; text?: string }).kind === "text" && (e as { text?: string }).text === "你好📱"))
    .toBe(true);
});
