// Exercise the real CLI against the same temporary Git fixtures as the README video.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { repos, run, commands } from "./public/demo.js";

const binary = resolve(process.argv[2] || "target/debug/repot");
const tmp = mkdtempSync(join(tmpdir(), "repot-site-"));
const home = join(tmp, "home");
const env = {
  HOME: home, XDG_CONFIG_HOME: join(home, ".config"), XDG_STATE_HOME: join(home, ".local/state"),
  PATH: join(tmp, "bin") + ":" + process.env.PATH,
  TMPDIR: tmpdir(), GIT_CONFIG_GLOBAL: join(home, ".gitconfig"), GIT_CONFIG_NOSYSTEM: "1",
  GIT_TERMINAL_PROMPT: "0", GIT_ALLOW_PROTOCOL: "ssh:file",
};
try {
  execFileSync("sh", [fileURLToPath(new URL("../demo/setup.sh", import.meta.url)), tmp], { env });
  let synced = false;
  for (const action of ["status", "preview", "status", "sync", "status", "sync"]) {
    const args = [...commands[action].split(" ").slice(1), "--json", ...repos.map((r) => r.name)];
    const { status, stderr, stdout } = spawnSync(binary, args, { env, cwd: home, encoding: "utf8" });
    assert.equal(status, 3, stderr); // two checkouts need review
    const reports = JSON.parse(stdout);
    const sample = run(synced, action);
    assert.equal(reports.length, 4);
    for (const row of sample.rows) {
      const report = reports.find((r) => r.path.endsWith("/" + row.name));
      assert.equal(report.branch, "main");
      assert.equal(report.applied, row.style === "updated");
      assert.equal(report.dirty.unstaged, row.modified ? 1 : 0);
      assert.equal(report.ahead, row.ahead ?? 0);
      assert.equal(report.behind, report.applied ? repos.find((r) => r.name === row.name).behind : row.behind);
      assert.equal(report.action, { hold: "review", review: "review", ready: "pull", updated: "pull", clean: "none" }[row.style]);
    }
    synced = sample.synced;
  }
  console.log("Matched six reports for all four repositories.");
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
