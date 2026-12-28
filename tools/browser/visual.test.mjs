// node --test tools/browser/visual.test.mjs
// Only ephemeral browser contexts and local, self-contained fixtures.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, readdir, rmdir, unlink } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { pointer, syncTheme } from "./visual.mjs";

test("guarded controls use the exact user-selected local target", async (t) => {
  const browser = await chromium.launch({
    channel: "chromium",
    headless: true,
    chromiumSandbox: true,
    args: ["--disable-background-networking", "--disable-sync"],
  });
  t.after(() => browser.close());
  const page = await browser.newPage();
  await page.route("**/*", (route) => route.abort());
  const frame = page.mainFrame();
  async function setup(body) {
    await page.mouse.move(640, 480);
    await page.setContent(`<!doctype html>${body}
      <script>
        window.actions = 0;
        document.onclick = e => { window.actions++; e.preventDefault(); };
      </script>`);
  }
  const count = () => page.evaluate(() => window.actions);

  await t.test("hover never clicks without consent, and trusted delivery records state", async () => {
    await setup(`<button id="x" type="button" aria-expanded="false"
      onclick="this.ariaExpanded = String(event.isTrusted)">Expand</button>`);
    const hover = await pointer(frame, null);
    assert.equal(hover.hover, "observed");
    assert.equal(hover.click, "notRequested");
    assert.equal(await count(), 0);
    const action = await pointer(frame, "#x");
    assert.equal(action.click, "observed");
    assert.equal(action.before.expanded, false);
    assert.equal(action.after.expanded, true);
    assert.equal(await count(), 1);
  });

  await t.test("a busy control can finish its accessible state change", async () => {
    await setup(`<button id="x" type="button" aria-pressed="false" onclick="
      this.ariaBusy='true';
      setTimeout(() => {
        this.ariaPressed='true';
        this.ariaBusy='false';
        this.setAttribute('aria-invalid', 'grammar');
      }, 120);">Update</button>`);
    const result = await pointer(frame, "#x");
    assert.equal(result.click, "observed");
    assert.equal(result.before.pressed, false);
    assert.equal(result.after.pressed, true);
    assert.equal(result.after.busy, false);
    assert.equal(result.after.invalid, true);
    assert.equal(await count(), 1);
  });

  await t.test("blocked controls and mid-gesture changes never receive a click", async () => {
    const fixtures = [
      '<a href="#go"><button id="x" type="button">Link</button></a>',
      '<button id="x" type="button"><a href="#go">Child link</a></button>',
      '<form id="f"></form><button id="x" form="f" type="button">Form</button>',
      '<button id="x" type="submit">Submit</button>',
      '<button id="x" type="button" aria-hidden="true">Hidden</button>',
      '<button id="x" type="button" style="opacity:0">Hidden</button>',
      '<div aria-busy="true"><button id="x" type="button">Busy</button></div>',
      `<button id="x" type="button" onpointerenter="this.type='submit'">Change</button>`,
      `<button id="x" type="button" onpointerdown="this.type='submit'">Change</button>`,
      `<button id="x" type="button" onpointerenter="this.after(this.cloneNode())">Clone</button>`,
    ];
    for (const html of fixtures) {
      await setup(html);
      assert.equal((await pointer(frame, "#x")).click, "blocked", html);
      assert.equal(await count(), 0, html);
    }
    await setup('<div aria-disabled="true"><input id="x" type="checkbox"></div>');
    assert.equal((await pointer(frame, "#x")).click, "disabled");
    assert.equal((await pointer(frame, "#absent")).click, "unavailable");
    assert.equal((await pointer(frame, "[invalid")).click, "unavailable");
    assert.equal(await count(), 0);
  });

  await t.test("themes verify state and share click safeguards", async () => {
    await setup(`<button id="dark" type="button" onclick="
      if(event.isTrusted) this.id = this.id==='dark' ? 'light' : 'dark'">Theme</button>`);
    await syncTheme(frame, "#dark", "#light", false);
    await syncTheme(frame, "#dark", "#light", false);
    assert.equal(await count(), 1);
    await syncTheme(frame, "#light", "#dark", false);
    assert.equal(await count(), 2);
    await setup(`<button id="dark" onclick="this.id='light'">Theme</button>`);
    await syncTheme(frame, "#dark", "#light", true);
    assert.equal(await count(), 1);
    for (const html of [
      '<a id="dark" href="#go">Link</a>',
      '<button id="dark" type="submit">Submit</button>',
      '<form><button id="dark">Form</button></form>',
      '<div inert><button id="dark" type="button">Inert</button></div>',
      '<button id="dark" disabled>Disabled</button>',
      '<button id="dark">First</button><button id="dark">Second</button>',
    ]) {
      await setup(html);
      for (const manual of [true, false]) {
        await assert.rejects(syncTheme(frame, "#dark", "#light", manual));
        assert.equal(await count(), 0, html);
      }
    }
  });
});

