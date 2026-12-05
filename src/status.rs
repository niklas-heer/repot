//! Repository observations and conservative, reusable update plans.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::Result;
use crate::config::{Config, remote_parts};
use crate::discovery::{self, Repository};
use crate::ghq_listing;
use crate::github;
use crate::process;
use crate::ui;

pub struct Options {
    pub json: bool,
    pub jobs: usize,
    pub timeout: Duration,
    pub no_fetch: bool,
}

/// Which repositories a run covers and how much of them the terminal shows.
pub struct Scope<'a> {
    /// Empty selects every repository; otherwise each query must match one.
    pub queries: &'a [String],
    /// List every up-to-date repository instead of a summary.
    pub verbose: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Dirty {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
}

impl Dirty {
    const fn clean(&self) -> bool {
        self.staged == 0 && self.unstaged == 0 && self.untracked == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub head: String,
    pub target: String,
    pub reference: String,
    pub branch: Option<String>,
    pub previous_default: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub path: PathBuf,
    pub state: String,
    pub action: String,
    pub branch: Option<String>,
    pub dirty: Dirty,
    pub stashes: usize,
    pub ahead: usize,
    pub behind: usize,
    pub reason: String,
    pub applied: bool,
    #[serde(skip)]
    pub failed: bool,
    #[serde(skip)]
    pub plan: Option<Plan>,
    /// The remote the branch tracks, for suggesting exact commands.
    #[serde(skip)]
    pub remote: Option<String>,
    /// GitHub confirmed the local tracking refs are current; no fetch was needed.
    #[serde(skip)]
    pub confirmed: bool,
}

impl Report {
    fn empty(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            state: "no-remote".into(),
            action: "review".into(),
            branch: None,
            dirty: Dirty::default(),
            stashes: 0,
            ahead: 0,
            behind: 0,
            reason: String::new(),
            applied: false,
            failed: false,
            plan: None,
            remote: None,
            confirmed: false,
        }
    }

    pub fn fail(&mut self, reason: &str) {
        self.failed = true;
        self.action = "review".into();
        self.reason = reason.into();
        self.plan = None;
    }
}

/// The repositories the queries select, found before anything is fetched. An
/// unmatched query is reported and yields `None`, so the caller exits with
/// invalid usage and changes nothing.
pub fn select(config: &Config, queries: &[String]) -> Result<Option<Vec<Repository>>> {
    let repositories = discovery::discover(config)?;
    if queries.is_empty() {
        return Ok(Some(repositories));
    }
    let known: BTreeSet<&PathBuf> = repositories.iter().map(|repo| &repo.path).collect();
    let mut wanted = BTreeSet::new();
    for query in queries {
        let matches: Vec<PathBuf> = ghq_listing::select(config, query)?
            .into_iter()
            .filter(|path| known.contains(path))
            .collect();
        if matches.is_empty() {
            let hint = if ghq_listing::is_path_query(query) {
                "run it inside a checkout, or name the repository"
            } else {
                "run repot list to see repository names"
            };
            ui::error(&format!("no repository matches {query:?}; {hint}"));
            return Ok(None);
        }
        wanted.extend(matches);
    }
    Ok(Some(
        repositories
            .into_iter()
            .filter(|repo| wanted.contains(&repo.path))
            .collect(),
    ))
}

pub fn run(config: &Config, options: &Options, scope: &Scope<'_>) -> Result<u8> {
    let started = std::time::Instant::now();
    let Some(repositories) = select(config, scope.queries)? else {
        return Ok(2);
    };
    let reports = {
        let progress = (!options.json).then(|| {
            ui::Progress::start(
                if options.no_fetch {
                    "Inspecting"
                } else {
                    "Fetching"
                },
                0,
            )
        });
        collect(config, options, progress.as_ref(), None, &repositories)?
    };
    let code = render(
        &reports,
        options.json,
        &View {
            roots: &config.roots,
            mode: if options.no_fetch {
                Mode::Cached
            } else {
                Mode::Status
            },
            elapsed: started.elapsed(),
            verbose: scope.verbose,
        },
    )?;
    if !options.json
        && std::io::stdout().is_terminal()
        && let Some(hint) = crate::stale::weekly_hint(config)
    {
        crate::ui::text(&hint)?;
    }
    Ok(code)
}

struct PublishOnExit<'a>(
    &'a std::sync::OnceLock<std::collections::HashMap<PathBuf, github::Answer>>,
);

impl Drop for PublishOnExit<'_> {
    fn drop(&mut self) {
        let _ = self.0.set(std::collections::HashMap::new());
    }
}

/// Runs after each inspection on the same worker, so updates overlap with the
/// fetches of other repositories instead of waiting for all of them.
pub type Finish<'a> = &'a (dyn Fn(&mut Report) + Sync);

pub fn collect(
    config: &Config,
    options: &Options,
    progress: Option<&ui::Progress>,
    finish: Option<Finish<'_>>,
    repositories: &[Repository],
) -> Result<Vec<Report>> {
    if let Some(progress) = progress {
        progress.phase(
            match (options.no_fetch, finish.is_some()) {
                (true, _) => "Inspecting",
                (false, false) => "Fetching",
                (false, true) => "Syncing",
            },
            repositories.len(),
        );
    }
    // One batched GitHub query tells which checkouts are already current.
    // Checkouts GitHub cannot answer for go first, so their fetches overlap
    // with the query; the others wait for its answers.
    let survey = (!options.no_fetch).then(|| github::Survey::prepare(repositories, options.jobs));
    let mut order: Vec<&Repository> = repositories.iter().collect();
    if let Some(survey) = &survey {
        order.sort_by_key(|repo| survey.asks_about(&repo.path));
    }
    let answers = std::sync::OnceLock::new();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = options.jobs.clamp(1, 32).min(repositories.len().max(1));
    let mut reports = std::thread::scope(|scope| {
        if let Some(survey) = &survey {
            let answers = &answers;
            scope.spawn(move || {
                // Waiting workers must never hang: whatever happens here, an
                // answer (possibly empty, meaning "fetch as usual") is published.
                let _published = PublishOnExit(answers);
                let _ = answers.set(survey.answer(options.timeout));
            });
        }
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut reports = Vec::new();
                    while !process::cancellation_requested()
                        && let Some(repo) =
                            order.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        if let Some(progress) = progress {
                            progress.working_on(&ui::repository_name(&repo.path, &config.roots));
                        }
                        let github = survey
                            .as_ref()
                            .filter(|survey| survey.asks_about(&repo.path))
                            .and_then(|_| answers.wait().get(&repo.path));
                        let mut report =
                            inspect(&repo.path, config, options, !options.no_fetch, github)
                                .unwrap_or_else(|_| {
                                    let mut report = Report::empty(&repo.path);
                                    report.state = "inspection-failed".into();
                                    report
                                        .fail("could not inspect repository; inspect it with git");
                                    report
                                });
                        if let Some(finish) = finish {
                            finish(&mut report);
                        }
                        reports.push(report);
                        if let Some(progress) = progress {
                            progress.advance();
                        }
                    }
                    reports
                })
            })
            .collect();
        let mut reports = Vec::new();
        for handle in handles {
            reports.extend(
                handle
                    .join()
                    .map_err(|_| "repository worker failed".to_owned())?,
            );
        }
        Ok::<_, String>(reports)
    })?;
    // Reports from a cancelled run are partial and would read as failures.
    if process::cancellation_requested() {
        return Err(process::CANCELLED.into());
    }
    reports.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(reports)
}

