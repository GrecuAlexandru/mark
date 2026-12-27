// Fixed, local-only checks. Preview text, console content and URLs are never
// copied into the report. Keyboard navigation never activates a control.
import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";

function viewport(name, width, height) {
  // 3 gutters, one revision label and a bottom inset. One CSS px per pixel.
  return {
    name,
    width,
    height,
    size: { width: width * 2 + 48, height: height + 54 },
  };
}
export const viewports = [
  viewport("desktop", 1280, 800),
  viewport("mobile", 375, 812),
];

// Run in the trusted controller before it creates either iframe. Scope these
// styles to the controller so previews render at their natural breakpoints.
export function layout() {
  const style = document.createElement("style");
  style.textContent = `
    :root { --gutter:16px }
    header, .statusbar { display:none }
    main { padding-bottom:12px }
    .label { height:42px }
    .scroller { border-radius:0 }
  `;
  document.head.append(style);
}

export function observe(page, urls, controller) {
  const sides = urls.map(() => ({ console_errors: 0, exceptions: 0 }));
  const counts = { sides, unassigned_errors: 0 };
  const origins = urls.map((url) => new URL(url).origin);
  const controllerOrigin = new URL(controller).origin;
  function count(source, key) {
    const origin = URL.canParse(source) ? new URL(source).origin : undefined;
    if (origin === controllerOrigin) return;
    const i = origins.indexOf(origin);
    if (i < 0) counts.unassigned_errors++;
    else sides[i][key]++;
  }
  page.on("console", (msg) => {
    if (["error", "assert"].includes(msg.type()))
      count(msg.location().url, "console_errors");
  });
  page
    .context()
    .on("weberror", (error) => count(error.location().url, "exceptions"));
  return counts;
}

async function sample(page, side, frame) {
  // Start immediately before this frame in the controller's tab order.
  await page.locator("#" + side + " .label").evaluate((label) => {
    label.tabIndex = -1;
    label.focus({ preventScroll: true });
  });
  const result = { tab_stops: 0, offscreen_stops: 0 };
  const iframe = page.locator("#" + side + " iframe");
  for (let i = 0; i < 5; i++) {
    await page.keyboard.press("Tab");
    if (!(await iframe.evaluate((el) => document.activeElement === el))) break;
    const visible = await frame.locator("html").evaluate(async () => {
      await new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      );
      let el = document.activeElement;
      if (!el || el === document.body || el === document.documentElement)
        return null;
      while (el.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
      const r = el.getBoundingClientRect();
      return (
        el.checkVisibility({
          opacityProperty: true,
          visibilityProperty: true,
        }) &&
        r.width > 0 &&
        r.height > 0 &&
        r.left < innerWidth &&
        r.right > 0 &&
        r.top < innerHeight &&
        r.bottom > 0
      );
    });
    if (visible === null) break;
    result.tab_stops++;
    if (!visible) result.offscreen_stops++;
  }
  if (await iframe.evaluate((el) => document.activeElement === el)) {
    await page.keyboard.press("Escape");
  }
  return result;
}

export async function capture(
  page,
  frames,
  viewport,
  diagnostics,
  folder,
  verify,
) {
  const { name, width, height } = viewport;
  await page.waitForLoadState("load");
  await Promise.all(
    frames.map(async (frame, i) => {
      const metrics = await frame.locator("html").evaluate(async (root) => {
        await document.fonts.ready;
        await new Promise((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(resolve)),
        );
        return {
          width: innerWidth,
          height: innerHeight,
          overflow_px: Math.max(
            0,
            (document.scrollingElement || root).scrollWidth - root.clientWidth,
          ),
          broken_images: Array.from(document.images).filter(
            (el) => el.currentSrc && el.complete && !el.naturalWidth,
          ).length,
          has_controls: Array.from(
            document.querySelectorAll(
              "a[href],button,input,textarea,select,[tabindex],[contenteditable=true]",
            ),
          ).some(
            (el) =>
              el.tabIndex >= 0 &&
              !el.matches(":disabled") &&
              !el.closest("[inert]") &&
              el.checkVisibility({ visibilityProperty: true }),
          ),
        };
      });
      assert.equal(metrics.width, width, "Unexpected frame width");
      assert.equal(metrics.height, height, "Unexpected frame height");
      Object.assign(diagnostics.sides[i], metrics);
    }),
  );
  await verify();
  const png = await page.screenshot({ type: "png", timeout: 10000 });
  assert(png.length <= 5_000_000, "Visual capture exceeded 5 MB");
  await writeFile(join(folder, name + ".png"), png, {
    mode: 0o600,
    flag: "wx",
  });
  for (const [i, side] of ["A", "B"].entries()) {
    Object.assign(diagnostics.sides[i], await sample(page, side, frames[i]));
  }
  await verify();
  return diagnostics;
}