async function serve(t, files) {
  const server = createServer((request, response) => {
    const file = files[request.url];
    if (!file) return response.writeHead(404).end();
    response.writeHead(200, { "Content-Type": file[0] }).end(file[1]);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => new Promise((resolve) => server.close(resolve)));
  return "http://127.0.0.1:" + server.address().port + "/";
}

test("the bridge waits for readiness and redacts private diagnostics", async (t) => {
  const read = (file) => readFile(new URL(file, import.meta.url), "utf8");
  const controller = await serve(t, {
    "/": ["text/html", await read("review.html")],
    "/review.js": ["text/javascript", await read("review.js")],
    "/review.css": ["text/css", await read("review.css")],
  });
  const site = {
    "/": ["text/html", `<!doctype html><body aria-busy="true">
      <h1>Loading</h1>
      <script>
        console.error("PRIVATE_CONSOLE");
        setTimeout(() => { throw Error("PRIVATE_EXCEPTION"); }, 0);
        requestAnimationFrame(() => {
          document.querySelector('h1').innerText = "Example";
          setTimeout(() => {
            document.body.insertAdjacentHTML("beforeend", '<input id="target" type="checkbox">');
            document.body.ariaBusy = "false";
          }, 300);
        });
      </script>`],
  };
  const urls = [await serve(t, site), await serve(t, site)];
  async function check(ready) {
    const visual = await mkdtemp(join(tmpdir(), "mark-browser-test-"));
    t.after(async () => {
      for (const file of await readdir(visual)) await unlink(join(visual, file));
      await rmdir(visual);
    });
    const child = spawn(process.execPath, [fileURLToPath(new URL("./bridge.mjs", import.meta.url))], {
      timeout: 30000,
      stdio: ["pipe", "pipe", "inherit"],
    });
    const closed = once(child, "close");
    const config = {
      v: 1, urls, controller, visual, ids: ["a", "b"], heading: "h1",
      title: "Example", ready, target: "#target",
    };
    child.stdin.write(JSON.stringify(config) + "\n");
    let output = "";
    for await (const chunk of child.stdout) output += chunk;
    await closed;
    return JSON.parse(output);
  }
  const good = await check("body");
  assert.equal(good.type, "visual", JSON.stringify(good));
  assert.doesNotMatch(JSON.stringify(good), /PRIVATE_|127\.0\.0\.1/);
  assert.equal(good.checks.length, 2);
  for (const view of good.checks) {
    for (const side of view.sides) {
      assert.equal(side.console_errors, 1);
      assert.equal(side.exceptions, 1);
      assert.equal(side.trace.pointer.click, "observed");
      assert.equal(side.trace.pointer.after.checked, true);
      assert.equal(side.trace.dark.reduced, true);
      assert.equal(side.trace.restored.reduced, false);
    }
  }
  const failed = await check("[PRIVATE_SENTINEL");
  assert.equal(failed.type, "error");
  assert.match(failed.message, /readiness selector/);
  assert.doesNotMatch(failed.message, /PRIVATE_SENTINEL|127\.0\.0\.1|Example/);
});
