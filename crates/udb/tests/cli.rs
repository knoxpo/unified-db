//! The `udb` command line itself: help, version, completions and usage errors. No database.
use std::process::{Command, Output};

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = Command::new(env!("CARGO_BIN_EXE_udb"))
        .env_remove("DATABASE_URL")
        .args(args)
        .output()
        .unwrap();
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
fn root_help_lists_every_command() {
    for args in [&["--help"][..], &["-h"], &["help"], &[]] {
        let text = help(args);
        for command in [
            "validate",
            "format",
            "lsp",
            "info",
            "diff",
            "push",
            "partitions",
            "migrate",
            "tenants",
            "advise",
            "stats",
            "studio",
            "generate",
            "diagram",
            "completions",
            "help",
        ] {
            assert!(
                text.contains(&format!("\n    {command}")),
                "{args:?} {command}"
            );
        }
        assert!(text.contains("--url URL") && text.contains("EXIT CODES"));
    }
}

#[test]
fn every_command_answers_help_without_a_database() {
    assert_eq!(help(&["push", "--help"]), help(&["help", "push"]));
    assert!(help(&["push", "-h"]).contains("--all-tenants"));
    assert!(help(&["--url", "postgres://nowhere", "info", "--help"]).contains("udb info"));
    assert!(help(&["diagram", "--help"]).contains("--format FORMAT"));
    assert!(help(&["generate", "--help"]).contains("--upgrade-runtime"));
    assert_eq!(
        help(&["--version"]),
        format!("udb {}\n", env!("CARGO_PKG_VERSION"))
    );
    for shell in ["bash", "zsh", "fish"] {
        let script = help(&["completions", shell]);
        for word in ["partitions", "all-tenants", "datasource", "upgrade-runtime"] {
            assert!(script.contains(word), "{shell}: {word}");
        }
    }
}

#[test]
fn a_wrong_command_line_exits_2_and_a_failed_command_exits_1() {
    let usage = |args: &[&str]| {
        let (code, stdout, stderr) = run(args);
        assert_eq!((code, stdout.as_str()), (Some(2), ""), "{args:?} {stderr}");
        stderr
    };
    assert!(usage(&["psuh"]).contains("unknown command 'psuh' — did you mean 'push'?"));
    assert!(usage(&["validate", "--prune", "a.udb"]).contains("validate does not take --prune"));
    assert!(usage(&["validate"]).contains("wrong arguments for validate"));
    assert!(usage(&["push", "a.udb", "--url"]).contains("--url needs a value"));
    assert!(usage(&["validate", "a.udb", "--tenant", "t"]).contains("does not take --tenant"));
    assert!(
        usage(&["push", "a.udb", "--tenant", "t", "--all-tenants"]).contains("cannot be combined")
    );
    assert!(usage(&["diagram", "a.udb"]).contains("--format and --out"));
    let (code, _, stderr) = run(&["validate", "/nonexistent/a.udb"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("/nonexistent/a.udb"));
}
