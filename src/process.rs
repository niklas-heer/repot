//! Bounded subprocesses. Child diagnostics stay private: URLs can contain secrets.

use crate::Result;
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The error every subprocess returns once SIGINT or SIGTERM has arrived.
pub const CANCELLED: &str = "operation cancelled";
/// Exit code after Ctrl-C, as shells report a command ended by SIGINT.
pub const INTERRUPTED_EXIT: u8 = 130;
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

pub struct Output {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
}

fn terminate(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn command(program: &str, args: &[&OsStr], path: &Path) -> Command {
    let mut command = Command::new(program);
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
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

pub fn run(program: &str, args: &[&OsStr], path: &Path, timeout: Duration) -> Result<Output> {
    if cancellation_requested() {
        return Err(CANCELLED.into());
    }
    let mut child = command(program, args, path)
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
            return Err(format!("{program} timed out"));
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
            return Err(format!("{program} timed out"));
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    text.map(|text| Output {
        success: status.success(),
        code: status.code(),
        stdout: text,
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
