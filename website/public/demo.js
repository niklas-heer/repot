// Four checkouts from demo/setup.sh. website/parity.mjs checks this model
// against the real CLI and local bare remotes, outside the browser.
export const repos = [
  { name: "acme-corp/payments", behind: 1, modified: "src/main.rs" },
  { name: "octo/blog", behind: 1, ahead: 1 },
  { name: "acme-corp/design-system", behind: 2 },
  { name: "octo/api", behind: 3 },
];
export const commands = {
  status: "repot status",
  preview: "repot sync --dry-run",
  sync: "repot sync",
};

export function parse(input) {
  const clean = input.trim().replace(/\s+/g, " ");
  return Object.keys(commands).find((key) => clean === commands[key]);
}

export function inspect(repo, synced, action) {
  if (repo.modified)
    return {
      group: "◆ Held back by local changes", style: "hold", behind: repo.behind,
      note: `You changed ${repo.modified}. The remote has a new commit, but repot leaves your edit and your branch alone.`,
    };
  if (repo.ahead)
    return {
      group: "● Needs review", style: "review", behind: repo.behind,
      note: "You wrote a post while a teammate added a page. Each side has a commit the other lacks. A fast-forward would leave yours behind, so repot stops here.",
    };
  if (synced)
    return {
      group: "✓ Up to date", style: "clean", behind: 0,
      note: "Both branches now point at the same commit. A second sync has nothing to apply.",
    };
  if (action === "sync")
    return {
      group: "✓ Updated", style: "updated", behind: 0,
      note: `Your main branch advanced by ${repo.behind} commits to meet origin/main. The history is still a straight line. No merge commit needed.`,
    };
  return {
    group: action === "preview" ? "↓ Would update" : "↓ Ready to update",
    style: "ready", behind: repo.behind,
    note: action === "preview"
      ? `The dashed line shows a possible fast-forward of ${repo.behind} commits. A dry run reads cached remote refs and changes nothing.`
      : `Your main branch is ${repo.behind} commits behind origin/main. Your files are clean, so repot can move main forward without merging.`,
  };
}

export function run(synced, action) {
  if (!Object.hasOwn(commands, action)) throw Error("Unknown sample command");
  return {
    rows: repos.map((repo) => ({ ...repo, ...inspect(repo, synced, action) })),
    synced: synced || action === "sync",
    result: action === "preview" ? "4 repositories inspected from cached remote refs"
      : action === "status" ? "4 repositories fetched" : "4 repositories synced",
  };
}