/// What produced a set of reports, which changes how results are described.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Status,
    Cached,
    Sync,
    SyncPlan,
}

pub struct View<'a> {
    pub roots: &'a [PathBuf],
    pub mode: Mode,
    pub elapsed: Duration,
    pub verbose: bool,
}

pub fn render(reports: &[Report], json: bool, view: &View<'_>) -> Result<u8> {
    if json {
        crate::ui::line(format_args!(
            "{}",
            serde_json::to_string_pretty(reports).map_err(|error| error.to_string())?
        ))?;
    } else if std::io::stdout().is_terminal() {
        crate::ui::text(&terminal_report(reports, view))?;
    } else {
        for report in reports {
            crate::ui::line(format_args!(
                "{}\t{}\t{}\tdirty={}/{}/{} stashes={}\t{}{}",
                report.action,
                report.state,
                report.path.display(),
                report.dirty.staged,
                report.dirty.unstaged,
                report.dirty.untracked,
                report.stashes,
                if report.applied { "done: " } else { "" },
                report.reason
            ))?;
        }
    }
    Ok(if reports.iter().any(|report| report.failed) {
        1
    } else if reports
        .iter()
        .any(|report| matches!(report.action.as_str(), "review" | "push"))
    {
        3
    } else {
        0
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Failed,
    HeldBack,
    Review,
    Push,
    Update,
    Updated,
    Working,
    Clean,
}

/// Reasons that only restate what the facts column already shows.
const GENERIC_REASONS: [&str; 2] = [
    "working tree has local changes",
    "review branch, upstream and stashes manually",
];

impl Group {
    /// Presentation only: JSON keeps the stable `action` values.
    fn of(report: &Report) -> Self {
        if report.failed {
            return Self::Failed;
        }
        if report.applied {
            return Self::Updated;
        }
        match report.action.as_str() {
            "pull" | "return" => Self::Update,
            "push" => Self::Push,
            "none" => Self::Clean,
            _ => {
                let dirty = !report.dirty.clean();
                let generic = GENERIC_REASONS.contains(&report.reason.as_str());
                match report.state.as_str() {
                    "behind" if dirty => Self::HeldBack,
                    // Nothing to fetch; the only thing going on is your own work.
                    "synced" | "ahead" if generic && (dirty || report.stashes > 0) => Self::Working,
                    _ => Self::Review,
                }
            }
        }
    }

    /// Advice shared by every row of a group, shown once beside its heading.
    const fn advice(self) -> Option<&'static str> {
        match self {
            Self::HeldBack => Some("commit or stash your changes, then run repot sync"),
            Self::Push => Some("push when ready; repot never pushes"),
            Self::Working => Some("uncommitted work; nothing new upstream"),
            Self::Failed => Some("left untouched"),
            _ => None,
        }
    }

    const fn heading(self, mode: Mode) -> (&'static str, &'static str, ui::Style) {
        match self {
            Self::Failed => ("✗", "Failed", ui::BAD),
            Self::HeldBack => ("◆", "Held back by local changes", ui::WARN),
            Self::Working => ("✎", "Work in progress", ui::INFO),
            Self::Review => ("●", "Needs review", ui::WARN),
            Self::Push => ("↑", "Ready to push", ui::PUSH),
            Self::Update => (
                "↓",
                match mode {
                    Mode::SyncPlan => "Would update",
                    _ => "Ready to update",
                },
                ui::INFO,
            ),
            Self::Updated => ("✓", "Updated", ui::GOOD),
            Self::Clean => ("✓", "Up to date", ui::GOOD),
        }
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Compact facts for one repository: position against upstream, then local work.
fn facts(report: &Report, paint: ui::Paint) -> Vec<String> {
    let mut facts = Vec::new();
    match report.state.as_str() {
        "ahead" | "behind" | "diverged" | "synced" => {
            if report.ahead > 0 {
                facts.push(paint.paint(ui::PUSH, format!("↑{}", report.ahead)));
            }
            if report.behind > 0 {
                facts.push(paint.paint(ui::INFO, format!("↓{}", report.behind)));
            }
        }
        "no-remote" => facts.push(paint.paint(ui::WARN, "no remote")),
        "no-upstream" => facts.push(paint.paint(ui::WARN, "no upstream")),
        "detached" => facts.push(paint.paint(ui::WARN, "detached HEAD")),
        "fetch-failed" => facts.push(paint.paint(ui::BAD, "fetch failed")),
        "inspection-failed" => facts.push(paint.paint(ui::BAD, "unreadable")),
        other => facts.push(ui::visible(other)),
    }
    if report.dirty.staged > 0 {
        facts.push(paint.paint(ui::GOOD, format!("{} staged", report.dirty.staged)));
    }
    if report.dirty.unstaged > 0 {
        facts.push(paint.paint(ui::WARN, format!("{} modified", report.dirty.unstaged)));
    }
    if report.dirty.untracked > 0 {
        facts.push(format!("{} untracked", report.dirty.untracked));
    }
    if report.stashes > 0 {
        facts.push(plural(report.stashes, "stash", "stashes"));
    }
    facts
}

/// The reason, when it adds something the facts and heading do not already say.
fn hint(report: &Report) -> Option<String> {
    if report.applied {
        return Some(match &report.plan {
            Some(Plan {
                branch: Some(branch),
                ..
            }) => format!("merged; switched to {branch}"),
            _ => "fast-forwarded".into(),
        });
    }
    let remote = report.remote.as_deref().unwrap_or("origin");
    let branch = report.branch.as_deref().map(ui::visible);
    match (report.state.as_str(), report.reason.as_str()) {
        (
            _,
            ""
            | "up to date"
            | "fast-forward current branch"
            | "local commits; push manually when ready",
        ) => None,
        (_, reason) if !GENERIC_REASONS.contains(&reason) && reason != "no remote configured" => {
            Some(ui::visible(reason))
        }
        ("no-remote", _) => Some("publish it with repot publish OWNER/NAME".into()),
        ("no-upstream", _) => {
            branch.map(|branch| format!("push it with git push -u {remote} {branch}"))
        }
        ("diverged", _) => Some("both sides moved; merge or rebase by hand".into()),
        ("detached", _) => Some("switch to a branch".into()),
        ("ahead", _) => Some("local commits not pushed yet".into()),
        ("behind", _) if report.stashes > 0 => Some("stashed work; review it first".into()),
        _ => None,
    }
}

/// Above this many up-to-date repositories, the terminal shows only a preview.
const COMPACT_ABOVE: usize = 24;
/// How many names the compact preview shows, in natural order.
const COMPACT_PREVIEW: usize = 8;

/// Healthy checkouts are summarised by owner so attention goes where it is needed.
fn clean_summary(
    out: &mut String,
    members: &[usize],
    names: &[String],
    columns: usize,
    paint: ui::Paint,
    verbose: bool,
) {
    let mut listed: Vec<&str> = members
        .iter()
        .filter_map(|index| names.get(*index))
        .map(String::as_str)
        .collect();
    listed.sort_by(|left, right| ui::natural_cmp(left, right));
    let shown = if verbose || listed.len() <= COMPACT_ABOVE {
        listed.len()
    } else {
        COMPACT_PREVIEW
    };
    let hidden = listed.len().saturating_sub(shown);
    let mut owners: Vec<(String, Vec<String>)> = Vec::new();
    for name in listed.into_iter().take(shown) {
        let (owner, leaf) = name.rsplit_once('/').map_or_else(
            || (String::new(), name.to_owned()),
            |(owner, leaf)| (format!("{owner}/"), leaf.to_owned()),
        );
        match owners.last_mut() {
            Some((last, leaves)) if *last == owner => leaves.push(leaf),
            _ => owners.push((owner, vec![leaf])),
        }
    }
    // Flow owners one after another; a new owner starts with its dimmed prefix.
    let mut line = String::from("   ");
    let mut length = 3_usize;
    for (owner, leaves) in owners {
        for (position, leaf) in leaves.iter().enumerate() {
            let prefix = if position == 0 { owner.as_str() } else { "" };
            let gap = match (length > 3, position) {
                (false, _) => 0,
                (true, 0) => 4,
                (true, _) => 2,
            };
            let size = ui::width(prefix).saturating_add(ui::width(leaf));
            if length > 3 && length.saturating_add(gap).saturating_add(size) > columns {
                let _ = writeln!(out, "{line}");
                line = String::from("   ");
                length = 3;
            } else {
                line.push_str(&" ".repeat(gap));
                length = length.saturating_add(gap);
            }
            let _ = write!(line, "{}{leaf}", paint.paint(ui::DIM, prefix));
            length = length.saturating_add(size);
        }
    }
    let _ = writeln!(out, "{line}");
    if hidden > 0 {
        let more = format!("… and {hidden} more (use --verbose to list all)");
        let _ = writeln!(out, "   {}", paint.paint(ui::DIM, more));
    }
    out.push('\n');
}

/// Timing, the source of the data, and the one next step worth taking.
fn footer(out: &mut String, reports: &[Report], view: &View<'_>, paint: ui::Paint) {
    let count = |group: Group| {
        reports
            .iter()
            .filter(|report| Group::of(report) == group)
            .count()
    };
    let seconds = view.elapsed.as_secs_f64();
    let action = match view.mode {
        Mode::Status => "fetched",
        Mode::Cached | Mode::SyncPlan => "inspected",
        Mode::Sync => "synced",
    };
    let mut summary = format!(
        " {} {action} in {seconds:.1}s",
        plural(reports.len(), "repository", "repositories")
    );
    if matches!(view.mode, Mode::Cached | Mode::SyncPlan) {
        summary.push_str(" from cached remote refs");
    }
    let confirmed = reports.iter().filter(|report| report.confirmed).count();
    if confirmed > 0 {
        let _ = write!(
            summary,
            " · {confirmed} confirmed current by GitHub without fetching"
        );
    }
    let _ = writeln!(out, "{}", paint.paint(ui::DIM, summary));
    let pending = count(Group::Update);
    let next = match view.mode {
        Mode::Status | Mode::Cached if pending > 0 => Some(format!(
            "run {} to update {}",
            paint.paint(ui::BOLD, "repot sync"),
            plural(pending, "repository", "repositories")
        )),
        Mode::SyncPlan if pending > 0 => Some(format!(
            "run {} to apply",
            paint.paint(ui::BOLD, "repot sync")
        )),
        _ if reports.is_empty() => Some(format!(
            "clone one with {}",
            paint.paint(ui::BOLD, "repot clone owner/name")
        )),
        _ => None,
    };
    if let Some(next) = next {
        let _ = writeln!(out, " {} {next}", paint.paint(ui::INFO, "→"));
    }
}

fn terminal_report(reports: &[Report], view: &View<'_>) -> String {
    let paint = ui::Paint::stdout();
    let columns = ui::terminal_width();
    let names: Vec<String> = reports
        .iter()
        .map(|report| ui::repository_name(&report.path, view.roots))
        .collect();
    let branches: Vec<String> = reports
        .iter()
        .map(|report| {
            report
                .branch
                .as_deref()
                .map_or_else(|| "—".to_owned(), ui::visible)
        })
        .collect();
    let listed = |report: &&Report| Group::of(report) != Group::Clean;
    let name_width = reports
        .iter()
        .zip(&names)
        .filter(|(report, _)| listed(report))
        .map(|(_, name)| ui::width(name))
        .max()
        .unwrap_or_default()
        .min(columns / 3);
    let branch_width = reports
        .iter()
        .zip(&branches)
        .filter(|(report, _)| listed(report))
        .map(|(_, branch)| ui::width(branch))
        .max()
        .unwrap_or_default()
        .min(18);
    let mut out = String::from("\n");
    let mut groups: Vec<Group> = reports.iter().map(Group::of).collect();
    groups.sort_unstable();
    groups.dedup();
    for group in groups {
        let mut members: Vec<usize> = (0..reports.len())
            .filter(|index| {
                reports
                    .get(*index)
                    .is_some_and(|report| Group::of(report) == group)
            })
            .collect();
        // Natural order, so repo2 comes before repo10 whatever the path order.
        members.sort_by(|left, right| match (names.get(*left), names.get(*right)) {
            (Some(left), Some(right)) => ui::natural_cmp(left, right),
            _ => Ordering::Equal,
        });
        let (symbol, title, style) = group.heading(view.mode);
        let advice = group
            .advice()
            .map(|advice| format!("  {}", paint.paint(ui::DIM, format!("· {advice}"))))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            " {} {}  {}{advice}",
            paint.paint(style.bold(), symbol),
            paint.paint(ui::BOLD, title),
            paint.paint(ui::DIM, members.len())
        );
        if group == Group::Clean {
            clean_summary(&mut out, &members, &names, columns, paint, view.verbose);
            continue;
        }
        for index in members {
            let (Some(report), Some(name), Some(branch)) =
                (reports.get(index), names.get(index), branches.get(index))
            else {
                continue;
            };
            let name = ui::pad(&ui::truncate(name, name_width), name_width);
            let branch = ui::pad(&ui::truncate(branch, branch_width), branch_width);
            let facts = facts(report, paint).join(&paint.paint(ui::DIM, " · "));
            let mut line = format!(
                "   {}  {}  {}",
                paint.paint(ui::BOLD, name),
                paint.paint(ui::DIM, branch),
                facts
            );
            if let Some(hint) = hint(report) {
                let _ = write!(line, "  {}", paint.paint(ui::DIM, format!("· {hint}")));
            }
            let _ = writeln!(out, "{}", line.trim_end());
        }
        out.push('\n');
    }
    footer(&mut out, reports, view, paint);
    out
}

#[cfg(test)]
mod render_tests {
    use super::*;

    fn with_action(name: &str, state: &str, action: &str) -> Report {
        let mut report = Report::empty(Path::new(&format!("/root/github.com/{name}")));
        state.clone_into(&mut report.state);
        action.clone_into(&mut report.action);
        report
    }

    fn plain(text: &str) -> String {
        let mut plain = String::new();
        let mut escaped = false;
        for character in text.chars() {
            if escaped {
                escaped = character != 'm';
            } else if character == '\u{1b}' {
                escaped = true;
            } else {
                plain.push(character);
            }
        }
        plain
    }

    fn render_terminal(reports: &[Report], verbose: bool) -> String {
        let roots = [PathBuf::from("/root")];
        let view = View {
            roots: &roots,
            mode: Mode::Status,
            elapsed: Duration::from_millis(5),
            verbose,
        };
        plain(&terminal_report(reports, &view))
    }

    /// The `ownerN/repoM` numbers in the order they are listed.
    fn listed_numbers(text: &str) -> Vec<u32> {
        text.split_whitespace()
            .filter_map(|token| {
                token
                    .trim_start_matches("owner/")
                    .strip_prefix("repo")
                    .and_then(|number| number.parse().ok())
            })
            .collect()
    }

    #[test]
    fn healthy_group_is_previewed_in_natural_order_unless_verbose() {
        let reports: Vec<Report> = (1..=200)
            .map(|number| with_action(&format!("owner/repo{number}"), "synced", "none"))
            .collect();
        let compact = render_terminal(&reports, false);
        assert!(compact.contains("Up to date  200"), "{compact}");
        assert!(
            compact.contains("… and 192 more (use --verbose to list all)"),
            "{compact}"
        );
        assert_eq!(listed_numbers(&compact), (1..=8).collect::<Vec<_>>());

        let verbose = render_terminal(&reports, true);
        assert!(!verbose.contains("use --verbose"), "{verbose}");
        assert_eq!(listed_numbers(&verbose), (1..=200).collect::<Vec<_>>());
    }

    #[test]
    fn small_healthy_groups_list_every_name_naturally() {
        let reports: Vec<Report> = [10, 2, 1, 9]
            .into_iter()
            .map(|number| with_action(&format!("owner/repo{number}"), "synced", "none"))
            .collect();
        let text = render_terminal(&reports, false);
        assert!(!text.contains("more (use --verbose"), "{text}");
        assert_eq!(listed_numbers(&text), vec![1, 2, 9, 10]);
    }

    #[test]
    fn attention_groups_are_listed_in_natural_order() {
        let reports = [
            with_action("owner/repo10", "diverged", "review"),
            with_action("owner/repo2", "diverged", "review"),
        ];
        let text = render_terminal(&reports, false);
        let second = text.find("owner/repo2").expect("repo2 listed");
        let tenth = text.find("owner/repo10").expect("repo10 listed");
        assert!(second < tenth, "{text}");
    }
}

pub fn probe(path: &Path, args: &[&str], timeout: Duration) -> Result<Option<String>> {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let output = process::run("git", &args, path, timeout)?;
    if !output.success && output.code != Some(1) {
        return Err("Git inspection failed".into());
    }
    Ok(output.success.then(|| {
        output
            .stdout
            .strip_suffix('\n')
            .unwrap_or(&output.stdout)
            .to_owned()
    }))
}

fn required(path: &Path, args: &[&str], timeout: Duration) -> Result<String> {
    if timeout == Duration::from_secs(30) {
        return process::git(path, args);
    }
    probe(path, args, timeout)?.ok_or_else(|| "Git inspection failed".into())
}

/// Are this checkout's tracking refs exactly what GitHub reports? Only then can
/// the fetch be skipped: the upstream branch and the default branch must both
/// exist on GitHub and match, for the remote this inspection uses.
fn confirmed(
    path: &Path,
    remote: &str,
    github: Option<&github::Answer>,
    timeout: Duration,
) -> Result<bool> {
    let Some(github) = github.filter(|github| github.remote == remote) else {
        return Ok(false);
    };
    let Some(upstream_tip) = &github.upstream_tip else {
        return Ok(false);
    };
    let local = |reference: &str| {
        probe(
            path,
            &["rev-parse", "--verify", "--quiet", reference],
            timeout,
        )
    };
    Ok(local(&github.tracking)?.as_ref() == Some(upstream_tip)
        && local(&format!("refs/remotes/{remote}/{}", github.default_branch))?.as_ref()
            == Some(&github.default_tip))
}

/// What one `git status` call says about a checkout: HEAD, dirty entries,
/// stashes and the position against the upstream when it resolves.
struct Snapshot {
    /// Short branch name; `None` when HEAD is detached.
    branch: Option<String>,
    /// `None` when the branch has no commits yet.
    head: Option<String>,
    dirty: Dirty,
    stashes: usize,
    /// Present only when an upstream exists and resolves, as Git reports it.
    ahead_behind: Option<(usize, usize)>,
}

fn read_snapshot(path: &Path, timeout: Duration) -> Result<Snapshot> {
    let mut snapshot = parse_snapshot(&required(
        path,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--ahead-behind",
            "--show-stash",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
        timeout,
    )?)?;
    if !reports_stash_count(timeout) {
        snapshot.stashes = required(path, &["stash", "list"], timeout)?.lines().count();
    }
    Ok(snapshot)
}

/// Porcelain v2 prints the `# stash N` header only from Git 2.35; older Git
/// omits it, which must not read as "no stashes". Asked once per run.
fn reports_stash_count(timeout: Duration) -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        probe(Path::new("/"), &["version"], timeout)
            .ok()
            .flatten()
            .is_some_and(|version| git_at_least(&version, 2, 35))
    })
}

