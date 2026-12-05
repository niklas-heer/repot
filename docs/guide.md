# User guide

[← Overview](../README.md) · [Configuration](configuration.md) · [Installation](install.md)

## Command reference

| Command | Purpose |
| --- | --- |
| `repot cd [query]` | Jump to a repository; an inline fuzzy picker opens when several match |
| `repot info [query]` | Branch, sync state, local changes, remote, visits and recent commits |
| `repot open [query]` | Open in your editor, or the forge's web page with `--web` |
| `repot list [query]` | List discovered and registered repositories (`ls` also works) |
| `repot root [--all]` | Show primary or all configured roots |
| `repot status` / `repot sync` | See what needs attention; fast-forward what is safe |
| `repot clone <repo>…` | Clone one or many repositories; safely update with `-u` (`get` also works) |
| `repot new <name>` | Start a local scratch project; `owner/name` creates an empty repository in the tree |
| `repot publish <owner/name>` | Create the remote for a scratch project, push, and move it into the tree |
| `repot scan [path]` / `repot adopt <path>` | Discover repositories outside the tree and bring them in |
| `repot restore` | Clone missing entries from your manifest on a new machine |
| `repot rm` / `repot trash` | Archive a checkout without losing work; list or restore archives |
| `repot doctor` | Find duplicates, renamed or archived GitHub repositories and misplaced checkouts |
| `repot stale [--days N]` | Repositories you have not visited or worked in for N days (default 90) |
| `repot shell-init <shell>` | Print shell integration so `repot cd` can change directory |
| `repot completions <shell>` | Generate bash, zsh, fish or Nushell completions |
| `repot agent-guide` / `repot mcp` | Guide and stdio MCP server for coding agents |

repot never commits, stashes, resets or force-pushes, and only updates a repository by fast-forward.

### Names and compatibility

Commands are named for what you want to do, so they read naturally to someone
new: `cd` to go somewhere, `clone` to bring a repository in, `new` to start one,
`scan` to look for strays. The ghq-style names keep working for muscle memory
and scripts: `jump` runs `cd`, `get` runs `clone`, `find` runs `scan`, and the
hidden `create` and `migrate` commands behave like `new owner/name` and `adopt`.

## Navigation

Root settings and manifest selection are described in [Configuration](configuration.md).

```sh
repot list --json
repot list -p --exact repot
repot cd repot
# Add the appropriate integration to your shell configuration:
eval "$(repot shell-init bash)"    # use zsh in zsh
repot shell-init fish | source    # fish
# Nushell: save `repot shell-init nu` to a file and source that file.
# Optional completions (save/source using your shell's normal convention):
repot completions nu
```

The embedded picker opens inline, directly under your prompt, like `fzf --height`.
It never takes over the screen, so the output you were just reading stays in view,
and it erases itself when you are done. Type to filter, use arrows or Ctrl+N/P to
choose, Enter to go, Escape or Ctrl+C to cancel, and Ctrl+U to clear the query.
Matches are highlighted and the repository name stands out from its owner. It
handles resizing, Ctrl+Z and `NO_COLOR`. Exact and unique matches jump directly;
noninteractive scripts must provide an unambiguous query. Without the shell
wrapper, `cd` prints the selected path, so `cd "$(repot cd query)"` also works. Directory symlinks are not traversed;
linked worktrees can be discovered or registered, and nested submodules are not
listed separately.

### Ranking: where you actually go

With an empty query, the picker lists the repositories you use first. Two
signals decide the order:

- **Frecency.** Every switch into a repository is logged, and recent visits weigh
  more than old ones: a visit in the last hour counts 16, today 8, this week 4,
  this month 2, and anything older 1. A daily habit therefore beats a single
  visit, while the repository you just left stays near the top.
- **Git activity.** Repositories you have not visited yet are ordered by your
  latest own Git activity: the newest HEAD reflog entry (commit, checkout, merge,
  reset, pull). repot labels its own Git operations, so fast-forwards from
  `repot sync` never count as you touching a repository.

While you type, fuzzy matching decides and frecency breaks close calls; it never
adds a repository that does not match.

The shell integration records visits whenever your shell enters a checkout,
however you got there, and `repot cd` records its own selections. Moving between
directories of the same checkout is not a new visit. The log is a small text
file at `$XDG_STATE_HOME/repot/visits` (usually `~/.local/state/repot/visits`)
holding only timestamps and checkout paths; it stays on your machine and is
trimmed to the latest 4,000 visits. Generate the integration with `--no-track`,
for example `repot shell-init zsh --no-track`, to switch tracking off, and delete
the file to forget your history.

### Repository details

