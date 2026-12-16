import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { commands, parse, run } from "./public/demo.js";
import worker from "./worker.mjs";
const at = (path) => fileURLToPath(new URL(path, import.meta.url));

test("the prompt accepts only the three full commands", () => {
  for (const [action, command] of Object.entries(commands))
    assert.equal(parse("  " + command.replaceAll(" ", "   ")), action);
  for (const value of ["", "repot sync .", "sync", "constructor", "repot sync && pwd", "<img>"])
    assert.equal(parse(value), undefined);
  assert.throws(() => run(false, "unknown"));
});

test("preview leaves the sample untouched and a second sync has nothing to apply", () => {
  const initial = run(false, "status");
  const plan = run(false, "preview");
  assert.equal(plan.synced, false);
  assert.deepEqual(run(plan.synced, "status"), initial);
  assert.deepEqual(plan.rows.map((r) => r.behind), [1, 1, 2, 3]);
  const sync = run(false, "sync");
  assert.deepEqual(sync.rows.map((r) => r.behind), [1, 1, 0, 0]);
  assert.deepEqual(sync.rows.slice(0, 2), initial.rows.slice(0, 2));
  for (const action of Object.keys(commands)) {
    const next = run(sync.synced, action);
    assert.deepEqual(next.rows.map((r) => r.style), ["hold", "review", "clean", "clean"]);
  }
});

test("only fixed, empty, same-origin POSTs reach the private counters", async () => {
  const origin = "https://repot.nheer.io";
  const calls = [];
  const limits = [];
  const env = {
    COUNTERS: { record: async (action) => calls.push(action) > 0 },
    EVENT_LIMIT: { limit: async ({ key }) => ({ success: limits.push(key) > 0 }) },
  };
  const send = async (action, headers = {}, options = {}) =>
    (
      await worker.fetch(
        new Request((options.origin ?? origin) + "/_events/" + action, {
          method: "POST",
          headers: { Origin: origin, "Sec-Fetch-Site": "same-origin", "X-Site-Event": "1", ...headers },
          ...options,
        }),
        env,
      )
    ).status;
  for (const headers of [
    { DNT: "1" },
    { "Sec-GPC": "1" },
    { Origin: "https://example.org" },
    { "Sec-Fetch-Site": "same-site" },
    { "User-Agent": "HeadlessChrome" },
    { "User-Agent": "Googlebot/2.1" },
    { "X-Site-Event": "0" },
  ])
    assert.equal(await send("view", headers), 204);
  assert.equal(await send("status", {}, { body: "private text" }), 204);
  assert.equal(await send("view", {}, { origin: "https://repot.example.workers.dev" }), 204);
  assert.equal(await send("view?task=test"), 404);
  for (const action of ["other", "edit/1", "", "constructor"]) assert.equal(await send(action), 404);
  assert.equal(await send("view", {}, { method: "GET" }), 405);
  assert.deepEqual([calls, limits], [[], []]);
  const actions = ["view", "status", "preview", "sync", "docs", "install", "github"];
  for (const action of actions) assert.equal(await send(action), 204);
  assert.deepEqual([calls, limits], [actions, actions]);
  env.EVENT_LIMIT.limit = async () => ({ success: false });
  assert.equal(await send("view"), 204);
  assert.deepEqual(calls, actions);
  env.EVENT_LIMIT.limit = async () => {
    throw Error("unavailable");
  };
  assert.equal(await send("view"), 503);
});

test("the production configuration needs a Worker name and keeps it out of Git", () => {
  const file = at(".wrangler/production.json");
  const kept = existsSync(file) ? readFileSync(file) : null;
  const configure = (name) => spawnSync(process.execPath, [at("config.mjs")], { env: { ...process.env, COUNTER_SERVICE: name } }).status;
  try {
    assert.notEqual(configure(""), 0);
    assert.notEqual(configure("https://example.org"), 0);
    assert.equal(configure("example-counters"), 0);
    const config = JSON.parse(readFileSync(file, "utf8"));
    assert.deepEqual(config.services, [{ binding: "COUNTERS", service: "example-counters", entrypoint: "RepotMetrics" }]);
    assert.equal(config.name, "repot");
    assert.equal(config.main, "../worker.mjs");
    assert.equal(config.assets.directory, "../dist");
    assert.deepEqual(config.ratelimits, [{ name: "EVENT_LIMIT", namespace_id: "16122063", simple: { limit: 120, period: 60 } }]);
    assert.deepEqual([config.workers_dev, config.preview_urls], [false, false]);
    assert.deepEqual(config.routes, [{ pattern: "repot.nheer.io", custom_domain: true }]);
    assert.equal(spawnSync("git", ["check-ignore", "-q", file], { cwd: at("..") }).status, 0);
  } finally {
    if (kept) writeFileSync(file, kept, { mode: 0o600 });
    else rmSync(file, { force: true });
  }
});
