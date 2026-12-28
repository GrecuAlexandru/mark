// Protocol v1. Persist validated notes and explicitly requested review captures.
import { chromium } from "playwright-core";
import { rename, writeFile, unlink, stat } from "node:fs/promises";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { once } from "node:events";
import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";
import { demoProbe, noteProbe } from "./probe.mjs";
import { capture, layout, observe, syncTheme, viewports } from "./visual.mjs";

// Playwright errors can include preview HTML, private selectors, console
// output or the URL of a disposable server. Only return fixed diagnoses.
class ReviewError extends Error {}
async function stage(message, action) {
  try {
    return await action();
  } catch (error) {
    if (error instanceof ReviewError) throw error;
    throw new ReviewError(message);
  }
}

const lines = createInterface({ input: process.stdin });
const send = (type, fields = {}) =>
  process.stdout.write(JSON.stringify({ v: 1, type, ...fields }) + "\n");
let closing = false,
  browser,
  stopping,
  pending;
function stopBrowser() {
  if (browser) {
    stopping ??= browser.close().catch(() => {
      process.exitCode = 1;
    });
  }
  return stopping;
}
function close() {
  if (closing) return;
  closing = true;
  pending?.(false);
  void stopBrowser();
  lines.close();
  process.stdin.pause();
}
process.on("SIGTERM", close);
process.on("SIGINT", close);
process.stdout.on("error", close);
lines.once("close", close);

async function start(cfg) {
  const { urls, controller, smoke, visual } = cfg;
  assert.equal(cfg.v, 1);
  if (visual) assert(!smoke && !cfg.probe && !cfg.evidence);
  const origins = new Set([controller, ...urls].map((u) => new URL(u).origin));
  assert.equal(origins.size, 3);
  assert([...origins].every((o) => /^http:\/\/127\.0\.0\.1:\d+$/.test(o)));
  browser = await stage(
    "Chromium could not start. Check the browser runtime and sandbox.",
    () =>
      chromium.launch({
        channel: "chromium",
        headless: !!visual || smoke,
        chromiumSandbox: true,
        args: [
          "--disable-background-networking",
          "--disable-sync",
          "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
        ],
      }),
  );
  if (closing) return;
  browser.once("disconnected", close);
  if (!visual) return review(cfg, origins);
  const checks = [];
  for (const viewport of viewports) {
    if (closing) return;
    checks.push(await review(cfg, origins, viewport));
  }
  if (!closing) send("visual", { ids: cfg.ids, checks });
}

