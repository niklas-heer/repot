//! Bounded subprocesses. Child diagnostics stay private: URLs can contain secrets.

use crate::Result;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The error every subprocess returns once SIGINT or SIGTERM has arrived.
pub const CANCELLED: &str = "operation cancelled";
/// Exit code after Ctrl-C, as shells report a command ended by SIGINT.
pub const INTERRUPTED_EXIT: u8 = 130;
/// Shown instead of a generic failure when SSH rejected an unknown or changed host key.
pub const HOST_KEY: &str = "SSH host key verification failed and repot never prompts; verify the host in ~/.ssh/known_hosts (for example with ssh -T) and retry";
/// Shown instead of a generic failure when a remote asked for credentials repot cannot give.
pub const AUTHENTICATION: &str = "authentication failed and repot never prompts; check ssh-agent or your Git credential helper, then retry";
/// Shown when a remote Git command hits the timeout, which often means a slow network or a waiting SSH agent or credential prompt.
pub const REMOTE_TIMEOUT: &str =
    "git timed out; check your network or any waiting SSH agent or credential prompt, then retry";

#[derive(Default)]
struct Signals {
    cancelled: Arc<AtomicBool>,
    /// Set by SIGINT only, which decides the exit code.
    interrupted: Arc<AtomicBool>,
}

static CANCELLATION: OnceLock<Result<Signals>> = OnceLock::new();

/// Register once before starting CLI work so subprocesses can unwind on signals.
pub fn install_cancellation() -> Result<()> {
    CANCELLATION
        .get_or_init(|| {
            let signals = Signals::default();
            #[cfg(unix)]
            for (signal, flag) in [
                (signal_hook::consts::SIGTERM, &signals.cancelled),
                (signal_hook::consts::SIGINT, &signals.interrupted),
                (signal_hook::consts::SIGINT, &signals.cancelled),
            ] {
                signal_hook::flag::register(signal, Arc::clone(flag))
                    .map_err(|_| "cannot install cancellation handler".to_owned())?;
            }
            Ok(signals)
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

fn signals() -> Option<&'static Signals> {
    CANCELLATION.get().and_then(|result| result.as_ref().ok())
}

pub fn cancellation_requested() -> bool {
    signals().is_some_and(|signals| signals.cancelled.load(Ordering::Relaxed))
}

pub fn interrupted() -> bool {
    signals().is_some_and(|signals| signals.interrupted.load(Ordering::Relaxed))
}

/// A program running in the foreground, such as an editor, handled Ctrl-C
/// itself and then succeeded, so the interrupt was never meant for repot.
pub fn interrupt_handled() {
    if let Some(signals) = signals() {
        signals.interrupted.store(false, Ordering::Relaxed);
    }
}

/// First argument of the re-executed repot that runs one Git command away from
/// the caller's terminal.
const DETACH: &str = "__detached-git";

/// `Some` when this process is that helper. It starts a new session, which has
/// no controlling terminal, so SSH fails at once instead of waiting for a
/// passphrase or host-key answer nobody can give, and then becomes Git. Safe
/// Rust cannot call `setsid` between `fork` and `exec`, hence the extra step.
pub fn run_detached_git() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != DETACH {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        if nix::unistd::setsid().is_err() {
            return Some(ExitCode::FAILURE);
        }
        // Returns only if Git could not be started.
        let _ = Command::new("git").args(args).exec();
    }
    Some(ExitCode::from(127))
}

/// Git commands that may contact a remote. `switch` and `merge` do so to fetch
/// missing objects in partial clones.
fn may_contact_remote(program: &str, args: &[&OsStr]) -> bool {
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        if *argument == "-c" {
            args.next();
            continue;
        }
        return program == "git"
            && ["clone", "fetch", "ls-remote", "push", "switch", "merge"]
                .iter()
                .any(|name| *argument == *name);
    }
    false
}