/// Whether `git version X.Y...` output names at least `major.minor`.
fn git_at_least(version: &str, major: u32, minor: u32) -> bool {
    let mut parts = version
        .trim_start_matches("git version ")
        .split(['.', ' '])
        .map(|part| part.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(found_major), Some(found_minor)) => (found_major, found_minor) >= (major, minor),
        _ => false,
    }
}

/// Parses `--porcelain=v2 --branch --show-stash -z`. Counting matches `dirty`:
/// an entry is untracked only when both columns are `?`, and a rename or copy
/// consumes its source path record.
fn parse_snapshot(output: &str) -> Result<Snapshot> {
    let mut snapshot = Snapshot {
        branch: None,
        head: None,
        dirty: Dirty::default(),
        stashes: 0,
        ahead_behind: None,
    };
    let mut records = output.split('\0').filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        if let Some(header) = record.strip_prefix("# ") {
            if let Some(name) = header.strip_prefix("branch.head ") {
                snapshot.branch = (name != "(detached)").then(|| name.to_owned());
            } else if let Some(oid) = header.strip_prefix("branch.oid ") {
                snapshot.head = (oid != "(initial)").then(|| oid.to_owned());
            } else if let Some(counts) = header.strip_prefix("branch.ab ") {
                let mut counts = counts.split_whitespace();
                let ahead = counts
                    .next()
                    .and_then(|value| value.strip_prefix('+'))
                    .and_then(|value| value.parse().ok())
                    .ok_or("invalid ahead count")?;
                let behind = counts
                    .next()
                    .and_then(|value| value.strip_prefix('-'))
                    .and_then(|value| value.parse().ok())
                    .ok_or("invalid behind count")?;
                snapshot.ahead_behind = Some((ahead, behind));
            } else if let Some(count) = header.strip_prefix("stash ") {
                snapshot.stashes = count.parse().map_err(|_| "invalid stash count")?;
            }
            continue;
        }
        let mut fields = record.split(' ');
        match fields.next() {
            Some("?") => {
                snapshot.dirty.untracked = snapshot.dirty.untracked.saturating_add(1);
            }
            Some(kind @ ("1" | "2" | "u")) => {
                let columns = fields.next().ok_or("invalid status record")?;
                let mut columns = columns.chars();
                let staged = columns.next().ok_or("invalid status record")?;
                let unstaged = columns.next().ok_or("invalid status record")?;
                if staged != '.' {
                    snapshot.dirty.staged = snapshot.dirty.staged.saturating_add(1);
                }
                if unstaged != '.' {
                    snapshot.dirty.unstaged = snapshot.dirty.unstaged.saturating_add(1);
                }
                if kind == "2" {
                    records.next().ok_or("missing rename source")?;
                }
            }
            _ => return Err("invalid status record".into()),
        }
    }
    Ok(snapshot)
}

