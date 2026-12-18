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
            "explain",
            "stats",
            "studio",
            "generate",
            "diagram",
            "import",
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

/// `udb explain` reads the file alone: a line per routine, one routine in full with the
/// text push would load, the same as JSON, and exit 1 for a name the schema lacks.
#[test]
fn explain_shows_what_a_routine_becomes_without_a_database() {
    let directory = tempfile::tempdir().unwrap();
    let schema = "datasource cache {\n  provider \"redis\"\n}\n\nmodel Visit {\n  id Int @id\n  customerId Int\n\n  @@index([customerId])\n}\n\nfunction visits(customerId: Int): Int {\n  return count(Visit where Visit.customerId == customerId)\n}\n\nprocedure forget(customerId: Int) {\n  delete Visit where Visit.customerId == customerId\n}\n";
    std::fs::write(directory.path().join("schema.udb"), schema).unwrap();
    let at = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_udb"))
            .env_remove("DATABASE_URL")
            .current_dir(directory.path())
            .args(args)
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let (code, out, _) = at(&["explain", "schema.udb"]);
    assert_eq!(code, Some(0), "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(
        lines[0].starts_with("function visits(customerId: Int)    datasource cache (redis)")
            && lines[1].contains("FCALL udb_cache_fn_forget"),
        "{out}"
    );
    // A routine named without a file is looked for in the directory's schema.
    for args in [
        &["explain", "schema.udb", "forget"][..],
        &["explain", "forget"],
    ] {
        let (code, out, said) = at(args);
        assert_eq!(code, Some(0), "{said}");
        for part in [
            "procedure forget(customerId: Int)    datasource cache (redis)\n",
            "  call  FCALL udb_cache_fn_forget 0 <16 random bytes> <customerId>\n",
            "  delete Visit where …\n      along the index (customerId), equality on customerId: ZRANGEBYLEX Visit@index:customerId",
            "    | F[\"forget\"] = function(v_customerId)\n",
        ] {
            assert!(out.contains(part), "{part}\n{out}");
        }
        assert!(!out.contains("visits"), "{out}");
    }
    let (code, out, _) = at(&["explain", "schema.udb", "visits", "--json"]);
    assert_eq!(code, Some(0));
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    let routine = &json["routines"][0];
    assert_eq!(
        (
            &routine["kind"],
            &routine["provider"],
            &routine["steps"][0]["depth"]
        ),
        (&"function".into(), &"redis".into(), &0.into())
    );
    assert!(
        routine["steps"][0]["how"][0] == "count(Visit where …)",
        "{out}"
    );
    let (code, _, said) = at(&["explain", "schema.udb", "nope"]);
    assert_eq!(code, Some(1));
    assert!(said.contains("the schema has no routine `nope`"), "{said}");
    let (code, _, said) = at(&["explain", "schema.udb", "forget", "--plan"]);
    assert_eq!(code, Some(2), "{said}");
}

/// `--out` writes one client by hand, whatever the schema's generator blocks say: a Go
/// package unless `--generator` names another client, and nothing for a name that is none.
#[test]
fn generate_out_writes_the_client_generator_names() {
    let directory = tempfile::tempdir().unwrap();
    let schema = directory.path().join("schema.udb");
    std::fs::write(&schema, "model Note {\n  id Int @id\n  body Text\n}\n").unwrap();
    let (schema, at) = (schema.to_str().unwrap(), |name: &str| {
        directory.path().join(name)
    });
    let out = |name: &str| at(name).to_str().unwrap().to_string();

    let (code, _, stderr) = run(&[
        "generate",
        schema,
        "--out",
        &out("crate"),
        "--generator",
        "rust",
        "--package",
        "notes",
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    let manifest = std::fs::read_to_string(at("crate/Cargo.toml")).unwrap();
    assert!(manifest.contains("name = \"notes\""), "{manifest}");
    let module = std::fs::read_to_string(at("crate/src/db.rs")).unwrap();
    assert!(module.contains("pub struct NoteCreate {"), "{module}");
    assert!(at("crate/src/runtime.rs").exists());

    let (code, _, stderr) = run(&[
        "generate",
        schema,
        "--out",
        &out("ts"),
        "--generator",
        "typescript",
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(at("ts/unified_db.ts").exists());

    // Without --generator it is the Go client, as before.
    let (code, _, stderr) = run(&[
        "generate",
        schema,
        "--out",
        &out("go"),
        "--package",
        "notes",
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(at("go/unified_db.go").exists() && !at("go/Cargo.toml").exists());

    for (args, problem) in [
        (
            vec!["--out", "x", "--generator", "mermaid"],
            "use go, rust or typescript",
        ),
        (vec!["--generator", "rust"], "--generator goes with --out"),
        (
            vec!["--out", "x", "--generator"],
            "--generator needs a value",
        ),
    ] {
        let args: Vec<&str> = ["generate", schema].into_iter().chain(args).collect();
        let (code, _, stderr) = run(&args);
        assert_eq!(code, Some(2), "{stderr}");
        assert!(stderr.contains(problem), "{stderr}");
        assert!(!directory.path().join("x").exists());
    }
}

#[test]
fn import_prisma_converts_the_files_named_or_writes_nothing() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/prisma");
    let (schema, domain) = (
        format!("{fixtures}/schema.prisma"),
        format!("{fixtures}/domain.prisma"),
    );
    let (code, stdout, stderr) = run(&["import", "prisma", &schema, &domain]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.starts_with(
        "// Converted from Prisma by `udb import prisma schema.prisma domain.prisma`."
    ));
    udb_schema::parse(&stdout).unwrap();
    // Notes, at their place in the Prisma file, go to standard error.
    assert!(
        stderr.contains("domain.prisma:") && stderr.contains("note: `Membership.team`: onUpdate"),
        "{stderr}"
    );
    // --out writes the same text.
    let directory = tempfile::tempdir().unwrap();
    let out = directory.path().join("schema.udb");
    let out = out.to_str().unwrap();
    let (code, written, _) = run(&["import", "prisma", &schema, &domain, "--out", out]);
    assert_eq!((code, written.as_str()), (Some(0), ""));
    assert_eq!(std::fs::read_to_string(out).unwrap(), stdout);
    // The importer validates what it wrote: `udb validate` agrees.
    let (code, said, stderr) = run(&["validate", out]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(said.contains("valid for PostgreSQL, 5 tables"), "{said}");

    // A refused construct: every refusal as file:line:col, exit 1, nothing written.
    let refused = directory.path().join("bad.prisma");
    std::fs::write(
        &refused,
        "model A {\n  id Int @id\n  b  Decimal\n  @@fulltext([b])\n}\n",
    )
    .unwrap();
    let refused = refused.to_str().unwrap();
    let target = directory.path().join("never.udb");
    let target = target.to_str().unwrap();
    let (code, stdout, stderr) = run(&["import", "prisma", refused, "--out", target]);
    assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
    assert!(
        stderr.contains(&format!("{refused}:3:6: `Decimal`")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("{refused}:4:3: @@fulltext")),
        "{stderr}"
    );
    assert!(
        stderr.contains("2 constructs refused; nothing was written"),
        "{stderr}"
    );
    assert!(!std::path::Path::new(target).exists());

    // Without files it is a wrong command line; its help is there without a database.
    let (code, _, stderr) = run(&["import", "prisma"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(help(&["help", "import", "prisma"]).contains("--out FILE"));
}
