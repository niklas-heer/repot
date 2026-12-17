const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { chromium, webkit } = require("playwright");

const origin = "https://repot.nheer.io";
const live = process.argv.includes("--live");
const policy = fs.readFileSync(path.join(__dirname, "public/_headers"), "utf8")
  .match(/Content-Security-Policy: (.*)/)[1];
const errors = [];

async function open(browser, options, mode) {
  const page = await browser.newPage({ reducedMotion: "reduce", ...options });
  page.setDefaultTimeout(5000);
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("request", (r) => {
    const url = new URL(r.url());
    if (url.origin !== origin || url.pathname.startsWith("/_events/")) errors.push(url.pathname);
  });
  if (!live) {
    // All non-static requests are errors, including any real counter calls.
    await page.route("**/*", (route) => {
      const url = new URL(route.request().url());
      if (url.origin !== origin || url.pathname.startsWith("/_events/")) return route.abort();
      const file = path.join(__dirname, "dist", url.pathname === "/" ? "index.html" : url.pathname);
      return route.fulfill({ path: file, headers: { "content-security-policy": policy } });
    });
  }
  if (mode) await page.addInitScript((mode) => {
    Object.defineProperties(navigator, {
      webdriver: { value: mode === "automated" },
      doNotTrack: { value: mode === "dnt" ? "1" : "0" },
      globalPrivacyControl: { value: mode === "gpc" },
    });
    if (mode === "hidden") Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    window.sent = [];
    window.fetch = (url, init) => {
      window.sent.push([url, init]);
      return Promise.reject(Error("Offline"));
    };
    document.addEventListener("click", (e) => { if (e.target.closest("a")) e.preventDefault(); });
  }, mode);
  const response = await page.goto(origin + "/#demo");
  assert.equal(response.status(), 200);
  assert.equal(response.headers()["content-security-policy"], policy);
  if (live) {
    assert.equal(response.headers()["referrer-policy"], "no-referrer");
    assert.equal(response.headers()["x-frame-options"], undefined);
    assert.equal(response.headers()["set-cookie"], undefined);
  }
  await page.waitForSelector("#entry");
  return page;
}

async function accessibility(page) {
  await page.evaluate(fs.readFileSync(require.resolve("axe-core/axe.min.js"), "utf8"));
  const issues = await page.evaluate(async () =>
    (await window.axe.run()).violations.map((v) => [v.id, v.nodes.map((n) => n.target)]));
  assert.deepEqual(issues, []);
}

async function desktop(browser) {
  const page = await open(browser, { viewport: { width: 1440, height: 900 } });
  assert.equal(await page.locator("link[rel=canonical]").getAttribute("href"), origin + "/");
  for (const href of ["https://nheer.io/?v=1", "https://github.com/niklas-heer/repot",
    "https://nheer.com/assets/projects/repot/demo.mp4", "https://github.com/niklas-heer/repot/blob/main/docs/guide.md"])
    assert.ok(await page.locator('a[href="' + href + '"]').count(), href);
  assert.equal(await page.locator("#report button").count(), 4);
  await accessibility(page);
  await page.locator("#restart").focus();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  assert.match(await page.innerText("#details"), /src\/main.rs/);
  await page.keyboard.press("Tab");
  await page.keyboard.press("Space");
  assert.match(await page.innerText("#details"), /each side/i);
  await page.click("#prev");
  assert.match(await page.innerText("#details"), /payments/);
  await page.click("#prev");
  assert.match(await page.innerText("#details"), /octo\/api/);
  const submit = async (value) => {
    await page.fill("#entry", value);
    await page.press("#entry", "Enter");
  };
  await submit("repot sync --dry-run");
  assert.ok(await page.locator(".plan").count());
  await submit("repot sync && pwd");
  assert.match(await page.innerText("#notice"), /Try repot status/);
  assert.match(await page.innerText("#command"), /--dry-run/);
  await submit("repot sync");
  assert.equal(await page.locator("#report button", { hasText: "fast-forwarded" }).count(), 2);
  assert.match(await page.innerText("#details"), /advanced by 3/);
  await accessibility(page);
  await submit("repot status");
  assert.match(await page.innerText("#report"), /Up to date/);
  assert.match(await page.innerText("#report"), /1 modified/);
  assert.match(await page.innerText("#report"), /↑1 · ↓1/);
  await page.click("#restart");
  assert.match(await page.innerText("#report"), /Ready to update/);
  for (const width of [320, 375, 390, 430, 680, 761, 900, 901, 1041, 1280, 1920]) {
    await page.setViewportSize({ width, height: width >= 1000 ? 768 : 900 });
    for (const action of ["preview", "sync"]) {
      await page.click("[data-command=" + action + "]");
      const overflow = await page.evaluate(() => [...document.querySelectorAll("body,main,.bench,button,.terminal,.inspector,#report,#details,.controls,.install-line")]
        .filter((el) => el.scrollWidth > el.clientWidth + 1).map((el) => el.id || el.className || el.nodeName));
      assert.deepEqual(overflow, [], width + " " + action + " " + overflow);
    }
    await page.click("#restart");
  }
  if (live) assert.equal((await page.request.get(origin + "/unknown-page/")).status(), 404);
  assert.deepEqual(await page.context().cookies(), []);
  await page.close();
}