/// Would `git worktree list` show a branch in another worktree? Git keeps
/// linked worktrees under the common directory, so without that directory the
/// listing cannot contain one and need not be run.
fn may_have_linked_worktrees(layout: Option<&crate::git_read::Layout>) -> bool {
    layout.is_none_or(|layout| {
        layout
            .common_dir()
            .join("worktrees")
            .try_exists()
            .unwrap_or(true)
    })
}

const FETCH_FAILED: &str = "fetch failed or timed out; inspect the remote with git";

pub fn inspect(
    path: &Path,
    config: &Config,
    options: &Options,
    fetch: bool,
    github: Option<&github::Answer>,
) -> Result<Report> {
    let timeout = options.timeout;
    let layout = crate::git_read::Layout::open(path);
    let mut report = Report::empty(path);
    // Fetching changes refs, not the worktree, index or stashes, so these facts
    // are read before any fetch and the report keeps them on fetch failure.
    let mut snapshot = read_snapshot(path, timeout)?;
    report.branch.clone_from(&snapshot.branch);
    report.dirty = snapshot.dirty.clone();
    report.stashes = snapshot.stashes;
    let remotes = required(path, &["remote"], timeout)?;
    if remotes.is_empty() {
        report.reason = "no remote configured".into();
        return Ok(report);
    }
    let remote = choose_remote(path, snapshot.branch.as_deref(), &remotes, timeout)?;
    report.remote = Some(remote.clone());
    report.confirmed = fetch && confirmed(path, &remote, github, timeout)?;
    if fetch && !report.confirmed {
        let refspec = format!("+refs/heads/*:refs/remotes/{remote}/*");
        let args: Vec<&OsStr> = [
            "fetch",
            "--prune",
            "--no-tags",
            "--no-prune-tags",
            // Explicit refspecs alone still honor configured opportunistic
            // mappings, which can target local branches. Clear those too.
            "--refmap=",
            "--no-recurse-submodules",
            "--",
            &remote,
            &refspec,
        ]
        .into_iter()
        .map(OsStr::new)
        .collect();
        let fetched = process::run("git", &args, path, timeout);
        if !fetched.as_ref().is_ok_and(|output| output.success) {
            // A cancelled fetch says nothing about the remote.
            if process::cancellation_requested() {
                return Err(process::CANCELLED.into());
            }
            report.state = "fetch-failed".into();
            match fetched {
                Ok(output) => report.fail(output.failure(FETCH_FAILED)),
                Err(error) if error == process::REMOTE_TIMEOUT => {
                    report.fail(process::REMOTE_TIMEOUT);
                }
                Err(_) => report.fail(FETCH_FAILED),
            }
            return Ok(report);
        }
        // The ahead/behind counts must describe the refs the fetch just wrote.
        snapshot = read_snapshot(path, timeout)?;
    }
    let Some(branch) = snapshot.branch.clone() else {
        report.state = "detached".into();
        report.reason = "detached HEAD; choose a branch manually".into();
        return Ok(report);
    };
    let Some(head) = snapshot.head.clone() else {
        report.state = "no-upstream".into();
        report.reason = "branch has no commits".into();
        return Ok(report);
    };
    let upstream = required(
        path,
        &[
            "for-each-ref",
            "--format=%(upstream)",
            &format!("refs/heads/{branch}"),
        ],
        timeout,
    )?;
    if !upstream.is_empty() && !upstream.starts_with(&format!("refs/remotes/{remote}/")) {
        report.state = "no-upstream".into();
        report.reason = "upstream is not a remote-tracking branch".into();
        return Ok(report);
    }
    // Git omits the ahead/behind pair when the upstream does not resolve.
    let upstream_resolves = !upstream.is_empty() && snapshot.ahead_behind.is_some();
    report.state = "no-upstream".into();
    if let Some((ahead, behind)) = snapshot.ahead_behind.filter(|_| upstream_resolves) {
        report.ahead = ahead;
        report.behind = behind;
        report.state = match (ahead, behind) {
            (0, 0) => "synced",
            (0, _) => "behind",
            (_, 0) => "ahead",
            _ => "diverged",
        }
        .into();
    }
    if !report.dirty.clean() {
        report.reason = "working tree has local changes".into();
        return Ok(report);
    }
    if let Some(reason) = blocked_for_inspection(path, &branch, layout.as_ref(), timeout)? {
        report.reason = reason.into();
        return Ok(report);
    }
    match return_plan(
        path,
        layout.as_ref(),
        &branch,
        &head,
        &remote,
        &upstream,
        upstream_resolves,
        options,
        fetch,
        github.filter(|github| github.remote == remote),
    )? {
        Return::Plan(plan) => {
            if ignored_collision(path, &plan.target, timeout)? {
                report.reason = "ignored files would be overwritten".into();
                return Ok(report);
            }
            report.action = "return".into();
            report.reason = format!(
                "return to {} and fast-forward",
                plan.branch.as_deref().unwrap_or_default()
            );
            report.plan = Some(plan);
            return Ok(report);
        }
        Return::Review(reason) => {
            report.reason = reason.into();
            return Ok(report);
        }
        Return::None => {}
    }
    match report.state.as_str() {
        "synced" if report.stashes == 0 => {
            report.action = "none".into();
            report.reason = "up to date".into();
        }
        "behind" => {
            // Only a behind checkout needs the target object id.
            let target = probe(
                path,
                &["rev-parse", "--verify", "--quiet", &upstream],
                timeout,
            )?;
            if let Some(target) = &target
                && ignored_collision(path, target, timeout)?
            {
                report.reason = "ignored files would be overwritten".into();
                return Ok(report);
            }
            report.action = "pull".into();
            report.reason = "fast-forward current branch".into();
            report.plan = target.map(|target| Plan {
                head,
                target,
                reference: upstream,
                branch: None,
                previous_default: None,
            });
        }
        "ahead" if owned(path, &remote, config, timeout)? => {
            report.action = "push".into();
            report.reason = "local commits; push manually when ready".into();
        }
        _ => {
            report.reason = "review branch, upstream and stashes manually".into();
        }
    }
    Ok(report)
}

