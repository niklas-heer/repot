//! Find checkouts that drifted out of place: duplicates of the same repository,
//! repositories renamed or archived on GitHub, and checkouts whose folder no
//! longer matches their remote. Report-only: every finding comes with the
//! command that fixes it, and `repot rm` keeps removed checkouts recoverable.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::config::{Config, remote_parts};
use crate::discovery::{self, Repository};
use crate::work::parallel;
use crate::{Result, process, ui};

#[derive(Debug, clap::Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent command-line flags of one command"
)]
pub struct Options {
    /// Print machine-readable results.
    #[arg(long)]
    pub json: bool,
    /// Skip asking GitHub (through gh) about renames, transfers and archives.
    #[arg(long)]
    pub offline: bool,
    /// Maximum concurrent repositories.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u8).range(1..=32))]
    pub jobs: u8,
    /// Timeout for each Git or gh call, in seconds.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub timeout: u64,
    /// Apply the suggested fixes, asking before each one.
    #[arg(long)]
    pub fix: bool,
    /// With --fix, apply without asking; a checkout with work that exists only
    /// there is never archived, while relocation moves the work along.
    #[arg(long, short = 'y', requires = "fix")]
    pub yes: bool,
    /// With --fix, run the same checks and show the planned fixes, changing nothing.
    #[arg(long, requires = "fix")]
    pub dry_run: bool,
}