async function touch(browser) {
  const page = await open(browser, { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  await page.tap('[data-index="2"]');
  await page.tap("[data-command=preview]");
  assert.match(await page.innerText("#details"), /2 commits/);
  await page.tap("[data-command=sync]");
  assert.match(await page.innerText("#details"), /advanced by 2/);
  await page.tap("#next");
  assert.match(await page.innerText("#details"), /advanced by 3/);
  await page.tap("[data-command=status]");
  assert.match(await page.innerText("#report"), /Up to date/);
  await page.tap("#restart");
  assert.match(await page.innerText("#details"), /3 commits behind/);
  await page.close();
}

async function privacy(browser) {
  for (const mode of ["normal", "automated", "dnt", "gpc", "hidden"]) {
    const page = await open(browser, {}, mode);
    if (mode === "hidden") {
      assert.deepEqual(await page.evaluate(() => window.sent), []);
      await page.evaluate(() => {
        delete document.visibilityState;
        document.dispatchEvent(new Event("visibilitychange"));
      });
    }
    await page.evaluate(() => Object.defineProperty(navigator, "clipboard",
      { value: { writeText: async (value) => { window.copiedCommand = value; } } }));
    await page.fill("#entry", "private text");
    await page.press("#entry", "Enter");
    for (const command of ["status", "preview", "sync", "sync"])
      await page.click("[data-command=" + command + "]");
    await page.click("#copy");
    assert.equal(await page.evaluate(() => window.copiedCommand), "brew install niklas-heer/tap/repot");
    await page.evaluate(() => { navigator.clipboard.writeText = async () => { throw Error("blocked"); }; });
    await page.click("#copy");
    assert.equal(await page.evaluate(() => getSelection().toString()), "brew install niklas-heer/tap/repot");
    await page.click("[data-event=install]");
    await page.click("[data-event=docs]");
    await page.click("[data-event=github]");
    const expected = ["normal", "hidden"].includes(mode)
      ? ["view", "status", "preview", "sync", "install", "docs", "github"] : [];
    assert.deepEqual(await page.evaluate(() => window.sent), expected.map((name) => ["/_events/" + name, {
      method: "POST", headers: { "X-Site-Event": "1" }, keepalive: true,
      credentials: "omit", referrerPolicy: "no-referrer", redirect: "error",
    }]));
    await page.close();
  }
}

(async () => {
  for (const engine of [chromium, webkit]) {
    const browser = await engine.launch();
    try {
      if (engine === chromium) {
        await desktop(browser);
        if (!live) await privacy(browser);
      }
      await touch(browser);
    } finally { await browser.close(); }
    assert.deepEqual(errors, []);
    console.log(engine.name(), live ? "live" : "local", "passed");
  }
})().catch((e) => { console.error(e); process.exitCode = 1; });