/// The index and HEAD checks of `blocked`, arranged for inspection: one
/// `ls-files` listing carries both the index flags and the submodule modes,
/// and the worktree listing runs only when linked worktrees can exist.
fn blocked_for_inspection(
    path: &Path,
    branch: &str,
    layout: Option<&crate::git_read::Layout>,
    timeout: Duration,
) -> Result<Option<&'static str>> {
    let entries = required(path, &["ls-files", "-v", "-s", "-z"], timeout)?;
    let mut submodule = false;
    for entry in entries.split('\0').filter(|entry| !entry.is_empty()) {
        if entry
            .chars()
            .next()
            .is_some_and(|flag| flag == 'S' || flag.is_ascii_lowercase())
        {
            return Ok(Some("index flags can hide local edits; review manually"));
        }
        if entry
            .split_once(' ')
            .is_some_and(|(_, rest)| rest.starts_with("160000 "))
        {
            submodule = true;
        }
    }
    if may_have_linked_worktrees(layout) {
        let worktrees = required(path, &["worktree", "list", "--porcelain", "-z"], timeout)?;
        let reference = format!("branch refs/heads/{branch}");
        if worktrees
            .split('\0')
            .filter(|line| *line == reference)
            .count()
            > 1
        {
            return Ok(Some("current branch is checked out in another worktree"));
        }
    }
    match layout.and_then(crate::git_read::Layout::operation_in_progress) {
        Some(true) => return Ok(Some("Git operation in progress")),
        Some(false) => {}
        None => {
            for marker in crate::git_read::OPERATION_MARKERS {
                let location = required(path, &["rev-parse", "--git-path", marker], timeout)?;
                if path.join(location).exists() {
                    return Ok(Some("Git operation in progress"));
                }
            }
        }
    }
    Ok(submodule.then_some("submodules require manual review"))
}

