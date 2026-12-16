import { repos, commands, parse, run } from "./demo.js";

const one = (selector) => document.querySelector(selector);
const sent = new Set();
function count(action) {
  if (location.origin !== "https://repot.nheer.io" || navigator.doNotTrack === "1" ||
      navigator.globalPrivacyControl || navigator.webdriver || sent.has(action)) return;
  sent.add(action);
  fetch("/_events/" + action, {
    method: "POST", headers: { "X-Site-Event": "1" }, keepalive: true,
    credentials: "omit", referrerPolicy: "no-referrer", redirect: "error",
  }).catch(() => {});
}
function visible() {
  if (document.visibilityState !== "visible") return;
  count("view");
  document.removeEventListener("visibilitychange", visible);
}
document.addEventListener("visibilitychange", visible);
visible();

let selected = repos.length - 1;
let state = run(false, "status");
let action = "status";
const entry = one("#entry");
const notice = one("#notice");

function graph(repo) {
  // The main branch pointer moves. The remote commits stay where they were.
  const length = repos[selected].behind;
  const fork = Boolean(repo.ahead);
  const local = repo.behind === 0 ? 240 : fork ? 164 : 58;
  const y = fork ? 87 : 61;
  const branch = fork ? "M58 61 C95 61 95 87 126 87 H164" : "";
  const preview = action === "preview" && repo.style === "ready";
  const points = Array.from({ length }, (_, i) =>
    `<circle cx="${58 + (i + 1) * 182 / length}" cy="61" r="6"/>`).join("");
  return `<svg viewBox="0 0 300 135" aria-hidden="true">
    <g stroke="currentColor" stroke-width="3" fill="none">
      <path d="M12 61H240 ${branch}"/>
      <g class="commits"><circle cx="18" cy="61" r="5"/><circle cx="58" cy="61" r="6"/>${points}</g>
      <path d="M240 30V50 M${local} ${y + 10}V107" stroke-width="1.5"/>
      <circle cx="240" cy="61" r="9" class="remote"/>
      <circle cx="${local}" cy="${y}" r="6" class="local"/>
      ${preview ? '<path class="plan" d="M75 85H233" stroke-dasharray="6 4"/><path class="plan" d="M224 78l9 7-9 7"/>' : ""}
    </g>
    <text x="240" y="23">origin/main</text>
    <text x="${local}" y="123">main</text>
  </svg>`;
}

function inspect(index) {
  selected = index;
  const repo = state.rows[selected];
  for (const button of one("#report").querySelectorAll("button"))
    button.setAttribute("aria-pressed", String(Number(button.dataset.index) === index));
  // These values come from the fixed samples, never the command field.
  one("#details").innerHTML = `<h3>${repo.name}</h3>
    <div class="graph">${graph(repo)}</div>
    <p class="hint">${repo.note}</p>`;
}

function render() {
  one("#command").textContent = commands[action];
  one("#result").textContent = state.result;
  let previous;
  one("#report").innerHTML = state.rows.map((repo, i) => {
    const heading = previous === repo.group ? "" : `<p class="${repo.style}">${repo.group}
      <span>${state.rows.filter((other) => other.group === repo.group).length}</span></p>`;
    previous = repo.group;
    const [owner, leaf] = repo.name.split("/");
    const facts = [
      repo.ahead && `↑${repo.ahead}`,
      repo.behind && `↓${repo.behind}`,
      repo.modified && "1 modified",
      repo.style === "updated" && `↓${repos[i].behind} · fast-forwarded`,
      repo.style === "clean" && "✓",
    ].filter(Boolean).join(" · ");
    return `${heading}<button type="button" data-index="${i}" aria-controls="details">
      <span class="repo"><span class="owner">${owner}/</span>${leaf}</span><span class="branch">main</span>
      <span class="facts">${facts}</span></button>`;
  }).join("");
  inspect(selected);
  for (const button of document.querySelectorAll("[data-command]")) {
    button.setAttribute("aria-pressed", String(button.dataset.command === action));
    button.classList.toggle("suggested", !state.synced &&
      button.dataset.command === (action === "preview" ? "sync" : "preview"));
  }
  if (state.synced)
    notice.textContent = state.rows.some((row) => row.style === "updated")
      ? "Two branches advanced. Two checkouts stayed put."
      : "Two current. Two still need your attention.";
  else notice.textContent = action === "preview"
    ? "Two can move forward. Sync to apply the plan."
    : "Pick a repository or preview the sync with Dry run.";
}

function execute(key) {
  if (!key) {
    notice.textContent = "Try repot status, repot sync --dry-run or repot sync.";
    return;
  }
  action = key;
  state = run(state.synced, key);
  entry.value = "";
  render();
  count(key);
}

one("#report").addEventListener("click", (event) => {
  const button = event.target.closest("button");
  if (button) inspect(Number(button.dataset.index));
});
one("#prev").onclick = () => inspect((selected + repos.length - 1) % repos.length);
one("#next").onclick = () => inspect((selected + 1) % repos.length);
one("#shell").onsubmit = (event) => {
  event.preventDefault();
  execute(parse(entry.value));
};
for (const button of document.querySelectorAll("[data-command]"))
  button.onclick = () => execute(button.dataset.command);
one("#restart").onclick = () => {
  entry.value = "";
  selected = repos.length - 1;
  action = "status";
  state = run(false, action);
  render();
};
for (const link of document.querySelectorAll("[data-event]"))
  link.onclick = () => count(link.dataset.event);
one("#copy").onclick = async () => {
  const command = one(".install-line code");
  try {
    await navigator.clipboard.writeText(command.textContent);
    one("#copied").className = "sr";
    one("#copy").textContent = "Copied";
    one("#copied").textContent = "Install command copied.";
    count("install");
    setTimeout(() => { one("#copy").textContent = "Copy"; }, 2000);
  } catch {
    const range = document.createRange();
    range.selectNodeContents(command);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
    one("#copied").className = "other";
    one("#copied").textContent = "Use your device’s Copy command on the selected text.";
  }
};

render();
one(".bench").hidden = false;
one("#restart").disabled = one("#copy").disabled = false;