`repot info` shows the checkout you are in, `repot info NAME` any other one, and
`repot info` outside a checkout opens the picker. It prints the path, remote,
branch with ahead/behind counts from cached remote refs, staged, modified,
untracked and stashed work, your visits and the five latest commits. `--json`
gives the same data to scripts. Remote URLs never show embedded credentials.

`repot open` opens the checkout you are in (or `repot open NAME`) in the editor
named by `REPOT_EDITOR`, `VISUAL` or `EDITOR`, so a GUI editor can differ from
your terminal editor. `repot open --web` opens the repository's page on its forge,
on the current branch when it is not the default; `BROWSER` overrides the system
opener. Credentials in remote URLs never reach the page URL.

In terminals at least 100 columns wide, the picker shows the same details for
the selected repository beside the results; they load in the background, so
typing never waits for Git.

`list` prints root-relative paths by default, `-p` prints absolute paths, `-e`
matches exact suffixes, and `--unique` prints the shortest unambiguous names.
JSON retains absolute paths. Bare repositories appear in `list`; bulk status and
sync operate on working checkouts. `root --all` prints roots in priority order.

## Cloning, importing and archives

Existing checkouts stay where they are. Use repot for the same Git tasks:

```sh
repot clone owner/project
repot clone -p github.com/owner/project     # SSH
repot clone --shallow --branch main owner/project
repot clone --partial blobless owner/large-project
repot clone --bare owner/project
repot clone --update owner/project         # fast-forward only
repot list | repot clone --parallel        # newline-separated import
repot clone --look owner/project           # cd through shell-init
repot new owner/new-project                # init only; no remote or commit
repot adopt ~/Downloads/project --dry-run
```

`clone` also accepts multiple arguments, `repo@branch`, `--partial treeless`,
`--silent`, `--no-recursive`, and `--vcs git` (or `github` / `codecommit`). Short repository
names honor `ghq.user`, `github.user`, `ghq.completeUser`, and `ghq.defaultHost`.
New clones include submodules by default; `--no-recursive` disables that.
Clones stage privately before an atomic no-overwrite move. Parallel imports use
bounded workers and report failures while completing independent repositories.
`--json` provides structured results and `--timeout` bounds Git operations.

GitHub webpage paths resolve to their repository root; GitLab subgroup paths stay
intact. SCP-style SSH, HTTP(S) and `git://` URLs are supported. Failed HTTP(S)
clones can resolve Git `go-import` metadata with bounded requests, no redirects,
and verified import prefixes. `--vcs git` or URL-scoped `ghq.<url>.vcs = git`
bypasses that fallback. A dry-run does not contact a vanity host, so its final
destination can remain unresolved until cloning.

AWS `codecommit://[profile@]repo` and `codecommit::region://[profile@]repo` retain
ghq's region/repository layout. Region selection uses the explicit URL, then
`AWS_REGION`, `AWS_DEFAULT_REGION`, and finally bounded `aws configure get region`.
These optional cloud URLs require the Git CodeCommit helper for transport. The
AWS CLI is needed only for the fallback region lookup. Ordinary Git hosting
requires neither. Credentials belong in Git/AWS helpers,
never in repository URLs or repot's manifest.

Every mutating command supports `--dry-run`. Updates use repot's safety checks:
dirty, diverged, linked/shared or submodule checkouts may require review. `get -u`
does not switch branches; use `sync` for proven merged-branch return. Bare updates
fetch refs atomically without forcing or pruning. Creation refuses even an empty
existing directory. The target is Git workflows, not ghq's legacy VCS backends.

Removal preserves work instead of deleting it permanently:

```sh
repot rm owner/old-project --dry-run
repot rm owner/old-project
repot trash list
repot trash restore repo-ARCHIVE_ID
```

Archives live in `.repot-trash` under the relevant root and are excluded from
normal discovery. Dirty files, ignored files, commits, stashes and index contents
move together. Restoration refuses an occupied destination. Both operations
require a standalone checkout on the same filesystem; dependent worktrees and
object databases require manual handling.

Path components beginning with `.repot-clone-`, `.repot-new-`, `.repot-create-`
or `.repot-restore-`, and the exact component `.repot-trash`, are reserved for
internal staging and archives. Creation, import and registration reject these
names, including in dry-runs, so a successful operation remains discoverable.

## Status and sync

```sh
repot status --json
repot sync --dry-run
repot sync --jobs 24 --timeout 30
repot sync .                  # only the checkout you are in
repot status alpha --json     # only repositories matching "alpha"
```

Both commands take optional `QUERY` arguments to limit them to some repositories.
A query matches names exactly as `repot list <query>` does, so one that matches
several repositories selects all of them. `.`, a path such as `../project` or
`~/src/project`, or an existing directory selects the checkout that contains it.
Selection happens before any fetch: unselected checkouts are never touched. A
query that matches nothing prints a hint and exits `2`, changing nothing. The
selection works with `--dry-run`, `--json` and every safety rule unchanged.