fn choose_remote(
    path: &Path,
    branch: Option<&str>,
    remotes: &str,
    timeout: Duration,
) -> Result<String> {
    // With one remote, every branch configuration resolves to it: a configured
    // name must be a listed remote, and the fallback is the first listed one.
    let mut names = remotes.lines();
    if let (Some(only), None) = (names.next(), names.next()) {
        return Ok(only.into());
    }
    if let Some(branch) = branch
        && let Some(remote) = probe(
            path,
            &["config", "--get", &format!("branch.{branch}.remote")],
            timeout,
        )?
        && remote != "."
        && remotes.lines().any(|known| known == remote)
    {
        return Ok(remote);
    }
    Ok(if remotes.lines().any(|remote| remote == "origin") {
        "origin"
    } else {
        remotes.lines().next().ok_or("no remote")?
    }
    .into())
}

fn dirty(output: &str) -> Result<Dirty> {
    let mut result = Dirty::default();
    let mut records = output.split('\0').filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        let mut chars = record.chars();
        let staged = chars.next().ok_or("invalid status record")?;
        let unstaged = chars.next().ok_or("invalid status record")?;
        if chars.next() != Some(' ') {
            return Err("invalid status record".into());
        }
        if staged == '?' && unstaged == '?' {
            result.untracked = result.untracked.saturating_add(1);
        } else {
            if staged != ' ' {
                result.staged = result.staged.saturating_add(1);
            }
            if unstaged != ' ' {
                result.unstaged = result.unstaged.saturating_add(1);
            }
        }
        if matches!(staged, 'R' | 'C') || matches!(unstaged, 'R' | 'C') {
            records.next().ok_or("missing rename source")?;
        }
    }
    Ok(result)
}

fn blocked(path: &Path, timeout: Duration) -> Result<Option<&'static str>> {
    let flags = required(path, &["ls-files", "-v", "-z"], timeout)?;
    if flags.split('\0').any(|entry| {
        entry.starts_with('S')
            || entry
                .chars()
                .next()
                .is_some_and(|flag| flag.is_ascii_lowercase())
    }) {
        return Ok(Some("index flags can hide local edits; review manually"));
    }
    if let Some(branch) = probe(path, &["symbolic-ref", "--quiet", "HEAD"], timeout)? {
        let worktrees = required(path, &["worktree", "list", "--porcelain", "-z"], timeout)?;
        if worktrees
            .split('\0')
            .filter(|line| *line == format!("branch {branch}"))
            .count()
            > 1
        {
            return Ok(Some("current branch is checked out in another worktree"));
        }
    }
    match crate::git_read::Layout::open(path).and_then(|layout| layout.operation_in_progress()) {
        Some(true) => return Ok(Some("Git operation in progress")),
        Some(false) => {}
        None => {
            for marker in crate::git_read::OPERATION_MARKERS {
                let location = required(path, &["rev-parse", "--git-path", marker], timeout)?;
                if path.join(location).exists() {
                    return Ok(Some("Git operation in progress"));
                }
            }
        }
    }
    let entries = required(path, &["ls-files", "--stage", "-z"], timeout)?;
    if entries
        .split('\0')
        .any(|entry| entry.starts_with("160000 "))
    {
        return Ok(Some("submodules require manual review"));
    }
    Ok(None)
}

/// Would updating to `target` overwrite an ignored local file?
///
/// Git collapses wholly ignored directories (`target/`, `node_modules/`) into
/// one entry, so a Rust or Node checkout yields a handful of entries instead of
/// tens of thousands of files. Only a collapsed directory that the target tree
/// also tracks files inside is expanded again, which keeps the answer identical
/// to comparing every ignored file.
fn ignored_collision(path: &Path, target: &str, timeout: Duration) -> Result<bool> {
    let ignored = required(
        path,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
            "-z",
        ],
        timeout,
    )?;
    if ignored.is_empty() {
        return Ok(false);
    }
    let tracked = required(
        path,
        &["ls-tree", "-r", "--name-only", "-z", target],
        timeout,
    )?;
    let mut expansion_failed = false;
    let collision = collides(&ignored, &tracked, |directory| {
        let files = required(
            path,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
                &format!(":(literal){directory}/"),
            ],
            timeout,
        );
        files.unwrap_or_else(|_| {
            expansion_failed = true;
            String::new()
        })
    });
    if expansion_failed {
        return Err("Git inspection failed".into());
    }
    Ok(collision)
}

