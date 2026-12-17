//! The language reference of the documentation site against the compiler. Every ```udb block of
//! `apps/docs/content/docs/reference/{schema,functions}.md` is text of one of the reference
//! schemas in `apps/docs/content/examples/`, and every tab of output under a block is what
//! `udb explain` and `udb generate` make of it. No database.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn udb(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_udb"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "udb {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// One reference schema: its text, its routines' output by (name, provider), and the text of
/// the clients generated from it.
struct Fixture {
    text: String,
    emitted: BTreeMap<(String, String), String>,
    clients: String,
}

fn fixture(name: &str) -> Fixture {
    let source = root().join("apps/docs/content/examples").join(name);
    let text = fs::read_to_string(&source).unwrap();
    let path = source.to_str().unwrap();
    let explained: serde_json::Value =
        serde_json::from_str(&udb(&["explain", path, "--json"])).unwrap();
    let mut emitted = BTreeMap::new();
    for routine in explained["routines"].as_array().unwrap() {
        let field = |key: &str| routine[key].as_str().unwrap().to_string();
        emitted.insert((field("name"), field("provider")), field("emitted"));
    }
    // Generated into a directory of its own, so the repository stays as it is.
    let directory = tempfile::tempdir().unwrap();
    let copy = directory.path().join(name);
    fs::copy(&source, &copy).unwrap();
    let mut clients = String::new();
    if text.contains("generator ") {
        udb(&["generate", copy.to_str().unwrap()]);
        for sub in ["typescript", "go"] {
            for entry in fs::read_dir(directory.path().join(sub)).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    clients.push_str(&fs::read_to_string(path).unwrap());
                    clients.push('\n');
                }
            }
        }
    }
    Fixture {
        text,
        emitted,
        clients,
    }
}

/// A fenced block of a page: its language, the `::tab` label it sits under in a
/// `::tabs output` group, and its text.
struct Block {
    lang: String,
    tab: Option<String>,
    text: String,
    line: usize,
}

fn blocks(page: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let (mut tab, mut fence): (Option<String>, Option<Block>) = (None, None);
    let mut in_output = false;
    for (i, line) in page.lines().enumerate() {
        if let Some(block) = fence.as_mut() {
            if line == "```" {
                out.push(fence.take().unwrap());
            } else {
                block.text.push_str(line);
                block.text.push('\n');
            }
        } else if let Some(lang) = line.strip_prefix("```") {
            fence = Some(Block {
                lang: lang.to_string(),
                tab: tab.clone().filter(|_| in_output),
                text: String::new(),
                line: i + 1,
            });
        } else if line == "::tabs output" {
            in_output = true;
        } else if line == "::end-tabs" {
            (in_output, tab) = (false, None);
        } else if let Some(label) = line.strip_prefix("::tab ") {
            tab = Some(label.to_string());
        }
    }
    out
}

/// The routine a ```udb block declares: the name after its first `fn`.
fn routine(text: &str) -> Option<String> {
    let after = text.split("fn ").nth(1)?;
    Some(after.split('(').next()?.trim().to_string())
}

/// What `udb explain` printed for a routine on one provider.
fn emitted<'a>(fixture: &'a Fixture, name: Option<&str>, provider: &str) -> Option<&'a String> {
    fixture
        .emitted
        .get(&(name?.to_string(), provider.to_string()))
}

/// Each line of a client tab is a line of the generated code. A declaration shown without its
/// body ends in `;` (TypeScript) or nothing (Go) where the code has ` {`.
fn in_clients(clients: &str, shown: &str) -> Result<(), String> {
    let lines: Vec<&str> = clients.lines().map(str::trim_end).collect();
    for line in shown.lines() {
        let body = format!("{} {{", line.strip_suffix(';').unwrap_or(line));
        if !lines.contains(&line) && !lines.contains(&body.as_str()) {
            return Err(format!("not in the generated clients: {line}"));
        }
    }
    Ok(())
}

#[test]
fn reference_examples_are_what_udb_makes_of_them() {
    let reference = fixture("reference.udb");
    let builtins = fixture("builtins.udb");
    let builtins_redis = fixture("builtins-redis.udb");
    let mut failures = Vec::new();
    for page in ["schema.md", "functions.md"] {
        let path = root().join("apps/docs/content/docs/reference").join(page);
        let all = blocks(&fs::read_to_string(&path).unwrap());
        let mut current: Option<(&Block, &Fixture, &Fixture)> = None;
        let mut tabs: Vec<String> = Vec::new();
        let mut checked = 0;
        // Once a block's tabs are read, a routine with Redis output must show it, and one
        // without must not.
        let close = |current: Option<(&Block, &Fixture, &Fixture)>,
                     tabs: &mut Vec<String>,
                     failures: &mut Vec<String>| {
            if let Some((block, pg, redis)) = current
                && let Some(name) = routine(&block.text).filter(|_| !tabs.is_empty())
            {
                let expected = redis.emitted.contains_key(&(name.clone(), "redis".into()))
                    || pg.emitted.contains_key(&(name.clone(), "redis".into()));
                if expected != tabs.iter().any(|t| t == "Redis") {
                    failures.push(format!(
                        "{page}:{}: `{name}` Redis tab is {}, its Redis output {}",
                        block.line,
                        if expected { "missing" } else { "shown" },
                        if expected { "exists" } else { "does not" }
                    ));
                }
            }
            tabs.clear();
        };
        for block in &all {
            let at = format!("{page}:{}", block.line);
            match (&block.tab, block.lang.as_str()) {
                (None, "udb") => {
                    close(current.take(), &mut tabs, &mut failures);
                    let found = [&reference, &builtins]
                        .into_iter()
                        .find(|f| f.text.contains(&block.text));
                    match found {
                        Some(f) if std::ptr::eq(f, &builtins) => {
                            current = Some((block, &builtins, &builtins_redis));
                        }
                        Some(_) => current = Some((block, &reference, &reference)),
                        None => failures.push(format!("{at}: not in a reference schema")),
                    }
                }
                (Some(tab), lang) => {
                    checked += 1;
                    tabs.push(tab.clone());
                    let Some((source, pg, redis)) = current else {
                        failures.push(format!("{at}: a tab of output with no ```udb above it"));
                        continue;
                    };
                    let name = routine(&source.text);
                    let emitted = |fixture, provider| emitted(fixture, name.as_deref(), provider);
                    let result = match (tab.as_str(), lang) {
                        ("PostgreSQL", "sql") => match emitted(pg, "postgresql") {
                            Some(sql) if sql.trim_end() == block.text.trim_end() => Ok(()),
                            Some(_) => Err("differs from `udb explain`".into()),
                            None => Err("no PostgreSQL output for this routine".into()),
                        },
                        ("Redis", "lua") => {
                            match emitted(redis, "redis").or_else(|| emitted(pg, "redis")) {
                                Some(lua) if lua.trim_end() == block.text.trim_end() => Ok(()),
                                Some(_) => Err("differs from `udb explain`".into()),
                                None => Err("no Redis output for this routine".into()),
                            }
                        }
                        ("TypeScript", "ts") | ("Go", "go") => in_clients(&pg.clients, &block.text),
                        _ => Err(format!("unexpected tab `{tab}` of ```{lang}")),
                    };
                    if let Err(e) = result {
                        failures.push(format!("{at}: {tab}: {e}"));
                    }
                }
                _ => {}
            }
        }
        close(current.take(), &mut tabs, &mut failures);
        assert!(checked > 0, "{page} has no tabs of output");
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
