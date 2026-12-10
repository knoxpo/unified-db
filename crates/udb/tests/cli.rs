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
    // Without a file a command looks for the schema itself (tested below); two is one too many.
    assert!(usage(&["validate", "a.udb", "b.udb"]).contains("wrong arguments for validate"));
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

#[test]
fn a_command_without_a_file_finds_the_schema_of_the_directory_it_runs_in() {
    let directory = tempfile::tempdir().unwrap();
    let at = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_udb"))
            .env_remove("DATABASE_URL")
            .current_dir(directory.path())
            .args(args)
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let schema = "model Note {\n  id Int @id\n}\n";
    // Nothing to find is a wrong command line, and says where a schema is looked for.
    let (code, said) = at(&["validate"]);
    assert_eq!(code, Some(2), "{said}");
    assert!(
        said.contains("no schema file") && said.contains("schema.udb or udb/schema.udb"),
        "{said}"
    );
    // In a folder of its own, beside where its migrations go.
    std::fs::create_dir(directory.path().join("udb")).unwrap();
    std::fs::write(directory.path().join("udb/schema.udb"), schema).unwrap();
    let (code, said) = at(&["validate"]);
    assert_eq!((code, said.as_str()), (Some(0), "schema: udb/schema.udb\n"));
    // The same for a command with a word before the file. It gets as far as needing a
    // database, which this test has none of: not a wrong command line.
    let (code, said) = at(&["migrate", "status"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.starts_with("schema: udb/schema.udb\n"), "{said}");
    // Two candidates are refused, not chosen between.
    std::fs::write(directory.path().join("schema.udb"), schema).unwrap();
    let (code, said) = at(&["validate"]);
    assert_eq!(code, Some(2), "{said}");
    assert!(
        said.contains("both schema.udb and udb/schema.udb exist"),
        "{said}"
    );
    // A named file is used as named, and nothing is announced.
    let (code, said) = at(&["validate", "schema.udb"]);
    assert_eq!((code, said.as_str()), (Some(0), ""));
    std::fs::remove_file(directory.path().join("udb/schema.udb")).unwrap();
    let (code, said) = at(&["validate"]);
    assert_eq!((code, said.as_str()), (Some(0), "schema: schema.udb\n"));
    // A command that takes no file is not handed one.
    let (code, _) = at(&["lsp", "extra"]);
    assert_eq!(code, Some(2));
}
