//! The `unified-db` command line itself: help, version, completions and usage errors.
//! None of it needs a profile or a server, and none of it may create one.
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_unified-db");

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("home");
    let Output {
        status,
        stdout,
        stderr,
    } = Command::new(BIN)
        .env("UNIFIED_DB_HOME", &root)
        .args(args)
        .output()
        .unwrap();
    assert!(!root.exists(), "{args:?} created a profile");
    (
        status.code(),
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

/// Help on standard output, exit 0, nothing on standard error, no colour through a pipe.
fn help(args: &[&str]) -> String {
    let (code, stdout, stderr) = run(args);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{args:?}");
    assert!(!stdout.contains('\x1b'), "{args:?}");
    stdout
}

#[test]
fn root_help_lists_every_command_and_the_exit_codes() {
    for args in [&["--help"][..], &["-h"], &["help"], &[]] {
        let text = help(args);
        for command in [
            "start",
            "ui",
            "studio",
            "status",
            "sql",
            "schema",
            "generate",
            "stop",
            "restart",
            "init",
            "completions",
            "help",
        ] {
            assert!(
                text.contains(&format!("\n    {command}")),
                "{args:?} {command}"
            );
        }
        assert!(text.contains("--home DIR") && text.contains("EXIT CODES"));
        assert!(text.contains("experimental"));
        assert!(!text.contains("_serve"));
    }
}

#[test]
fn every_command_answers_help_instead_of_running() {
    assert_eq!(
        help(&["schema", "push", "--help"]),
        help(&["help", "schema", "push"])
    );
    assert!(help(&["schema", "push", "-h"]).contains("--accept-data-loss"));
    assert!(help(&["schema", "--help"]).contains("rollback"));
    assert!(help(&["schema"]).contains("rollback"));
    assert!(help(&["generate", "--help"]).contains("--lang LANG"));
    assert!(help(&["start", "--help"]).contains("--port PORT"));
    assert!(help(&["--home", "/nowhere", "studio", "-h"]).contains("--web-port PORT"));
    // `--help` is not sent to the server as a statement.
    assert!(help(&["sql", "--help"]).contains("unified-db sql SQL [PARAMETERS_JSON]"));
}

#[test]
fn version_and_completion_scripts_print_to_standard_output() {
    assert_eq!(
        help(&["--version"]),
        format!("unified-db {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(help(&["-V"]), help(&["--version"]));
    for shell in ["bash", "zsh", "fish"] {
        let script = help(&["completions", shell]);
        for word in ["schema", "rollback", "generate", "accept-data-loss", "home"] {
            assert!(script.contains(word), "{shell}: {word}");
        }
        assert!(!script.contains("_serve"), "{shell}");
    }
    assert!(help(&["completions"]).contains("unified-db completions zsh"));
}

#[test]
fn a_wrong_command_line_exits_2_and_says_what_was_meant() {
    let usage = |args: &[&str]| {
        let (code, stdout, stderr) = run(args);
        assert_eq!((code, stdout.as_str()), (Some(2), ""), "{args:?} {stderr}");
        assert!(!stderr.contains('\x1b'));
        stderr
    };
    assert!(usage(&["statsu"]).contains("unknown command 'statsu' — did you mean 'status'?"));
    assert!(usage(&["schema", "psuh"]).contains("did you mean 'push'?"));
    assert!(usage(&["help", "nothing"]).contains("no help for 'nothing'"));
    assert!(usage(&["completions", "tcsh"]).contains("unknown completions command 'tcsh'"));
    assert!(usage(&["stop", "extra"]).contains("unexpected argument 'extra'"));
    assert!(usage(&["statsu"]).contains("unified-db --help"));
}
