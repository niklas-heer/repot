//! Behaviour of the installed binary, driven as a subprocess.

use std::io;
use std::process::{Command, Output};

fn repot(args: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_repot"))
        .args(args)
        .output()
}

#[test]
fn version_reports_the_package_version() {
    let output = repot(&["--version"]).expect("repot runs");

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("repot {}", env!("CARGO_PKG_VERSION"))
    );
}

/// As in `repot list | true`: the reader is gone before anything is written.
#[test]
fn a_closed_stdout_pipe_is_not_an_error() {
    let home = tempfile::tempdir().expect("isolated HOME");
    let checkout = home.path().join("ghq/example.test/team/project");
    let isolated = |program: &str| {
        let mut command = Command::new(program);
        command
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("GHQ_ROOT", home.path().join("ghq"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_STATE_HOME", home.path().join("state"))
            .env("GIT_CONFIG_GLOBAL", home.path().join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("REPOT_CD_FILE");
        command
    };
    let init = isolated("git")
        .args(["init", "--quiet"])
        .arg(&checkout)
        .status()
        .expect("git init");
    assert!(init.success());

    for (args, expected) in [
        (&["list"][..], 0),
        (&["list", "--json"], 0),
        (&["root"], 0),
        (&["root", "--all"], 0),
        (&["info", "project"], 0),
        (&["info", "project", "--json"], 0),
        (&["cd", "project"], 0),
        (&["doctor", "--offline"], 0),
        (&["doctor", "--offline", "--json"], 0),
        (&["stale", "--days", "1"], 0),
        (&["scan", ".", "--json"], 0),
        (&["trash", "list", "--json"], 0),
        (&["restore", "--dry-run", "--json"], 0),
        (&["new", "scratch-project", "--dry-run"], 0),
        (&["new", "owner/name", "--dry-run"], 0),
        (&["clone", "owner/name", "--dry-run", "--json"], 0),
        // A checkout without a remote still needs review.
        (&["status", "--no-fetch"], 3),
        (&["status", "--no-fetch", "--json"], 3),
        (&["sync", "--dry-run"], 3),
        (&["agent-guide"], 0),
        (&["shell-init", "zsh"], 0),
        (&["completions", "bash"], 0),
        (&["help"], 0),
        (&["help", "status"], 0),
        (&["--help"], 0),
    ] {
        let (reader, writer) = io::pipe().expect("pipe");
        drop(reader);
        let output = isolated(env!("CARGO_BIN_EXE_repot"))
            .args(args)
            .stdout(writer)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(std::process::Child::wait_with_output)
            .expect("repot runs");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(expected), "{args:?}: {errors}");
        assert!(
            !errors.contains("panicked") && !errors.contains("Broken pipe"),
            "{args:?}: {errors}"
        );
    }
}

#[test]
fn bare_invocation_prints_usage_and_fails() {
    let output = repot(&[]).expect("repot runs");

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Usage: repot"));
}
