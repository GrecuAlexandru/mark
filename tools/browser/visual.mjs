// Fixed, local-only checks. Preview text, console content and URLs are never
// copied into the report. Only a trusted, explicit profile selector can
// authorize a click, and never a link, form or submit control.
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
  const focus = [];
  const iframe = page.locator("#" + side + " iframe");
  for (let i = 0; i < 5; i++) {
    await page.keyboard.press("Tab");
    if (!(await iframe.evaluate((el) => document.activeElement === el))) break;
    const stop = await frame.locator("html").evaluate(async () => {
      await new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      );
      let el = document.activeElement;
      if (!el || el === document.body || el === document.documentElement)
        return null;
      while (el.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
      const r = el.getBoundingClientRect();
      return {
        visible:
          el.checkVisibility({
            opacityProperty: true,
            visibilityProperty: true,
          }) &&
          r.width > 0 &&
          r.height > 0 &&
          r.left < innerWidth &&
          r.right > 0 &&
          r.top < innerHeight &&
          r.bottom > 0,
        keyboard: el.matches(":focus-visible"),
        disabled: el.matches(':disabled,[aria-disabled="true"]'),
        tab_index: el.tabIndex,
      };
    });
    if (stop === null) break;
    focus.push(stop);
  }
  if (await iframe.evaluate((el) => document.activeElement === el)) {
    await page.keyboard.press("Escape");
  }
  return focus;
}

function control(el) {
  const aria = (key) => {
    const value = el.getAttribute("aria-" + key);
    return value === "true" ? true : value === "false" ? false : null;
  };
  return {
    disabled: el.matches(':disabled,[aria-disabled="true"]'),
    busy: aria("busy") === true,
    invalid: aria("invalid") === true,
    pressed: aria("pressed"),
    expanded: aria("expanded"),
    checked: el.matches('input[type="checkbox"],input[type="radio"]')
      ? el.checked
      : aria("checked"),
  };
}

async function pointer(frame, selector) {
  // Select exactly once. If a render replaces the element between hover
  // and click, never retarget the gesture to a different element.
  const handle = await frame.locator("html").evaluateHandle((_, selector) => {
    if (selector) {
      let matches;
      try {
        matches = document.querySelectorAll(selector);
      } catch {
        return null;
      }
      return matches.length === 1 ? matches[0] : null;
    }
    const candidates = document.querySelectorAll(
      'button, input:not([type="hidden"]), select, textarea, [role="switch"]',
    );
    return Array.from(candidates).find(
      (el) =>
        !el.matches(":disabled") &&
        !el.closest("[inert]") &&
        el.checkVisibility({ opacityProperty: true, visibilityProperty: true }),
    ) ?? null;
  }, selector);
  const el = handle.asElement();
  const result = {
    selector,
    hover: "unavailable",
    click: selector ? "unavailable" : "notRequested",
    before: null,
    after: null,
  };
  try {
    if (!el) return result;
    result.before = await el.evaluate(control);
    if (result.before.disabled) {
      result.hover = "disabled";
      if (selector) result.click = "disabled";
      return result;
    }
    result.hover = "missed";
    await el.hover({ timeout: 1800 });
    if (await el.evaluate((node) => node.matches(":hover")))
      result.hover = "observed";
    if (!selector) return result;
    const allowed = await el.evaluate(
      (node, selector) =>
        node.isConnected &&
        node.matches(selector) &&
        node.matches(
          'button[type="button"],input[type="checkbox"],input[type="radio"]',
        ) &&
        !node.form &&
        !node.closest('a[href],form,[inert],[aria-disabled="true"]') &&
        !node.matches(":disabled"),
      selector,
    );
    if (!allowed) {
      result.click = "blocked";
      return result;
    }
    result.click = "missed";
    const receipt = await el.evaluateHandle((node) => {
      const record = { delivered: false };
      node.addEventListener(
        "click",
        (event) => {
          record.delivered = event.isTrusted;
        },
        { once: true, capture: true },
      );
      return record;
    });
    try {
      await el.click({ timeout: 1800 });
      if (await receipt.evaluate((record) => record.delivered))
        result.click = "observed";
      await el.evaluate(async () => {
        await new Promise((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(resolve)),
        );
      });
      if (await el.evaluate((node) => node.isConnected))
        result.after = await el.evaluate(control);
    } finally {
      await receipt.dispose();
    }
  } catch {
    // Do not leak element snapshots, HTML or selectors in Playwright errors.
    // The following URL, viewport and liveness checks still have to succeed.
  } finally {
    await handle.dispose();
  }
  return result;
}

async function wheel(page, side, frame) {
  const root = frame.locator("html");
  const range = await root.evaluate(() => {
    const el = document.scrollingElement;
    return {
      before: Math.round(el?.scrollTop ?? 0),
      maximum: Math.max(0, (el?.scrollHeight ?? 0) - (el?.clientHeight ?? 0)),
    };
  });
  const result = { ...range, delta: 0, after: range.before };
  if (range.maximum === 0) return result;
  const box = await page.locator("#" + side + " iframe").boundingBox();
  assert(box, "Missing preview frame");
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  result.delta = range.before < range.maximum / 2 ? 240 : -240;
  await page.mouse.wheel(0, result.delta);
  result.after = await root.evaluate(async (_, before) => {
    for (let i = 0; i < 20; i++) {
      await new Promise(requestAnimationFrame);
      const top = Math.round(document.scrollingElement.scrollTop);
      if (top !== before) return top;
    }
    return before;
  }, range.before);
  return result;
}

async function media(frame) {
  return frame.locator("html").evaluate(async (root) => {
    await document.fonts.ready;
    await new Promise((resolve) =>
      requestAnimationFrame(() => requestAnimationFrame(resolve)),
    );
    return {
      dark: matchMedia("(prefers-color-scheme: dark)").matches,
      reduced: matchMedia("(prefers-reduced-motion: reduce)").matches,
      overflow_px: Math.max(
        0,
        (document.scrollingElement || root).scrollWidth - root.clientWidth,
      ),
      running: document
        .getAnimations()
        .filter((a) => a.playState === "running").length,
    };
  });
}

export async function capture(
  page,
  frames,
  viewport,
  diagnostics,
  folder,
  verify,
  { target, browser, setMedia, themeButtons },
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
    const focus = await sample(page, side, frames[i]);
    diagnostics.sides[i].tab_stops = focus.length;
    diagnostics.sides[i].offscreen_stops = focus.filter((s) => !s.visible).length;
    diagnostics.sides[i].trace = {
      v: 1,
      browser,
      focus,
      pointer: await pointer(frames[i], target ?? null),
      wheel: await wheel(page, side, frames[i]),
      theme_buttons: themeButtons,
    };
    await verify();
  }
  for (const dark of [true, false]) {
    await setMedia(dark, dark);
    await verify();
    await Promise.all(
      frames.map(async (frame, i) => {
        const sample = await media(frame);
        diagnostics.sides[i].trace[dark ? "dark" : "restored"] = sample;
      }),
    );
  }
  await verify();
  return diagnostics;
}