/// `ignored` holds NUL-separated ignored files and collapsed directories (with
/// a trailing `/`); `tracked` the NUL-separated files of the target tree.
fn collides(ignored: &str, tracked: &str, mut expand: impl FnMut(&str) -> String) -> bool {
    let files: HashSet<&str> = tracked
        .split('\0')
        .filter(|name| !name.is_empty())
        .collect();
    let directories: HashSet<&str> = files
        .iter()
        .flat_map(|file| {
            file.match_indices('/')
                .filter_map(|(index, _)| file.get(..index))
        })
        .collect();
    // A tracked file at the entry itself or at any of its parents.
    let under_file = |entry: &str| {
        files.contains(entry)
            || entry
                .match_indices('/')
                .filter_map(|(index, _)| entry.get(..index))
                .any(|parent| files.contains(parent))
    };
    for entry in ignored.split('\0').filter(|name| !name.is_empty()) {
        if let Some(directory) = entry.strip_suffix('/') {
            if under_file(directory) {
                return true;
            }
            if directories.contains(directory)
                && expand(directory)
                    .split('\0')
                    .filter(|name| !name.is_empty())
                    .any(|file| under_file(file) || directories.contains(file))
            {
                return true;
            }
        } else if under_file(entry) || directories.contains(entry) {
            return true;
        }
    }
    false
}

fn owned(path: &Path, remote: &str, config: &Config, timeout: Duration) -> Result<bool> {
    let url = required(path, &["remote", "get-url", remote], timeout)?;
    Ok(remote_parts(&url).ok().is_some_and(|(_, parts)| {
        parts.len() >= 2
            && parts
                .first()
                .is_some_and(|owner| config.manifest.settings.owners.contains(owner))
    }))
}

fn default_branch(
    path: &Path,
    layout: Option<&crate::git_read::Layout>,
    remote: &str,
    options: &Options,
    fetch: bool,
) -> Result<Option<String>> {
    if fetch {
        let output = required(
            path,
            &["ls-remote", "--symref", "--", remote, "HEAD"],
            options.timeout,
        )?;
        return Ok(output.lines().find_map(|line| {
            line.strip_prefix("ref: refs/heads/")
                .and_then(|line| line.strip_suffix("\tHEAD"))
                .map(str::to_owned)
        }));
    }
    let prefix = format!("refs/remotes/{remote}/");
    let reference = format!("{prefix}HEAD");
    let target = match layout.and_then(|layout| layout.symbolic_target(&reference)) {
        Some(target) => Some(target),
        None => probe(
            path,
            &["symbolic-ref", "--quiet", &reference],
            options.timeout,
        )?,
    };
    Ok(target.and_then(|reference| reference.strip_prefix(&prefix).map(str::to_owned)))
}

enum Return {
    None,
    Review(&'static str),
    Plan(Plan),
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit evidence inputs keep branch-return safety checks visible"
)]
fn return_plan(
    path: &Path,
    layout: Option<&crate::git_read::Layout>,
    branch: &str,
    head: &str,
    remote: &str,
    upstream: &str,
    upstream_resolves: bool,
    options: &Options,
    fetch: bool,
    github: Option<&github::Answer>,
) -> Result<Return> {
    if upstream.is_empty() {
        return Ok(Return::None);
    }
    // GitHub already told us the default branch. Otherwise: most checkouts sit
    // on the default branch, and when the cached remote HEAD already names the
    // current branch, a second network round trip only to confirm it doubles
    // the cost of status. A stale cache can only hide a possible return.
    let default = if let Some(github) = github {
        github.default_branch.clone()
    } else {
        if default_branch(path, layout, remote, options, false)?.as_deref() == Some(branch) {
            return Ok(Return::None);
        }
        let Some(default) = default_branch(path, layout, remote, options, fetch)? else {
            return Ok(Return::None);
        };
        default
    };
    if default == branch {
        return Ok(Return::None);
    }
    let timeout = options.timeout;
    let Some(target) = probe(
        path,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{remote}/{default}"),
        ],
        timeout,
    )?
    else {
        return Ok(Return::None);
    };
    let ancestor = probe(
        path,
        &["merge-base", "--is-ancestor", head, &target],
        timeout,
    )?
    .is_some();
    let pruned = fetch && !upstream.is_empty() && !upstream_resolves;
    let patch_merged = if !ancestor && pruned {
        let range = format!("{target}..{head}");
        required(path, &["rev-list", "--merges", &range], timeout)?.is_empty()
            && !required(path, &["cherry", &target, head], timeout)?
                .lines()
                .any(|line| line.starts_with('+'))
    } else {
        false
    };
    let merged_on_github = || {
        github.map_or_else(
            || merged_pr(path, remote, branch, head, &default, timeout),
            |github| {
                Ok(github
                    .merged
                    .iter()
                    .any(|(oid, base)| oid == head && *base == default))
            },
        )
    };
    if !ancestor && !patch_merged && !merged_on_github()? {
        return Ok(Return::None);
    }
    let reference = format!("refs/heads/{default}");
    let previous_default = probe(
        path,
        &["rev-parse", "--verify", "--quiet", &reference],
        timeout,
    )?;
    if let Some(oid) = &previous_default
        && probe(
            path,
            &["merge-base", "--is-ancestor", oid, &target],
            timeout,
        )?
        .is_none()
    {
        return Ok(Return::Review("default branch contains local commits"));
    }
    // The current branch is not the default one, so only a linked worktree can
    // hold the default branch.
    if may_have_linked_worktrees(layout)
        && required(path, &["worktree", "list", "--porcelain", "-z"], timeout)?
            .split('\0')
            .any(|line| line == format!("branch {reference}"))
    {
        return Ok(Return::Review(
            "default branch is checked out in another worktree",
        ));
    }
    Ok(Return::Plan(Plan {
        head: head.into(),
        target,
        reference: format!("refs/remotes/{remote}/{default}"),
        branch: Some(default),
        previous_default,
    }))
}

fn merged_pr(
    path: &Path,
    remote: &str,
    branch: &str,
    head: &str,
    default: &str,
    timeout: Duration,
) -> Result<bool> {
    let url = required(path, &["remote", "get-url", remote], timeout)?;
    let Ok((host, parts)) = remote_parts(&url) else {
        return Ok(false);
    };
    if host != "github.com" || parts.len() != 2 {
        return Ok(false);
    }
    let repository = parts.join("/");
    let args: Vec<&OsStr> = [
        "pr",
        "view",
        branch,
        "--repo",
        &repository,
        "--json",
        "state,headRefOid,baseRefName",
    ]
    .into_iter()
    .map(OsStr::new)
    .collect();
    let Ok(output) = process::run("gh", &args, path, timeout) else {
        return Ok(false);
    };
    if !output.success {
        return Ok(false);
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&output.stdout) else {
        return Ok(false);
    };
    Ok(
        value.get("state").and_then(serde_json::Value::as_str) == Some("MERGED")
            && value.get("headRefOid").and_then(serde_json::Value::as_str) == Some(head)
            && value.get("baseRefName").and_then(serde_json::Value::as_str) == Some(default),
    )
}

