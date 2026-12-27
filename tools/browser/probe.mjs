import assert from "node:assert/strict";

export async function demoProbe(page, [a, b], ids) {
  assert.notEqual(ids[0], ids[1]);
  const sourceStatus = (frame, file) =>
    frame
      .locator("html")
      .evaluate(async (_, name) => (await fetch(name)).status, file);
  assert.equal(await sourceStatus(a, "coarse.js"), 200);
  assert.equal(await sourceStatus(b, "coarse.js"), 404);
  assert.equal(await sourceStatus(a, "fine.js"), 404);
  assert.equal(await sourceStatus(b, "fine.js"), 200);
  const style = (frame) =>
    frame
      .locator("i.on")
      .first()
      .evaluate((el) => getComputedStyle(el).backgroundColor);
  assert.notEqual(await style(a), await style(b));
  const adjust = (frame) => frame.getByRole("slider").press("ArrowRight");
  const volume = (frame) => frame.locator("output").innerText();
  const mute = (frame) => frame.getByRole("button", { name: "Mute" });
  await adjust(a);
  await adjust(b);
  await mute(b).click();
  assert.equal(await volume(a), "60%");
  assert.equal(await volume(b), "51%");
  assert.equal(await mute(a).getAttribute("aria-pressed"), "false");
  await page.locator("#swap").click();
  const left = async (side) => (await page.locator(side).boundingBox()).x;
  assert((await left("#B")) < (await left("#A")));
  await mute(a).click();
  assert.equal(await mute(b).getAttribute("aria-pressed"), "true");
  await page.locator("#width").selectOption("375");
  await page.locator('[data-view="B"]').click();
  assert.equal(await b.locator("html").evaluate(() => innerWidth), 375);
  await page.locator('[data-view="both"]').click();
  await page.locator("#width").selectOption("");
  assert.equal(await volume(a), "60%");
  assert.equal(await volume(b), "51%");
  await page.locator("#theme").click();
  await page.locator("#motion").click();
  await page.waitForFunction(
    () =>
      !document.querySelector("#theme").disabled &&
      !document.querySelector("#motion").disabled,
  );
  assert(
    await a
      .locator("html")
      .evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches),
  );
  assert(
    await b
      .locator("html")
      .evaluate(() => matchMedia("(prefers-reduced-motion: reduce)").matches),
  );
  await page.locator("#reset").click();
  await page.waitForFunction(() => !document.querySelector("#reset").disabled);
  assert.equal(await volume(a), "50%");
  assert.equal(await volume(b), "50%");
  // Exercise keyboard-only pinning after a swap, without dirtying the journal.
  const iframe = page.locator("#B iframe");
  const rect = await iframe.boundingBox();
  await page.locator("#pin").press("Enter");
  assert(
    await page
      .locator("#B .target")
      .evaluate((el) => el === document.activeElement),
  );
  assert.deepEqual(await iframe.boundingBox(), rect);
  await page.keyboard.press("Tab");
  assert(
    await page
      .locator("#A .target")
      .evaluate((el) => el === document.activeElement),
  );
  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Shift+ArrowLeft");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await page.locator("dialog[open]").waitFor();
  assert.match(await page.locator("#note-title").innerText(), /Note on B/);
  const x = Math.floor(rect.width / 2) - 10;
  const y = Math.floor(rect.height / 2) + 1;
  assert((await page.locator("#point").innerText()).endsWith(x + ", " + y));
  await page.keyboard.press("Escape");
  assert(
    await page.locator("#pin").evaluate((el) => el === document.activeElement),
  );
}

export async function noteProbe(page) {
  await page.locator("#pin").click();
  await page.locator("#B .target").click({ position: { x: 70, y: 120 } });
  await page.getByLabel("Note", { exact: true }).fill("After switching sides");
  await page.getByText("Save note", { exact: true }).click();
  await page.getByText("Note saved to B in Mark.", { exact: true }).waitFor();
}