Status fetches the relevant remote for each checkout with bounded parallelism
(24 at a time by default) and shows a live counter while it works. Each checkout
needs a single connection: the remote's default branch is read from the cached
`origin/HEAD` when the checkout is already on it. Sync updates each checkout as
soon as its own inspection finishes, while other fetches are still running.

For repositories on GitHub, status first asks GitHub for every branch tip in a
few batched requests through `gh` (when it is installed and signed in).
Checkouts whose tracking refs already match are not fetched at all; the footer
says how many GitHub confirmed. The same answers provide the default branch and
merged pull requests, so no per-checkout `ls-remote` or `gh pr view` is needed.
Any error, other host or checkout without an upstream branch is fetched as
usual, and sync still revalidates everything locally before changing anything.
Skipped checkouts do not prune or update their other remote-tracking branches
until a later fetch.

Fetching is dominated by connection setup, especially over SSH. If status still
feels slow, SSH connection sharing lets fetches reuse one authenticated
connection per host:

```sshconfig
Host github.com
  ControlMaster auto
  ControlPath ~/.ssh/control-%C
  ControlPersist 60
```

repot never prompts for credentials. Git commands that can reach a remote run
without a controlling terminal, so SSH cannot stop to ask for a passphrase, a
password or a new host key; the repository fails at once and the report says
whether SSH host-key verification or authentication failed. Load your key with
`ssh-add`, or run `ssh -T` (or `git fetch`) once to accept the host in
`~/.ssh/known_hosts`. Your SSH configuration, `core.sshCommand`,
`GIT_SSH_COMMAND` and `SSH_ASKPASS` apply as usual. When a remote operation
takes more than a few seconds (for example while waiting on a desktop SSH agent
such as 1Password), the spinner notes the wait and a timeout reminds you to
check your network or any pending agent or credential prompt.

Ctrl+C stops running Git and helper processes, prints `operation cancelled` and
exits with code 130. `status` and `sync` then print no partial report;
repositories that `sync` had already updated stay updated.

In a terminal, the report groups repositories by what they need: **Failed**, **Held
back by local changes** (behind, but uncommitted work blocks a fast-forward),
**Needs review**, **Ready to push**, **Ready to update** (or **Updated** after a
sync), **Work in progress** (nothing new upstream, only your own uncommitted work
or stashes), and a compact **Up to date** summary. Each row shows the branch,
commits behind (↓) or ahead (↑), and staged, modified, untracked and stashed work,
followed by a concrete suggestion such as `git push -u origin feature` for an
unpushed branch or `repot publish` for a checkout without a remote. The grouping
is presentation only: JSON `action` values and exit codes are unchanged. The footer
suggests the next step, such as `repot sync`.

Names in every group are listed in natural order, so `repo2` comes before
`repo10`. The **Up to date** group is previewed when it holds more than 24
repositories: the count, the first eight names and `… and N more (use --verbose
to list all)`. Pass `--verbose` to `status` or `sync` to list all of them.
Piped output keeps one tab-separated line per repository, in path order, for
scripts, and `--json` stays the stable machine interface; neither is ever
compacted.
`--no-fetch` or `status --dry-run` uses cached tracking refs. `sync --dry-run` also uses cached refs and
prints that limitation; it does not fetch, write refs, or change the working tree.
JSON is a sorted array with `path`, `state`, `action`, `branch`, dirty counts,
stash count, ahead/behind counts, reason, and whether an action was applied.

Sync only fast-forwards or returns a proven merged branch to the remote default.
It never pushes, deletes branches, commits, stashes, resets, or rebases. Dirty,
detached, diverged, unconfigured-upstream, submodule, and in-progress-operation
checkouts need review. Branch return checks ancestry, patch equivalence after
pruning, or an exact merged GitHub PR head and default base through optional `gh`.
An ahead/diverged default branch or one checked out in another worktree blocks
return. Existing feature branches and their commits are retained.

Exit codes: `0` completed, `1` operational failure, `2` invalid usage (including a
status or sync query that matches no repository), `3` manual review or push
needed, `130` cancelled with Ctrl+C. Failures take precedence over review in a
mixed batch. In Nushell, read exit code 3 with `repot status --json | complete`,
because nu raises a non-zero exit as an error.

## Scratch projects and publishing

```sh
repot new experiment                  # <primary-root>/local/scratch/experiment
repot new experiment --namespace me --dry-run
repot new owner/project               # empty repository at <root>/github.com/owner/project
repot new api --template owner/starter # start from a template's files
# Commit manually when ready, then preview and publish:
repot publish owner/experiment --visibility public --dry-run
repot publish owner/experiment --visibility public
repot publish group/project --forge gitlab --visibility private
# Use --host gitlab.example.com for a self-hosted forge.
```