/// Recheck every local precondition without fetching or changing the saved proof.
pub fn validate_plan(report: &Report, options: &Options) -> Result<()> {
    let path = &report.path;
    let timeout = options.timeout;
    let plan = report.plan.as_ref().ok_or("missing plan")?;
    if probe(
        path,
        &["rev-parse", "--verify", "--quiet", &plan.reference],
        timeout,
    )?
    .as_deref()
        != Some(&plan.target)
        || probe(path, &["rev-parse", "--verify", "--quiet", "HEAD"], timeout)?.as_deref()
            != Some(&plan.head)
        || probe(
            path,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            timeout,
        )? != report.branch
        || !dirty(&required(
            path,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
            timeout,
        )?)?
        .clean()
        || blocked(path, timeout)?.is_some()
        || ignored_collision(path, &plan.target, timeout)?
    {
        return Err("repository changed after inspection".into());
    }
    if let Some(branch) = &plan.branch {
        let reference = format!("refs/heads/{branch}");
        if probe(
            path,
            &["rev-parse", "--verify", "--quiet", &reference],
            timeout,
        )? != plan.previous_default
            || required(path, &["worktree", "list", "--porcelain", "-z"], timeout)?
                .split('\0')
                .any(|line| line == format!("branch {reference}"))
        {
            return Err("default branch changed after inspection".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_header_needs_git_2_35() {
        assert!(git_at_least("git version 2.35.0", 2, 35));
        assert!(git_at_least("git version 2.55.0 (Apple Git-160)", 2, 35));
        assert!(git_at_least("git version 3.0.1", 2, 35));
        assert!(!git_at_least("git version 2.34.1", 2, 35));
        assert!(!git_at_least("git version 2.30.2", 2, 35));
        assert!(!git_at_least("unexpected", 2, 35));
    }

    fn report(state: &str, action: &str, reason: &str, dirty: Dirty, stashes: usize) -> Report {
        let mut report = Report::empty(Path::new("/projects/owner/name"));
        state.clone_into(&mut report.state);
        action.clone_into(&mut report.action);
        reason.clone_into(&mut report.reason);
        report.dirty = dirty;
        report.stashes = stashes;
        report.branch = Some("feature".into());
        report.remote = Some("upstream".into());
        report
    }

    fn untracked() -> Dirty {
        Dirty {
            untracked: 1,
            ..Dirty::default()
        }
    }

    /// The original quadratic comparison, kept as the oracle for `collides`.
    fn oracle(ignored_files: &[String], tracked: &[String]) -> bool {
        ignored_files.iter().any(|name| {
            tracked.iter().any(|entry| {
                Path::new(name).starts_with(entry) || Path::new(entry).starts_with(name)
            })
        })
    }

    #[test]
    fn collapsed_ignored_directories_give_the_same_answer_as_every_file() {
        let names = ["a", "b", "target", "x.rs"];
        let mut random = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |bound: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            usize::try_from(random % u64::try_from(bound).expect("bound")).expect("index")
        };
        let path = |next: &mut dyn FnMut(usize) -> usize| {
            let depth = next(3) + 1;
            (0..depth)
                .map(|_| names[next(names.len())])
                .collect::<Vec<_>>()
                .join("/")
        };
        let mut checked = 0;
        for _ in 0..4000 {
            let tracked: Vec<String> = (0..next(5)).map(|_| path(&mut next)).collect();
            let index: Vec<String> = (0..next(3)).map(|_| path(&mut next)).collect();
            let ignored: Vec<String> = (0..next(6)).map(|_| path(&mut next)).collect();
            // Skip layouts a real worktree cannot have: a path that is both a
            // file and a directory.
            let all: Vec<&String> = index.iter().chain(&ignored).collect();
            if all.iter().any(|left| {
                all.iter()
                    .any(|right| right.starts_with(&format!("{left}/")))
            }) {
                continue;
            }
            if tracked.iter().any(|left| {
                tracked
                    .iter()
                    .any(|right| right.starts_with(&format!("{left}/")))
            }) {
                continue;
            }
            // Collapse like `git ls-files --directory`: the shallowest
            // directory holding only ignored files becomes one entry.
            let mut collapsed: Vec<String> = Vec::new();
            for file in &ignored {
                let parts: Vec<&str> = file.split('/').collect();
                let entry = (1..parts.len())
                    .map(|depth| parts[..depth].join("/"))
                    .find(|directory| {
                        !index
                            .iter()
                            .any(|file| file.starts_with(&format!("{directory}/")))
                    })
                    .map_or_else(|| file.clone(), |directory| format!("{directory}/"));
                if !collapsed.contains(&entry) {
                    collapsed.push(entry);
                }
            }
            let expand = |directory: &str| {
                ignored
                    .iter()
                    .filter(|file| file.starts_with(&format!("{directory}/")))
                    .fold(String::new(), |mut list, file| {
                        list.push_str(file);
                        list.push('\0');
                        list
                    })
            };
            let joined = |items: &[String]| {
                items.iter().fold(String::new(), |mut list, item| {
                    list.push_str(item);
                    list.push('\0');
                    list
                })
            };
            assert_eq!(
                collides(&joined(&collapsed), &joined(&tracked), expand),
                oracle(&ignored, &tracked),
                "ignored {ignored:?} collapsed {collapsed:?} tracked {tracked:?} index {index:?}"
            );
            checked += 1;
        }
        assert!(checked > 1000, "only {checked} valid layouts generated");
    }

    #[test]
    fn local_work_is_separated_from_repositories_that_need_a_decision() {
        let held = report("behind", "review", GENERIC_REASONS[0], untracked(), 0);
        assert!(Group::of(&held) == Group::HeldBack);
        let working = report("synced", "review", GENERIC_REASONS[0], untracked(), 0);
        assert!(Group::of(&working) == Group::Working);
        let stash = report("synced", "review", GENERIC_REASONS[1], Dirty::default(), 1);
        assert!(Group::of(&stash) == Group::Working);
        let diverged = report(
            "diverged",
            "review",
            GENERIC_REASONS[1],
            Dirty::default(),
            0,
        );
        assert!(Group::of(&diverged) == Group::Review);
        // A specific safety reason is never softened into "work in progress".
        let operation = report(
            "synced",
            "review",
            "Git operation in progress",
            untracked(),
            0,
        );
        assert!(Group::of(&operation) == Group::Review);
        let mut failed = held;
        failed.fail("fetch failed");
        assert!(Group::of(&failed) == Group::Failed);
    }

    #[test]
    fn advice_names_the_exact_remote_and_branch() {
        let unpushed = report(
            "no-upstream",
            "review",
            GENERIC_REASONS[1],
            Dirty::default(),
            0,
        );
        assert_eq!(
            hint(&unpushed).as_deref(),
            Some("push it with git push -u upstream feature")
        );
        let specific = report(
            "synced",
            "review",
            "submodules require manual review",
            Dirty::default(),
            0,
        );
        assert_eq!(
            hint(&specific).as_deref(),
            Some("submodules require manual review")
        );
        let remote = report(
            "no-remote",
            "review",
            "no remote configured",
            Dirty::default(),
            0,
        );
        assert!(hint(&remote).is_some_and(|hint| hint.contains("repot publish")));
    }
}
