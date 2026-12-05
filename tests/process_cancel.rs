//! Signals unwind the CLI and terminate Git/helper descendants before returning.

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::env;
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use nix::sys::signal::{Signal, kill, killpg};
    use nix::unistd::Pid;

    struct Running {
        child: Child,
        helper: PathBuf,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            if let Ok(text) = fs::read_to_string(&self.helper)
                && let Ok(pid) = text.parse::<i32>()
            {
                let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn assert_cancelled(signal: Signal) {
        let directory = tempfile::tempdir().expect("isolated HOME");
        let root = directory.path();
        let bin = root.join("bin");
        fs::create_dir(&bin).expect("helper directory");
        let git = real_git();
        let shim = bin.join("git");
        fs::write(&shim, "#!/bin/sh\nfor argument do\n if [ \"$argument\" = init ]; then\n  printf '%s' \"$$\" > \"$TEST_HELPER\"\n  sleep 60 &\n  printf '%s' \"$!\" > \"$TEST_DESCENDANT\"\n  wait\n fi\ndone\nexec \"$TEST_GIT\" \"$@\"\n")
            .expect("Git shim");
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).expect("executable shim");
        let path = env::join_paths(
            std::iter::once(bin).chain(env::split_paths(&env::var_os("PATH").expect("PATH"))),
        )
        .expect("helper PATH");
        let helper = root.join("helper-pid");
        let descendant = root.join("descendant-pid");
        let child = Command::new(env!("CARGO_BIN_EXE_repot"))
            .args(["new", "cancelled"])
            .current_dir(root)
            .env("HOME", root)
            .env("GHQ_ROOT", root.join("repos"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("REPOT_CD_FILE")
            .env("PATH", path)
            .env("TEST_GIT", git)
            .env("TEST_HELPER", &helper)
            .env("TEST_DESCENDANT", &descendant)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("repot process");
        let mut running = Running { child, helper };
        let started = Instant::now();
        while !descendant.exists() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(descendant.exists(), "Git helper started");
        kill(
            Pid::from_raw(i32::try_from(running.child.id()).expect("PID")),
            signal,
        )
        .expect("send cancellation");
        let cancelled = Instant::now();
        let status = loop {
            if let Some(status) = running.child.try_wait().expect("child state") {
                break status;
            }
            assert!(
                cancelled.elapsed() < Duration::from_secs(5),
                "cancellation deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let expected = if signal == Signal::SIGINT { 130 } else { 1 };
        assert_eq!(
            status.code(),
            Some(expected),
            "orderly CLI failure, not signal death"
        );
        assert!(!root.join("repos/local/scratch/cancelled").exists());
        let scratch = root.join("repos/local/scratch");
        assert_eq!(
            fs::read_dir(scratch).expect("scratch parent").count(),
            0,
            "staging unwound"
        );
        assert_gone(&fs::read_to_string(descendant).expect("descendant PID"));
        let mut errors = String::new();
        running
            .child
            .stderr
            .take()
            .expect("stderr")
            .read_to_string(&mut errors)
            .expect("diagnostics");
        assert!(
            errors.contains("operation cancelled"),
            "sanitized cancellation diagnostic: {errors}"
        );
    }

    fn real_git() -> PathBuf {
        env::split_paths(&env::var_os("PATH").expect("PATH"))
            .map(|directory| directory.join("git"))
            .find(|path| path.is_file())
            .expect("real Git")
    }

    fn isolated(root: &Path, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(root)
            .env("HOME", root)
            .env("GHQ_ROOT", root.join("repos"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Cancel test")
            .env("GIT_AUTHOR_EMAIL", "cancel@example.invalid")
            .env("GIT_COMMITTER_NAME", "Cancel test")
            .env("GIT_COMMITTER_EMAIL", "cancel@example.invalid")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("REPOT_CD_FILE");
        command
    }

    /// One checkout with an upstream, so `status` and `sync` have something to fetch.
    fn checkout_with_remote(root: &Path) {
        for args in [
            &["init", "--bare", "--initial-branch=main", "remote.git"][..],
            &["clone", "remote.git", "repos/project"],
            &[
                "-C",
                "repos/project",
                "commit",
                "--allow-empty",
                "-m",
                "one",
            ],
            &["-C", "repos/project", "push", "-u", "origin", "main"],
        ] {
            let output = isolated(root, &real_git())
                .args(args)
                .output()
                .expect("Git runs");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    /// Interrupts a fetch that is waiting on a helper, as Ctrl-C would.
    fn assert_interrupted_fetch(command: &str) {
        let directory = tempfile::tempdir().expect("isolated HOME");
        let root = directory.path();
        checkout_with_remote(root);
        let bin = root.join("bin");
        fs::create_dir(&bin).expect("helper directory");
        let shim = bin.join("git");
        fs::write(&shim, "#!/bin/sh\nfor argument do\n if [ \"$argument\" = fetch ]; then\n  printf '%s' \"$$\" > \"$TEST_HELPER\"\n  sleep 60 &\n  printf '%s' \"$!\" > \"$TEST_DESCENDANT\"\n  wait\n fi\ndone\nexec \"$TEST_GIT\" \"$@\"\n")
            .expect("Git shim");
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).expect("executable shim");
        let path = env::join_paths(
            std::iter::once(bin).chain(env::split_paths(&env::var_os("PATH").expect("PATH"))),
        )
        .expect("helper PATH");
        let helper = root.join("helper-pid");
        let descendant = root.join("descendant-pid");
        let child = isolated(root, Path::new(env!("CARGO_BIN_EXE_repot")))
            .args([command, "--json"])
            .env("PATH", path)
            .env("TEST_GIT", real_git())
            .env("TEST_HELPER", &helper)
            .env("TEST_DESCENDANT", &descendant)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("repot process");
        let mut running = Running { child, helper };
        let started = Instant::now();
        while fs::read_to_string(&descendant).map_or(true, |pid| pid.is_empty())
            && started.elapsed() < Duration::from_secs(10)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(descendant.exists(), "fetch helper started");
        kill(
            Pid::from_raw(i32::try_from(running.child.id()).expect("PID")),
            Signal::SIGINT,
        )
        .expect("send interrupt");
        let interrupted = Instant::now();
        let status = loop {
            if let Some(status) = running.child.try_wait().expect("child state") {
                break status;
            }
            assert!(
                interrupted.elapsed() < Duration::from_secs(5),
                "cancellation deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut output = String::new();
        running
            .child
            .stdout
            .take()
            .expect("stdout")
            .read_to_string(&mut output)
            .expect("report");
        let mut errors = String::new();
        running
            .child
            .stderr
            .take()
            .expect("stderr")
            .read_to_string(&mut errors)
            .expect("diagnostics");
        assert_eq!(status.code(), Some(130), "{output}{errors}");
        assert!(output.is_empty(), "no partial report: {output}");
        assert!(errors.contains("operation cancelled"), "{errors}");
        assert_gone(&fs::read_to_string(descendant).expect("descendant PID"));
    }

    fn assert_gone(pid: &str) {
        // A killed process can take a moment to leave the process table.
        let started = Instant::now();
        loop {
            let output = Command::new("ps")
                .args(["-o", "stat=", "-p", pid.trim()])
                .output()
                .expect("inspect helper");
            let state = String::from_utf8_lossy(&output.stdout);
            if state.trim().is_empty() || state.trim().starts_with('Z') {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "helper still live: {state}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn interrupted_status_is_cancelled_instead_of_a_failed_fetch() {
        assert_interrupted_fetch("status");
    }

    #[test]
    fn interrupted_sync_is_cancelled_instead_of_a_failed_fetch() {
        assert_interrupted_fetch("sync");
    }

    #[test]
    fn sigterm_unwinds_staging_and_kills_git_helper_group() {
        assert_cancelled(Signal::SIGTERM);
    }

    #[test]
    fn sigint_unwinds_staging_and_kills_git_helper_group() {
        assert_cancelled(Signal::SIGINT);
    }
}