/// What GitHub says about a remote.
enum GitHub {
    /// gh was unavailable or the request failed; say nothing.
    Unknown,
    /// Not found, or not visible to the signed-in account.
    Missing,
    Found {
        full_name: String,
        archived: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Duplicate,
    Renamed,
    Misplaced,
    Missing,
    Archived,
}

#[derive(Debug, Serialize)]
pub struct Finding {
    pub kind: Kind,
    pub path: PathBuf,
    /// The checkout or remote this one relates to, if any.
    pub related: Option<String>,
    pub detail: String,
    /// A command that resolves the finding.
    pub fix: String,
    /// Work that exists only in this checkout, worth a look before removing it.
    pub local_work: Option<String>,
    #[serde(skip)]
    action: Action,
}

/// What `--fix` does for a finding: the same thing as its `fix` command.
#[derive(Debug, Clone)]
enum Action {
    /// Archive with `repot rm`.
    Archive,
    /// Optionally point a remote at a new URL, then move with `repot adopt`.
    /// `url` is the remote as it will be once the fix has run.
    Relocate {
        remote: Option<(String, String)>,
        url: String,
    },
    /// Nothing to apply automatically.
    Review,
}

/// What one checkout claims to be, from its remote.
struct Identity {
    path: PathBuf,
    remote: String,
    url: String,
    host: String,
    parts: Vec<String>,
}

impl Identity {
    fn key(&self) -> String {
        key(&self.host, &self.parts)
    }
}

/// Forges treat names case-insensitively; so does duplicate detection.
fn key(host: &str, parts: &[String]) -> String {
    format!("{host}/{}", parts.join("/")).to_lowercase()
}

fn identify(path: &Path) -> Option<Identity> {
    let remotes = process::git_optional(path, &["remote"]).ok()??;
    let remote = if remotes.lines().any(|remote| remote == "origin") {
        "origin"
    } else {
        remotes.lines().next()?
    };
    let url = process::git_optional(path, &["remote", "get-url", "--", remote]).ok()??;
    let (host, parts) = remote_parts(&url).ok()?;
    Some(Identity {
        path: path.to_path_buf(),
        remote: remote.to_owned(),
        url,
        host,
        parts,
    })
}

/// A path to paste into a shell: `~/…` when that is unambiguous, otherwise the
/// quoted absolute path.
fn quoted(path: &Path) -> String {
    let safe = |text: &str| {
        text.chars()
            .all(|character| character.is_ascii_alphanumeric() || "/._-~+".contains(character))
    };
    let short = ui::repository_name(path, &[]);
    if safe(&short) {
        return short;
    }
    let text = ui::visible(&path.to_string_lossy());
    if safe(&text) {
        text
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// Shown when Git cannot say what a checkout holds: unknown work is treated as
/// work that needs a look, never as none.
const UNKNOWN_WORK: &str = "could not inspect local work; review it yourself";

/// Uncommitted files, stashes, commits that no remote has (with the local
/// branches holding them) and linked worktrees. `None` means none of those.
pub fn local_work(path: &Path) -> Option<String> {
    inspect_work(path).map_or_else(
        |_| Some(UNKNOWN_WORK.to_owned()),
        |parts| (!parts.is_empty()).then(|| parts.join(", ")),
    )
}

/// A count printed by `git`, such as `rev-list --count`.
fn number(path: &Path, args: &[&str]) -> Result<usize> {
    process::git(path, args)?
        .trim()
        .parse()
        .map_err(|error| format!("unexpected Git output: {error}"))
}

fn inspect_work(path: &Path) -> Result<Vec<String>> {
    let lines = |args: &[&str]| -> Result<usize> {
        Ok(process::git(path, args)?
            .lines()
            .filter(|line| !line.is_empty())
            .count())
    };
    let changed = lines(&["status", "--porcelain", "--untracked-files=normal"])?;
    let stashes = lines(&["stash", "list", "--format=%H"])?;
    // Commits reachable from any local branch (or detached HEAD) that no
    // remote-tracking ref contains. Which branches hold them is reported too.
    let detached = process::git_optional(path, &["symbolic-ref", "--quiet", "HEAD"])?.is_none();
    let mut candidates: Vec<(String, String)> = process::git(
        path,
        &["for-each-ref", "--format=%(refname)", "refs/heads/"],
    )?
    .lines()
    .map(|refname| {
        let label = refname.strip_prefix("refs/heads/").unwrap_or(refname);
        (refname.to_owned(), label.to_owned())
    })
    .collect();
    if detached {
        candidates.push(("HEAD".to_owned(), "detached HEAD".to_owned()));
    }
    let mut holders = Vec::new();
    for (refname, label) in &candidates {
        let count = number(
            path,
            &[
                "rev-list",
                "--count",
                refname.as_str(),
                "--not",
                "--remotes",
            ],
        )?;
        if count > 0 {
            holders.push(label.as_str());
        }
    }
    let mut unpushed_args = vec!["rev-list", "--count", "--branches"];
    if detached {
        unpushed_args.push("HEAD");
    }
    unpushed_args.extend(["--not", "--remotes"]);
    let unpushed = number(path, &unpushed_args)?;
    // repot rm refuses checkouts with linked worktrees; say so up front.
    let worktrees = process::git(path, &["worktree", "list", "--porcelain"])?
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
        .saturating_sub(1);

    let mut parts = Vec::new();
    for (count, one, many) in [
        (changed, "changed file", "changed files"),
        (stashes, "stash", "stashes"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {}", if count == 1 { one } else { many }));
        }
    }
    if unpushed > 0 {
        let noun = if unpushed == 1 {
            "unpushed commit"
        } else {
            "unpushed commits"
        };
        parts.push(if holders.is_empty() {
            format!("{unpushed} {noun}")
        } else {
            format!("{unpushed} {noun} on {}", holders.join(", "))
        });
    }
    if worktrees > 0 {
        let noun = if worktrees == 1 {
            "linked worktree"
        } else {
            "linked worktrees"
        };
        parts.push(format!("{worktrees} {noun}"));
    }
    Ok(parts)
}

/// Where the tree says a checkout of this remote belongs, relative to a root.
fn misplaced(identity: &Identity, roots: &[PathBuf]) -> Option<PathBuf> {
    for root in roots {
        let root = root.canonicalize().unwrap_or_else(|_| root.clone());
        let Ok(relative) = identity.path.strip_prefix(&root) else {
            continue;
        };
        if relative.starts_with("local") {
            return None;
        }
        let expected: PathBuf = std::iter::once(identity.host.as_str())
            .chain(identity.parts.iter().map(String::as_str))
            .collect();
        let matches = relative
            .to_string_lossy()
            .eq_ignore_ascii_case(&expected.to_string_lossy());
        return (!matches).then(|| root.join(expected));
    }
    None
}

/// Canonical `owner/name` and archive state from GitHub, following renames and
/// transfers.
fn github(identity: &Identity, timeout: Duration) -> GitHub {
    let [owner, name] = identity.parts.as_slice() else {
        return GitHub::Unknown;
    };
    let endpoint = format!("repos/{owner}/{name}");
    let args: Vec<&OsStr> = [
        "api",
        &endpoint,
        "--jq",
        r#".full_name + "\t" + (.archived | tostring)"#,
    ]
    .into_iter()
    .map(OsStr::new)
    .collect();
    let Ok(output) = process::run("gh", &args, &identity.path, timeout) else {
        return GitHub::Unknown;
    };
    if !output.success {
        return if output.stdout.contains("\"status\":\"404\"") {
            GitHub::Missing
        } else {
            GitHub::Unknown
        };
    }
    output
        .stdout
        .trim()
        .split_once('\t')
        .map_or(GitHub::Unknown, |(full_name, archived)| GitHub::Found {
            full_name: full_name.to_owned(),
            archived: archived == "true",
        })
}

fn renamed_url(url: &str, full_name: &str) -> String {
    if url.starts_with("git@") || url.starts_with("ssh://") {
        format!("git@github.com:{full_name}.git")
    } else {
        format!("https://github.com/{full_name}.git")
    }
}

pub fn run(config: &Config, options: &Options) -> Result<u8> {
    let repositories: Vec<Repository> = discovery::discover(config)?;
    let jobs = usize::from(options.jobs);
    let timeout = Duration::from_secs(options.timeout);
    let progress = (!options.json).then(|| ui::Progress::start("Checking", repositories.len()));
    let identities: Vec<Identity> = parallel(&repositories, jobs, progress.as_ref(), |repo| {
        identify(&repo.path)
    })?
    .into_iter()
    .flatten()
    .collect();
    let online = !options.offline
        && process::run("gh", &[OsStr::new("--version")], Path::new("/"), timeout)
            .is_ok_and(|output| output.success);
    let answers = if online {
        let hosted: Vec<&Identity> = identities
            .iter()
            .filter(|identity| identity.host == "github.com")
            .collect();
        if let Some(progress) = &progress {
            progress.phase("Asking GitHub", hosted.len());
        }
        let answers = parallel(&hosted, jobs.min(8), progress.as_ref(), |identity| {
            github(identity, timeout)
        })?;
        hosted
            .into_iter()
            .map(|identity| identity.path.clone())
            .zip(answers)
            .collect()
    } else {
        BTreeMap::new()
    };
    drop(progress);
    let findings = findings(config, &identities, &answers);
    if options.fix && options.dry_run && options.json {
        // The plan alone, so that the output is one JSON document.
        return fix(config, &findings, options);
    }
    render(&findings, identities.len(), online, options.json)?;
    if options.fix && !findings.is_empty() {
        return fix(config, &findings, options);
    }
    Ok(if findings.is_empty() { 0 } else { 3 })
}

fn confirm(question: &str) -> Result<bool> {
    let mut stderr = std::io::stderr().lock();
    let _ = write!(stderr, "{question} [y/N] ");
    let _ = stderr.flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|error| format!("read answer: {error}"))?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
}

/// What `--fix` does with one finding, decided right before it would run.
enum Decision {
    /// Left alone; the reason is shown.
    Skip(String),
    /// Applied; `work` is shown in the question asked first, if any.
    Apply { work: Option<String> },
}

/// Checks a finding against the checkout as it is now, so work that appeared
/// after the scan is never archived unattended. Relocation moves the checkout
/// with its work, so local work never blocks it.
fn decide(finding: &Finding, yes: bool) -> Decision {
    if matches!(finding.action, Action::Review) {
        return Decision::Skip("nothing to apply automatically; look at it yourself".into());
    }
    let work = local_work(&finding.path);
    if !matches!(finding.action, Action::Archive) {
        return Decision::Apply { work };
    }
    if let Some(work) = work.as_ref().filter(|_| yes) {
        return Decision::Skip(if finding.local_work.is_some() {
            format!("it has work that exists only there ({work})")
        } else {
            format!("work appeared since the scan ({work})")
        });
    }
    Decision::Apply { work }
}

/// Runs the checks the fix would run, without changing anything.
fn preview(config: &Config, finding: &Finding) -> Result<()> {
    match &finding.action {
        Action::Archive => crate::repository_ops::check_remove(config, &finding.path),
        Action::Relocate { url, .. } => crate::manifest::check_adopt(config, &finding.path, url),
        Action::Review => Ok(()),
    }
}

/// Performs one fix through the same command it stands for.
fn execute(config: &Config, finding: &Finding) -> Result<u8> {
    match &finding.action {
        Action::Archive => crate::repository_ops::remove(
            config,
            &crate::repository_ops::RemoveOptions {
                query: finding.path.to_string_lossy().into_owned(),
                bare: false,
                dry_run: false,
                json: false,
            },
        ),
        Action::Relocate { remote, .. } => remote
            .as_ref()
            .map_or(Ok(()), |(remote, url)| {
                process::git(&finding.path, &["remote", "set-url", "--", remote, url]).map(|_| ())
            })
            .and_then(|()| crate::manifest::adopt(config, &finding.path, false, false, false)),
        Action::Review => Ok(0),
    }
}

/// Applies the fixes one by one, or with `--dry-run` only plans them. Each goes
/// through the same safety checks as the command it stands for.
fn fix(config: &Config, findings: &[Finding], options: &Options) -> Result<u8> {
    let (yes, dry_run) = (options.yes, options.dry_run);
    if !dry_run && !yes && !std::io::stdin().is_terminal() {
        return Err("--fix asks before each change; add --yes to apply without asking".into());
    }
    let mut planned = Vec::new();
    let (mut applied, mut skipped) = (0_usize, 0_usize);
    for finding in findings {
        let name = ui::repository_name(&finding.path, &config.roots);
        let work = match decide(finding, yes) {
            Decision::Skip(reason) => {
                skipped = skipped.saturating_add(1);
                if dry_run {
                    planned.push(Planned::new(finding, "would-skip", Some(reason)));
                } else {
                    ui::note("·", ui::DIM, &format!("skipped {name}: {reason}"));
                }
                continue;
            }
            Decision::Apply { work } => work,
        };
        if dry_run {
            let only_here = work.map(|work| format!("only here: {work}"));
            match preview(config, finding) {
                Ok(()) if yes => planned.push(Planned::new(finding, "would-apply", None)),
                Ok(()) => planned.push(Planned::new(finding, "would-ask", only_here)),
                Err(error) => {
                    skipped = skipped.saturating_add(1);
                    planned.push(Planned::new(finding, "would-fail", Some(error)));
                }
            }
            continue;
        }
        if !yes {
            let warning = work
                .as_ref()
                .map(|work| format!(" (only here: {work})"))
                .unwrap_or_default();
            if !confirm(&format!("{} {name}{warning}?", finding.fix))? {
                skipped = skipped.saturating_add(1);
                continue;
            }
        }
        match execute(config, finding) {
            Ok(0) => applied = applied.saturating_add(1),
            Ok(_) => skipped = skipped.saturating_add(1),
            Err(error) => {
                ui::error(&format!("{name}: {error}"));
                skipped = skipped.saturating_add(1);
            }
        }
    }
    if dry_run {
        render_plan(config, &planned, options.json)?;
        return Ok(if skipped == 0 { 0 } else { 3 });
    }
    ui::note(
        "✓",
        ui::GOOD,
        &format!("{applied} fixed, {skipped} left for you"),
    );
    Ok(if skipped == 0 { 0 } else { 3 })
}

/// The planned fixes of `--fix --dry-run`, as JSON or as a short list.
fn render_plan(config: &Config, planned: &[Planned], json: bool) -> Result<()> {
    if json {
        crate::ui::line(format_args!(
            "{}",
            serde_json::to_string_pretty(planned).map_err(|error| error.to_string())?
        ))?;
        return Ok(());
    }
    if planned.is_empty() {
        return Ok(());
    }
    let paint = ui::Paint::stdout();
    let mut out = format!(
        "\n {}  {}\n",
        paint.paint(ui::BOLD, "Planned fixes"),
        paint.paint(ui::DIM, "dry run: nothing was changed")
    );
    let mut fixed = 0_usize;
    for plan in planned {
        let name = ui::repository_name(&plan.path, &config.roots);
        let label = format!("{:<11}", plan.outcome.replace('-', " "));
        let detail = match (plan.outcome, &plan.reason) {
            ("would-apply" | "would-ask", reason) => {
                fixed = fixed.saturating_add(1);
                let warning = reason
                    .as_ref()
                    .map(|reason| format!(" ({reason})"))
                    .unwrap_or_default();
                format!("{}{warning}", plan.fix)
            }
            (_, reason) => reason.clone().unwrap_or_default(),
        };
        let _ = writeln!(
            out,
            "   {}  {}  {}",
            paint.paint(ui::INFO, label),
            paint.paint(ui::BOLD, name),
            paint.paint(ui::DIM, detail),
        );
    }
    let left = planned.len().saturating_sub(fixed);
    let _ = writeln!(
        out,
        " {}",
        paint.paint(
            ui::DIM,
            format!("{fixed} would be fixed, {left} would be left for you")
        )
    );
    crate::ui::text(&out)?;
    Ok(())
}

type Answers = BTreeMap<PathBuf, GitHub>;

/// What a checkout really is: GitHub's current name when known.
fn actual(identity: &Identity, answers: &Answers) -> String {
    match answers.get(&identity.path) {
        Some(GitHub::Found { full_name, .. }) => format!("github.com/{full_name}").to_lowercase(),
        _ => identity.key(),
    }
}

/// Checkouts of the same repository under different paths, keeping the one
/// that already sits where its current name belongs.
fn duplicates(config: &Config, identities: &[Identity], answers: &Answers) -> Vec<Finding> {
    let mut findings = Vec::new();
    let actual = |identity: &Identity| actual(identity, answers);
    let mut groups: BTreeMap<String, Vec<&Identity>> = BTreeMap::new();
    for identity in identities {
        groups.entry(actual(identity)).or_default().push(identity);
    }
    for members in groups.values().filter(|members| members.len() > 1) {
        let keep = members
            .iter()
            .find(|identity| {
                identity.key() == actual(identity) && misplaced(identity, &config.roots).is_none()
            })
            .or_else(|| members.first())
            .copied();
        for identity in members {
            let Some(keep) = keep.filter(|keep| keep.path != identity.path) else {
                continue;
            };
            findings.push(Finding {
                kind: Kind::Duplicate,
                path: identity.path.clone(),
                related: Some(ui::repository_name(&keep.path, &config.roots)),
                detail: format!(
                    "same repository as {}",
                    ui::repository_name(&keep.path, &config.roots)
                ),
                fix: format!("repot rm {}", quoted(&identity.path)),
                local_work: local_work(&identity.path),
                action: Action::Archive,
            });
        }
    }
    findings
}

fn findings(config: &Config, identities: &[Identity], answers: &Answers) -> Vec<Finding> {
    let mut findings = duplicates(config, identities, answers);
    let duplicated: Vec<PathBuf> = findings
        .iter()
        .map(|finding| finding.path.clone())
        .collect();
    for identity in identities {
        if duplicated.contains(&identity.path) {
            continue;
        }
        match answers.get(&identity.path) {
            Some(GitHub::Found {
                full_name,
                archived,
            }) => {
                let old = identity.parts.join("/");
                if !full_name.eq_ignore_ascii_case(&old) {
                    let url = renamed_url(&identity.url, full_name);
                    findings.push(Finding {
                        kind: Kind::Renamed,
                        path: identity.path.clone(),
                        related: Some(full_name.clone()),
                        detail: format!("now {full_name} on GitHub (was {old})"),
                        fix: format!(
                            "git -C {path} remote set-url {remote} {url} && repot adopt {path}",
                            path = quoted(&identity.path),
                            remote = identity.remote,
                        ),
                        local_work: None,
                        action: Action::Relocate {
                            remote: Some((identity.remote.clone(), url.clone())),
                            url,
                        },
                    });
                    continue;
                }
                if *archived {
                    findings.push(Finding {
                        kind: Kind::Archived,
                        path: identity.path.clone(),
                        related: None,
                        detail: "archived on GitHub; it will not change anymore".into(),
                        fix: format!("repot rm {}", quoted(&identity.path)),
                        local_work: local_work(&identity.path),
                        action: Action::Archive,
                    });
                }
            }
            Some(GitHub::Missing) => findings.push(Finding {
                kind: Kind::Missing,
                path: identity.path.clone(),
                related: None,
                detail: format!(
                    "{} is not on GitHub, or not visible to you",
                    identity.parts.join("/")
                ),
                fix: format!("repot info {}", quoted(&identity.path)),
                local_work: None,
                action: Action::Review,
            }),
            _ => {}
        }
        if let Some(expected) = misplaced(identity, &config.roots) {
            findings.push(Finding {
                kind: Kind::Misplaced,
                path: identity.path.clone(),
                related: Some(ui::repository_name(&expected, &config.roots)),
                detail: format!(
                    "its remote belongs at {}",
                    ui::repository_name(&expected, &config.roots)
                ),
                fix: format!("repot adopt {}", quoted(&identity.path)),
                local_work: None,
                action: Action::Relocate {
                    remote: None,
                    url: identity.url.clone(),
                },
            });
        }
    }
    findings.sort_by(|left, right| (left.kind, &left.path).cmp(&(right.kind, &right.path)));
    findings
}

/// What `--fix --dry-run` reports for one finding.
#[derive(Serialize)]
struct Planned {
    kind: Kind,
    path: PathBuf,
    fix: String,
    /// `would-apply`, `would-ask`, `would-skip` or `would-fail`.
    outcome: &'static str,
    reason: Option<String>,
}

impl Planned {
    fn new(finding: &Finding, outcome: &'static str, reason: Option<String>) -> Self {
        Self {
            kind: finding.kind,
            path: finding.path.clone(),
            fix: finding.fix.clone(),
            outcome,
            reason,
        }
    }
}

fn render(findings: &[Finding], checked: usize, online: bool, json: bool) -> Result<()> {
    if json {
        crate::ui::line(format_args!(
            "{}",
            serde_json::to_string_pretty(findings).map_err(|error| error.to_string())?
        ))?;
        return Ok(());
    }
    let paint = ui::Paint::stdout();
    let mut out = String::from("\n");
    let mut kinds: Vec<Kind> = findings.iter().map(|finding| finding.kind).collect();
    kinds.dedup();
    for kind in kinds {
        let (symbol, title, style) = match kind {
            Kind::Duplicate => ("⧉", "Duplicates", ui::WARN),
            Kind::Renamed => ("↪", "Renamed on GitHub", ui::WARN),
            Kind::Misplaced => ("⇄", "Not where their remote belongs", ui::WARN),
            Kind::Missing => ("?", "Not found on GitHub", ui::WARN),
            Kind::Archived => ("▣", "Archived on GitHub", ui::INFO),
        };
        let members: Vec<&Finding> = findings
            .iter()
            .filter(|finding| finding.kind == kind)
            .collect();
        let _ = writeln!(
            out,
            " {} {}  {}",
            paint.paint(style.bold(), symbol),
            paint.paint(ui::BOLD, title),
            paint.paint(ui::DIM, members.len())
        );
        for finding in members {
            let _ = writeln!(
                out,
                "   {}  {}",
                paint.paint(ui::BOLD, ui::repository_name(&finding.path, &[])),
                paint.paint(ui::DIM, &finding.detail),
            );
            if let Some(work) = &finding.local_work {
                let _ = writeln!(
                    out,
                    "     {} {}",
                    paint.paint(ui::WARN, "!"),
                    paint.paint(
                        ui::WARN,
                        format!("only here: {work}; review before removing")
                    )
                );
            }
            let _ = writeln!(out, "     {} {}", paint.paint(ui::INFO, "→"), finding.fix);
        }
        out.push('\n');
    }
    if findings.is_empty() {
        let _ = writeln!(
            out,
            " {} {}",
            paint.paint(ui::GOOD.bold(), "✓"),
            paint.paint(ui::BOLD, "Everything is where it belongs")
        );
    }
    let _ = writeln!(
        out,
        " {}",
        paint.paint(
            ui::DIM,
            format!(
                "{checked} {} checked{}",
                if checked == 1 {
                    "repository"
                } else {
                    "repositories"
                },
                if online {
                    " against GitHub"
                } else {
                    "; renames need gh, see repot doctor --help"
                }
            )
        )
    );
    if findings
        .iter()
        .any(|finding| finding.fix.starts_with("repot rm"))
    {
        let _ = writeln!(
            out,
            " {}",
            paint.paint(
                ui::DIM,
                "repot rm archives the checkout with all its work; repot trash restores it"
            )
        );
    }
    crate::ui::text(&out)?;
    Ok(())
}