/// This program, for re-executing. Linux resolves `/proc/self/exe` even when an
/// upgrade replaced the file while repot was running.
fn this_executable() -> std::io::Result<PathBuf> {
    let linux = Path::new("/proc/self/exe");
    if cfg!(target_os = "linux") && linux.exists() {
        return Ok(linux.to_path_buf());
    }
    std::env::current_exe()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteFailure {
    HostKey,
    Authentication,
}

/// Classify Git or SSH diagnostics for missing host keys or credentials.
/// The text itself is never shown or kept.
fn classify_remote_failure(mut diagnostics: File) -> Option<RemoteFailure> {
    let mut bytes = Vec::new();
    if diagnostics.seek(SeekFrom::Start(0)).is_err()
        || diagnostics
            .take(1024 * 1024)
            .read_to_end(&mut bytes)
            .is_err()
    {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    if [
        "Host key verification failed",
        "REMOTE HOST IDENTIFICATION HAS CHANGED",
    ]
    .iter()
    .any(|message| text.contains(message))
    {
        return Some(RemoteFailure::HostKey);
    }
    if [
        // SSH
        "Permission denied (",
        "Permission denied, please try again",
        "Too many authentication failures",
        // Git over HTTPS
        "terminal prompts disabled",
        "could not read Username",
        "could not read Password",
        "Authentication failed for",
    ]
    .iter()
    .any(|message| text.contains(message))
    {
        return Some(RemoteFailure::Authentication);
    }
    None
}

pub struct Output {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    /// Classified failure when a remote Git command could not verify a host key or authenticate.
    remote_failure: Option<RemoteFailure>,
}

impl Output {
    /// The message for a failed command, preferring a classified remote failure hint.
    pub const fn failure(&self, otherwise: &'static str) -> &'static str {
        match self.remote_failure {
            Some(RemoteFailure::HostKey) => HOST_KEY,
            Some(RemoteFailure::Authentication) => AUTHENTICATION,
            None => otherwise,
        }
    }
}

fn timeout_error(program: &str, detach: bool) -> String {
    if detach {
        REMOTE_TIMEOUT.to_owned()
    } else {
        format!("{program} timed out")
    }
}

fn terminate(child: &mut Child) {
    // Kill the leader first: a helper that has not yet started its own session
    // then cannot go on to start anything. Its process group stays addressable
    // until `wait` reaps it.
    let _ = child.kill();
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    let _ = child.wait();
}

fn command(program: &str, args: &[&OsStr], path: &Path, detach: bool) -> Result<Command> {
    let mut command = if detach {
        let executable =
            this_executable().map_err(|error| format!("cannot run {program}: {error}"))?;
        let mut command = Command::new(executable);
        command.arg(DETACH);
        command
    } else {
        Command::new(program)
    };
    // A child must never move the caller's shell, even one that runs `repot cd`.
    command.env_remove("REPOT_CD_FILE");
    // These variables override `current_dir` and could redirect a bulk operation
    // into a different checkout or index when invoked from a Git-aware shell.
    for name in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_PREFIX",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(name);
    }
    if program == "git" {
        command.args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ]);
    }
    command
        .args(args)
        .current_dir(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        // Reflog entries from repot's own clones, switches and fast-forwards
        // read "repot", so they never count as the user's activity.
        .env("GIT_REFLOG_ACTION", "repot")
        .env("GCM_INTERACTIVE", "never")
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "file:https:http:ssh:git:codecommit");
    // The detached helper starts its own session, and with it its own process
    // group; it could not if it already led one.
    #[cfg(unix)]
    if !detach {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    Ok(command)
}

pub fn run(program: &str, args: &[&OsStr], path: &Path, timeout: Duration) -> Result<Output> {
    if cancellation_requested() {
        return Err(CANCELLED.into());
    }
    let detach = cfg!(unix) && may_contact_remote(program, args);
    let mut command = command(program, args, path, detach)?;
    // An unnamed file rather than a pipe: a lingering SSH connection master may
    // keep stderr open long after Git has finished.
    let diagnostics = detach
        .then(tempfile::tempfile)
        .and_then(std::result::Result::ok);
    if let Some(writer) = diagnostics.as_ref().and_then(|file| file.try_clone().ok()) {
        command.stderr(writer);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("cannot capture {program} output"))?;
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut text = String::new();
        // Bound memory even if a broken helper produces unbounded output.
        let result = stdout
            .take(16 * 1024 * 1024 + 1)
            .read_to_string(&mut text)
            .and_then(|_| {
                if text.len() > 16 * 1024 * 1024 {
                    Err(std::io::Error::other("subprocess output limit exceeded"))
                } else {
                    Ok(text)
                }
            });
        let _ = sender.send(result);
    });
    let started = Instant::now();
    // Block on the output instead of polling: the child closing stdout is the
    // common completion signal. Waking at least every 50 ms keeps signal
    // cancellation and the timeout responsive.
    let text = loop {
        if cancellation_requested() {
            terminate(&mut child);
            return Err(CANCELLED.into());
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            terminate(&mut child);
            return Err(timeout_error(program, detach));
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(text) => break text,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                terminate(&mut child);
                return Err(format!("cannot read {program} output"));
            }
        }
    };
    // The child normally exits right after closing stdout; a process that
    // keeps running is still bounded by the same timeout and cancellation.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                terminate(&mut child);
                return Err(error.to_string());
            }
        }
        if cancellation_requested() {
            terminate(&mut child);
            return Err(CANCELLED.into());
        }
        if started.elapsed() >= timeout {
            terminate(&mut child);
            return Err(timeout_error(program, detach));
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    text.map(|text| Output {
        success: status.success(),
        code: status.code(),
        stdout: text,
        remote_failure: (!status.success())
            .then_some(diagnostics)
            .flatten()
            .and_then(classify_remote_failure),
    })
    .map_err(|_| format!("{program} returned unreadable output"))
}

pub fn git(path: &Path, args: &[&str]) -> Result<String> {
    git_optional(path, args)?
        .ok_or_else(|| "Git operation failed; inspect the repository with git".to_owned())
}

pub fn git_optional(path: &Path, args: &[&str]) -> Result<Option<String>> {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let result = run("git", &args, path, Duration::from_secs(30))?;
    if result.success {
        Ok(Some(
            result
                .stdout
                .strip_suffix('\n')
                .unwrap_or(&result.stdout)
                .to_owned(),
        ))
    } else if result.code == Some(1) {
        Ok(None)
    } else {
        Err("Git operation failed; inspect the repository with git".to_owned())
    }
}
