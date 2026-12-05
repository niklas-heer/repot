//! Malformed and stuck Git helpers cannot make a checkout appear safe.

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::env;
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::time::{Duration, Instant};

    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use tempfile::TempDir;

    struct Fixture {
        directory: TempDir,
        git: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let git = env::split_paths(&env::var_os("PATH").expect("PATH"))
                .map(|directory| directory.join("git"))
                .find(|path| path.is_file())
                .expect("installed Git");
            let fixture = Self {
                directory: tempfile::tempdir().expect("isolated fixture"),
                git,
            };
            fixture.git(&["init", "--bare", "--initial-branch=main", "remote.git"]);
            fixture.git(&["clone", "remote.git", "ghq/project"]);
            fixture.git(&[
                "-C",
                "ghq/project",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ]);
            fixture.git(&["-C", "ghq/project", "push", "-u", "origin", "main"]);
            fixture
        }

        fn command(&self, program: &Path) -> Command {
            let mut command = Command::new(program);
            command
                .current_dir(self.directory.path())
                .env("HOME", self.directory.path())
                .env("XDG_CONFIG_HOME", self.directory.path().join("config"))
                .env("XDG_STATE_HOME", self.directory.path().join("state"))
                .env("GHQ_ROOT", self.directory.path().join("ghq"))
                .env("GIT_CONFIG_GLOBAL", self.directory.path().join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Safety test")
                .env("GIT_AUTHOR_EMAIL", "safety@example.invalid")
                .env("GIT_COMMITTER_NAME", "Safety test")
                .env("GIT_COMMITTER_EMAIL", "safety@example.invalid")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_CONFIG_COUNT");
            command
        }

        fn git(&self, args: &[&str]) -> String {
            let output = self
                .command(&self.git)
                .args(args)
                .output()
                .expect("Git runs");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).expect("Git stdout")
        }

        fn repot(&self, args: &[&str], interception: &str) -> Output {
            let bin = self.directory.path().join("bin");
            fs::create_dir_all(&bin).expect("stub directory");
            let stub = bin.join("git");
            fs::write(
                &stub,
                format!("#!/bin/sh\n{interception}\nexec \"$REPOT_REAL_GIT\" \"$@\"\n"),
            )
            .expect("Git stub");
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("executable stub");
            let path = env::join_paths(
                std::iter::once(bin).chain(env::split_paths(&env::var_os("PATH").expect("PATH"))),
            )
            .expect("stub PATH");
            self.command(Path::new(env!("CARGO_BIN_EXE_repot")))
                .args(args)
                .env("PATH", path)
                .env("REPOT_REAL_GIT", &self.git)
                .env("REPOT_CHILD_PID", self.directory.path().join("child-pid"))
                .output()
                .expect("repot runs")
        }
    }

    #[test]
    fn oversized_status_output_is_an_error_and_never_a_clean_checkout() {
        let fixture = Fixture::new();
        let before = fixture.git(&["-C", "ghq/project", "rev-parse", "HEAD"]);
        let output = fixture.repot(&["sync", "--no-fetch", "--json"],
            "for argument do\n  if [ \"$argument\" = status ]; then\n    head -c 16777217 /dev/zero\n    exit 0\n  fi\ndone");
        assert!(!output.status.success());
        let rows: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status JSON");
        assert_eq!(rows[0]["action"], "review");
        assert_eq!(
            fixture.git(&["-C", "ghq/project", "rev-parse", "HEAD"]),
            before
        );
    }

    #[test]
    fn inherited_git_path_overrides_cannot_redirect_repository_inspection() {
        let fixture = Fixture::new();
        fs::write(
            fixture.directory.path().join("ghq/project/local-work"),
            "keep me\n",
        )
        .expect("untracked local work");
        let invalid = fixture.directory.path().join("nonexistent");
        let output = fixture
            .command(Path::new(env!("CARGO_BIN_EXE_repot")))
            .args(["status", "--no-fetch", "--json"])
            .env("GIT_DIR", &invalid)
            .env("GIT_WORK_TREE", &invalid)
            .env("GIT_INDEX_FILE", &invalid)
            .output()
            .expect("repot runs");
        let rows: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status JSON");
        assert_eq!(rows[0]["state"], "synced");
        assert_eq!(rows[0]["action"], "review");
        assert_eq!(rows[0]["dirty"]["untracked"], 1);
    }

    /// Stands in for SSH with a locked key: it asks on the terminal when there
    /// is one, and otherwise gives up the way OpenSSH does.
    const LOCKED_KEY_SSH: &str = "#!/bin/sh\nif (: </dev/tty) 2>/dev/null; then\n  printf 'Enter passphrase: ' >/dev/tty\n  read -r answer </dev/tty\nfi\necho 'git@example.invalid: Permission denied (publickey).' >&2\nexit 255\n";

    /// Stands in for SSH rejecting an unknown host key when there is no terminal.
    const UNKNOWN_HOST_SSH: &str = "#!/bin/sh\nif (: </dev/tty) 2>/dev/null; then\n  printf 'Are you sure you want to continue connecting? ' >/dev/tty\n  read -r answer </dev/tty\nfi\necho 'Host key verification failed.' >&2\nexit 255\n";

    fn ssh_standin(fixture: &Fixture, name: &str, body: &str) -> PathBuf {
        let ssh = fixture.directory.path().join(name);
        fs::write(&ssh, body).expect("SSH stand-in");
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).expect("executable stand-in");
        ssh
    }

    fn locked_key_ssh(fixture: &Fixture) -> PathBuf {
        ssh_standin(fixture, "locked-key-ssh", LOCKED_KEY_SSH)
    }

    #[test]
    fn ssh_cannot_prompt_on_the_callers_terminal_and_the_failure_explains_why() {
        let fixture = Fixture::new();
        let ssh = locked_key_ssh(&fixture);
        for (key, value) in [
            ("core.sshCommand", ssh.to_str().expect("UTF-8 path")),
            ("ssh.variant", "ssh"),
            (
                "remote.origin.url",
                "ssh://git@example.invalid/team/project.git",
            ),
        ] {
            fixture.git(&["-C", "ghq/project", "config", key, value]);
        }
        let pair = native_pty_system()
            .openpty(PtySize::default())
            .expect("open PTY");
        let home = fixture.directory.path();
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_repot"));
        command.args(["status", "--json", "--timeout", "20"]);
        command.cwd(home);
        command.env("HOME", home);
        command.env("XDG_CONFIG_HOME", home.join("config"));
        command.env("XDG_STATE_HOME", home.join("state"));
        command.env("GHQ_ROOT", home.join("ghq"));
        command.env("GIT_CONFIG_GLOBAL", home.join("gitconfig"));
        command.env("GIT_CONFIG_NOSYSTEM", "1");
        command.env_remove("GIT_SSH_COMMAND");
        command.env_remove("GIT_SSH");
        let started = Instant::now();
        let mut child = pair.slave.spawn_command(command).expect("repot in a PTY");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("PTY reader");
        let output = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                bytes.extend_from_slice(&buffer[..count]);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        });
        let status = child.wait().expect("repot exits");
        let elapsed = started.elapsed();
        let output = output.join().expect("PTY output");
        assert!(elapsed < Duration::from_secs(10), "stalled: {output}");
        assert_eq!(status.exit_code(), 1, "{output}");
        assert!(output.contains("fetch-failed"), "{output}");
        assert!(output.contains("authentication failed"), "{output}");
        assert!(!output.contains("timed out"), "{output}");
        assert!(!output.contains("Enter passphrase"), "{output}");
        assert!(!output.contains("Permission denied"), "{output}");
    }

    #[test]
    fn clone_that_cannot_authenticate_says_so_and_keeps_the_users_ssh_command() {
        let fixture = Fixture::new();
        let ssh = locked_key_ssh(&fixture);
        let output = fixture
            .command(Path::new(env!("CARGO_BIN_EXE_repot")))
            .args(["clone", "ssh://git@example.invalid/team/other.git"])
            .env("GIT_SSH_COMMAND", &ssh)
            .env("GIT_SSH_VARIANT", "ssh")
            .output()
            .expect("repot runs");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.contains("authentication failed"), "{errors}");
        assert!(!errors.contains("Permission denied"), "{errors}");
        assert!(
            !fixture
                .directory
                .path()
                .join("ghq/example.invalid")
                .exists()
        );
    }

    #[test]
    fn unknown_ssh_host_key_fails_fast_and_names_known_hosts() {
        let fixture = Fixture::new();
        let ssh = ssh_standin(&fixture, "unknown-host-ssh", UNKNOWN_HOST_SSH);
        let output = fixture
            .command(Path::new(env!("CARGO_BIN_EXE_repot")))
            .args(["clone", "ssh://git@example.invalid/team/other.git"])
            .env("GIT_SSH_COMMAND", &ssh)
            .env("GIT_SSH_VARIANT", "ssh")
            .output()
            .expect("repot runs");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(
            errors.contains("SSH host key verification failed"),
            "{errors}"
        );
        assert!(errors.contains("~/.ssh/known_hosts"), "{errors}");
        assert!(
            !errors.contains("Host key verification failed."),
            "{errors}"
        );
        assert!(
            !fixture
                .directory
                .path()
                .join("ghq/example.invalid")
                .exists()
        );
    }

    #[test]
    fn remote_clone_timeout_mentions_waiting_ssh_agent_or_credential_prompt() {
        let fixture = Fixture::new();
        let ssh = ssh_standin(&fixture, "stalling-agent-ssh", "#!/bin/sh\nsleep 30\n");
        let output = fixture
            .command(Path::new(env!("CARGO_BIN_EXE_repot")))
            .args([
                "clone",
                "--timeout",
                "1",
                "ssh://git@example.invalid/team/other.git",
            ])
            .env("GIT_SSH_COMMAND", &ssh)
            .env("GIT_SSH_VARIANT", "ssh")
            .output()
            .expect("repot runs");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.contains("git timed out"), "{errors}");
        assert!(
            errors.contains("SSH agent or credential prompt"),
            "{errors}"
        );
    }

    #[test]
    fn fetch_timeout_terminates_a_descendant_holding_the_output_pipe() {
        let fixture = Fixture::new();
        let started = Instant::now();
        let output = fixture.repot(&["status", "--timeout", "1", "--json"],
            "for argument do\n  if [ \"$argument\" = fetch ]; then\n    sleep 60 &\n    printf '%s' \"$!\" > \"$REPOT_CHILD_PID\"\n    exit 0\n  fi\ndone");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "fetch timeout did not bound inherited pipe lifetime"
        );
        assert_eq!(output.status.code(), Some(1));
        let rows: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status JSON");
        assert_eq!(rows[0]["state"], "fetch-failed");
        assert_eq!(rows[0]["action"], "review");
        assert!(
            rows[0]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("SSH agent or credential prompt")),
            "{rows}"
        );
        let pid = fs::read_to_string(fixture.directory.path().join("child-pid"))
            .expect("spawned child ID");
        let status = Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .expect("inspect known test child");
        let state = String::from_utf8_lossy(&status.stdout);
        assert!(
            state.trim().is_empty() || state.trim().starts_with('Z'),
            "helper descendant still running: {state}"
        );
    }
}