async function review(cfg, origins, viewport) {
  const { urls, ids, title, controller, smoke, demo, heading, ready } = cfg;
  const context = await browser.newContext({
    viewport: viewport?.size ?? (smoke ? { width: 1540, height: 940 } : null),
    acceptDownloads: false,
    serviceWorkers: "block",
    colorScheme: "light",
    reducedMotion: "no-preference",
  });
  const previews = new Set(urls.map((url) => url.split("#")[0]));
  await context.route("**/*", (route) => {
    const req = route.request();
    const origin = new URL(req.url()).origin;
    if (!origins.has(origin)) return route.abort();
    if (viewport && !["GET", "HEAD"].includes(req.method()))
      return route.abort();
    if (req.isNavigationRequest()) {
      // Playwright may see the initial request for a popup before a frame
      // exists. There is no legitimate navigation to an unknown surface.
      let owner;
      try {
        owner = req.frame();
      } catch {
        return route.abort();
      }
      if (owner.page() !== page) return route.abort();
      if (owner === page.mainFrame()) {
        if (req.url() !== controller) return route.abort();
      } else if (viewport && !previews.has(req.url().split("#")[0])) {
        return route.abort();
      }
    }
    return route.continue();
  });
  await context.routeWebSocket("**/*", (socket) => {
    if (origins.has(new URL(socket.url()).origin.replace(/^ws:/, "http:")))
      socket.connectToServer();
    else void socket.close();
  });
  const page = await context.newPage();
  if (!viewport) page.once("close", close);
  context.on("page", (popup) => {
    if (popup !== page) void popup.close();
  });
  let errors = 0;
  if (smoke) page.on("pageerror", () => errors++);
  page.setDefaultTimeout(20000);
  function binding(name, fn) {
    if (viewport && name !== "markConfig") return;
    return page.exposeBinding(name, ({ frame }, ...args) => {
      if (frame !== page.mainFrame() || frame.url() !== controller)
        throw Error("Controller only");
      return fn(...args);
    });
  }
  await binding("markConfig", async () => {
    if (viewport) await page.evaluate(layout);
    return {
      urls,
      ids,
      title,
      evidence: !!cfg.evidence,
      attached:
        !!cfg.evidence &&
        (await stat(join(cfg.evidence, "pair.png"))
          .then((s) => s.isFile())
          .catch(() => false)),
    };
  });
  if (cfg.evidence) {
    await binding("markAttach", async (attach) => {
      const file = join(cfg.evidence, "pair.png");
      if (!attach) {
        await unlink(file);
        return;
      }
      const bytes = await page.locator("main").screenshot({ timeout: 8000 });
      assert(bytes.length <= 5_000_000, "Capture too large");
      const draft = join(cfg.evidence, randomUUID() + ".png");
      await writeFile(draft, bytes, { mode: 0o600, flag: "wx" });
      await rename(draft, file);
    });
  }
  let dark = false;
  async function applyTheme() {
    if (!cfg.dark) return;
    // Both sides share one real pointer during an automated check.
    const [selector, expected] = dark
      ? [cfg.dark, cfg.light]
      : [cfg.light, cfg.dark];
    for (const [i, frame] of frames.entries()) {
      await stage(
        "Preview " + "AB"[i] +
          " could not switch themes. Select one enabled button outside a form.",
        () => syncTheme(frame, selector, expected, !viewport),
      );
    }
  }
  async function setMedia(value, reduce) {
    dark = value;
    await page.emulateMedia({
      colorScheme: dark ? "dark" : "light",
      reducedMotion: reduce ? "reduce" : "no-preference",
    });
    await applyTheme();
  }
  await binding("markMedia", setMedia);
  const frames = ["A", "B"].map((side) =>
    page.frameLocator("#" + side + " iframe"),
  );
  await binding("markInspect", async ({ side, x, y }) => {
    const i = ["A", "B"].indexOf(side);
    const info = await frames[i].locator("html").evaluate(
      (_, { x, y }) => {
        const el = document.elementFromPoint(x, y);
        if (!el) throw Error("Point outside preview");
        const label =
          el.getAttribute("aria-label") || el.getAttribute("role") || "";
        return {
          element: (el.localName + " " + label).trim().slice(0, 100),
          width: innerWidth,
          height: innerHeight,
          url: location.href,
        };
      },
      { x, y },
    );
    assert.equal(info.url, urls[i]);
    delete info.url;
    return { side, x, y, ...info };
  });
  await binding("markNote", async (note) => {
    assert(!pending);
    const saved = new Promise((resolve) => {
      pending = resolve;
    });
    send("note", { note });
    if (!(await saved)) throw Error("Note rejected");
  });
  if (!viewport)
    lines.on("line", (line) => {
      const reply = JSON.parse(line);
      if (reply.v === 1 && reply.type === "saved") {
        const resolve = pending;
        pending = undefined;
        resolve?.(reply.ok);
      }
    });
  let verified = false;
  async function checkSide(frame, i) {
    const marker = frame.locator(ready || "body").first();
    const h = heading && frame.locator(heading).first();
    await marker.waitFor({
      state: "attached",
      timeout: verified ? 5000 : 90000,
    });
    // A server-rendered default can appear before hydration. Wait for
    // the route and ready marker together without reading private text
    // back into the bridge process.
    for (let attempt = 0; attempt < 100; attempt++) {
      const settled = await marker.evaluate(
        (el, url) =>
          location.href === url &&
          document.readyState !== "loading" &&
          !el.closest('[aria-busy="true" i]'),
        urls[i],
      );
      if (settled && !h) return;
      if (
        settled &&
        await h.evaluate(
          (el, value) => el.innerText.trim().toLowerCase() === value.toLowerCase(),
          title,
        )
      ) return;
      await delay(100);
    }
    throw Error("Readiness timed out");
  }
  async function verify() {
    await Promise.all(
      frames.map((frame, i) =>
        stage(
          "Preview " + "AB"[i] +
            " was not ready. Check the route, heading and readiness selector.",
          () => checkSide(frame, i),
        ),
      ),
    );
    verified = true;
  }
  await binding("markReset", async () => {
    await Promise.all(
      page
        .mainFrame()
        .childFrames()
        .map((frame) =>
          frame.goto(frame.url(), { waitUntil: "domcontentloaded" }),
        ),
    );
    verified = false;
    await verify();
    await applyTheme();
  });
  const diagnostics = viewport && observe(page, urls, controller);
  await stage(
    "The local review page could not load. Check the preview process.",
    () => page.goto(controller, {
      waitUntil: "domcontentloaded",
      timeout: 90000,
    }),
  );
  await verify();
  // A hash change inside the lab can silently replace the reviewed component.
  const expected = new Map(
    await Promise.all(
      ["A", "B"].map(async (side, i) => {
        const iframe = await page
          .locator("#" + side + " iframe")
          .elementHandle();
        return [await iframe.contentFrame(), urls[i]];
      }),
    ),
  );
  page.on("framenavigated", (frame) => {
    if (
      !closing &&
      expected.has(frame) &&
      frame.url() !== expected.get(frame)
    ) {
      send("error", {
        message:
          "A preview navigated away. Select the component in Mark to compare it.",
      });
      close();
    }
  });
  if (viewport) {
    const result = await stage(
      "Chromium could not measure both previews. Check the layout and capture size.",
      () => capture(page, frames, viewport, diagnostics, cfg.visual, verify, {
        target: cfg.target,
        browser: browser.version(),
        setMedia,
        themeButtons: !!cfg.dark,
      }),
    );
    await context.close();
    return result;
  }
  await page.evaluate(() => window.markReady());
  send("ready");
  if (smoke) {
    if (demo) await demoProbe(page, frames, ids);
    if (cfg.probe)
      await (
        await import(pathToFileURL(cfg.probe))
      ).default({ page, frames, ids });
    await noteProbe(page);
    if (errors)
      throw new ReviewError("The review encountered a browser script error.");
    send("passed");
  } else {
    await once(page, "close");
  }
}

try {
  const [first] = await once(lines, "line");
  await start(JSON.parse(first));
} catch (error) {
  if (!closing) {
    send("error", {
      message: error instanceof ReviewError
        ? error.message
        : "Chromium review failed. Check the preview, browser runtime and project settings.",
    });
    process.exitCode = 1;
  }
} finally {
  close();
  await stopBrowser();
}