`--template` takes anything `repot clone` accepts, or a local checkout, and
copies the template's committed files into the new project without its history.
Nothing is committed: the files start out untracked, so the first commit is
yours. Templates work for scratch projects and `owner/name` targets alike; if the
template cannot be cloned, nothing is created.

Publishing requires a clean committed branch, an authenticated `gh` or `glab`, an
explicit target and visibility, and a free destination. It pushes only the inspected
current-branch commit, without force or automatic tags, verifies the remote tip,
then moves the checkout. Existing branches and ignored local files move with it.
`--timeout` bounds forge and Git calls (120 seconds by default). Dry-run performs
read-only prerequisite checks without creating, pushing or moving anything.

After a failed push or move, review the reported state and retry the same command
with `--resume`. Resume requires a matching origin and remote visibility. If remote
creation succeeded before origin could be configured, verify the remote and add
that origin manually first. repot never deletes remote or local progress to roll
back a partial publication.

Scratch creation and relocation refuse all existing destination paths, including
symlinks and concurrent collisions. Moves are atomic within one filesystem;
checkouts with linked worktrees, submodules, borrowed object databases, symlinked Git metadata or separate
worktree configuration require manual handling or registration in place.

## Find duplicates and renamed repositories

Renaming or transferring a repository on GitHub leaves the old checkout behind,
and cloning the new name then gives you two copies. `repot doctor` finds that
and other drift, and prints the command that fixes each finding. It changes
nothing itself.

```sh
repot doctor              # asks GitHub through gh when it is installed
repot doctor --offline    # local checks only
repot doctor --json
repot doctor --fix        # apply fixes, asking before each one
repot doctor --fix --dry-run  # show the planned fixes and skips, change nothing
repot doctor --fix --yes  # apply without asking; never archives a checkout with unique work
```

| Finding | Meaning | Suggested fix |
| --- | --- | --- |
| Duplicate | Two checkouts of the same repository, also across a rename | `repot rm` the stale copy |
| Renamed on GitHub | The remote still uses an old name or owner | `git remote set-url`, then `repot adopt` to move it |
| Not where its remote belongs | The folder no longer matches `host/owner/name` | `repot adopt` |
| Not found on GitHub | Deleted, or not visible to your `gh` account | `repot info` to review |
| Archived on GitHub | Read-only upstream | `repot rm` when you no longer need it |

For duplicates, the checkout already at its current name's location is kept.
Before suggesting removal, doctor lists work that exists only in the stale copy:
changed files, stashes, unpushed commits (with the local branches holding them)
and linked worktrees. If a checkout cannot be inspected, that counts as work to
review, and `--fix --yes` never archives it. `repot rm`
archives the entire checkout, so `repot trash restore` can bring it back. Doctor
exits 3 when it has findings and 0 when everything is where it belongs.

`--fix` applies the same commands, asking before each one and naming any work
that exists only in that checkout. `--fix --yes` runs unattended and never
archives a checkout with such work; relocating moves the work along. Each fix
goes through the normal checks of `repot rm` and `repot adopt`; a renamed
repository first gets its remote URL updated, then moves to its new name's
location. Findings without a safe automatic fix, such as a
repository missing from GitHub, are always left for you.

## Stale repositories

`repot stale` lists repositories you have neither visited nor worked in for 90
days (`--days N` changes that), oldest first, as candidates to archive with
`repot rm`. Each row shows when you last touched it and any work that exists only
there: changed files, stashes, unpushed commits or linked worktrees. At most once
a week, `repot status` ends with a one-line reminder when there are stale
repositories.

## Scan, adopt and restore

```sh
repot scan ~/Projects --json
repot adopt ~/Downloads/project --dry-run
repot adopt ~/Downloads/project
repot adopt ~/.local/share/chezmoi --register
repot restore --dry-run
repot restore --timeout 120 --json
```

`scan` skips known checkouts, symlinks, generated directories and common caches.
`adopt` moves a standalone checkout to its remote's tree location and registers it;
`--register` leaves it in place. Dirty files are preserved when moving. A checkout
without a remote can be registered in place with restoration disabled.

See [Configuration](configuration.md) for TOML, KDL and YAML manifests, path expansion,
comment-preserving registration and dotfiles symlinks.

Restore skips `restore = false` entries and **every** existing destination, including
files and dangling symlinks. It clones up to eight entries at once (`--jobs`);
entries with equal or nested destinations still run one after another in
manifest order. Missing checkouts are cloned into private staging
folders and installed with an atomic no-overwrite rename. One clone failure does
not prevent independent entries from restoring. Submodules are not cloned
recursively. Local absolute/file remotes are supported only for entries with an
explicit destination path; credential-bearing URLs and shell helper protocols are
rejected.
