//! Files a client generator writes once and then leaves to the user: the runtime the generated
//! code runs on and the database adapters. Like copying components into a project, the user
//! owns them, edits them, and needs no client package installed.
//!
//! Each file starts with a header that records a hash of the body as it was written. A later
//! `--upgrade-runtime` replaces a file whose body still matches (nobody edited it) and reports
//! one that was edited; that one is replaced only when asked, keeping the user's copy beside it.

use std::io;
use std::path::{Path, PathBuf};

/// A file to place: its path inside the client's folder and its body, without the header.
#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub path: String,
    pub body: String,
}

/// What [`place`] did with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    /// It did not exist and was written.
    Written,
    /// It exists and was left as it is.
    Kept,
    /// Nobody had edited it, and the new version replaced it.
    Upgraded,
    /// It already matches the new version.
    Current,
    /// It was edited since it was written, so it was left alone.
    Edited,
    /// It was edited and was replaced on request; the edited copy is beside it as `.bak`.
    Replaced,
}

const TAG: &str = "udb:owned ";

/// FNV-1a, 64 bits: stable across Rust versions, unlike the standard hasher.
fn hash(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// `body` with the ownership header, in `//` comments (TypeScript, Go and Rust all read them).
pub fn with_header(body: &str) -> String {
    with_header_for("", body)
}

/// The comment mark of the file at `path`: `#` in TOML, `//` elsewhere.
fn mark(path: &str) -> &'static str {
    match path.ends_with(".toml") {
        true => "#",
        false => "//",
    }
}

/// `body` with the ownership header, in the comments the file at `path` takes.
pub fn with_header_for(path: &str, body: &str) -> String {
    let mark = mark(path);
    format!(
        "{mark} {TAG}{} — written by `udb generate`; this file is yours to edit.\n\
         {mark} `udb generate --upgrade-runtime` replaces it only while it is unedited.\n{body}",
        hash(body)
    )
}

/// The body of a file written by [`with_header`], and whether it is unedited.
fn read(text: &str) -> Option<(&str, bool)> {
    let first = text.lines().next()?;
    let marked = first
        .strip_prefix("// ")
        .or_else(|| first.strip_prefix("# "))?;
    let recorded = marked.strip_prefix(TAG)?.get(..16)?;
    let body = text.splitn(3, '\n').nth(2)?;
    Some((body, hash(body) == recorded))
}

/// Writes `files` into `dir`: a missing file always; an existing one only when `upgrade` and
/// it is unedited, or when `replace_edited` too. Nothing outside `dir` is written: paths are
/// relative and have no `..`.
pub fn place(
    dir: &Path,
    files: &[File],
    upgrade: bool,
    replace_edited: bool,
) -> io::Result<Vec<(PathBuf, Placed)>> {
    for file in files {
        let relative = Path::new(&file.path);
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(io::Error::other(format!(
                "{}: not a relative path",
                file.path
            )));
        }
    }
    // A checkout may hold symbolic links: none below `dir` is followed, so nothing is read or
    // written outside it.
    for file in files {
        let mut at = dir.to_path_buf();
        for part in Path::new(&file.path).components() {
            at.push(part);
            match std::fs::symlink_metadata(&at) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(io::Error::other(format!(
                        "{} is a symbolic link; refusing to write through it",
                        at.display()
                    )));
                }
                Ok(_) | Err(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    for file in files {
        let target = dir.join(&file.path);
        let placed = match std::fs::read_to_string(&target) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Placed::Written,
            Err(e) => return Err(e),
            Ok(_) if !upgrade => Placed::Kept,
            Ok(text) => match read(&text) {
                Some((body, _)) if body == file.body => Placed::Current,
                Some((_, true)) => Placed::Upgraded,
                // Edited, or a file this tool did not write.
                _ if replace_edited => {
                    let mut backup = target.clone().into_os_string();
                    backup.push(".bak");
                    // A new file only: an existing path, or a link planted there, is refused.
                    let mut copy = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&backup)
                        .map_err(|e| {
                            io::Error::new(
                                e.kind(),
                                format!(
                                    "{}: {e}; move the earlier copy away first",
                                    PathBuf::from(&backup).display()
                                ),
                            )
                        })?;
                    std::io::Write::write_all(&mut copy, text.as_bytes())?;
                    Placed::Replaced
                }
                _ => Placed::Edited,
            },
        };
        if matches!(
            placed,
            Placed::Written | Placed::Upgraded | Placed::Replaced
        ) {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, with_header_for(&file.path, &file.body))?;
        }
        out.push((target, placed));
    }
    Ok(out)
}

/// The TypeScript runtime, which every TypeScript client needs.
pub fn typescript_runtime() -> Vec<File> {
    [
        (
            "runtime/values.ts",
            include_str!("../../../clients/typescript/runtime/values.ts"),
        ),
        (
            "runtime/orm.ts",
            include_str!("../../../clients/typescript/runtime/orm.ts"),
        ),
        (
            "runtime/postgres.ts",
            include_str!("../../../clients/typescript/runtime/postgres.ts"),
        ),
    ]
    .into_iter()
    .map(|(path, body)| File {
        path: path.into(),
        body: body.into(),
    })
    .collect()
}

/// The key-value runtime, which a TypeScript client of a redis datasource needs too.
pub fn typescript_kv() -> File {
    File {
        path: "runtime/kv.ts".into(),
        body: include_str!("../../../clients/typescript/runtime/kv.ts").into(),
    }
}

/// TypeScript adapters by name.
pub const TYPESCRIPT_ADAPTERS: [(&str, &str, &str); 4] = [
    (
        "node-redis",
        "adapters/node-redis.ts",
        include_str!("../../../clients/typescript/adapters/node-redis.ts"),
    ),
    (
        "node-postgres",
        "adapters/node-postgres.ts",
        include_str!("../../../clients/typescript/adapters/node-postgres.ts"),
    ),
    (
        "bun",
        "adapters/bun.ts",
        include_str!("../../../clients/typescript/adapters/bun.ts"),
    ),
    (
        "postgres-js",
        "adapters/postgres-js.ts",
        include_str!("../../../clients/typescript/adapters/postgres-js.ts"),
    ),
];

/// Written when a generator names no `adapters`.
pub const DEFAULT_TYPESCRIPT_ADAPTERS: [&str; 3] = ["node-postgres", "bun", "postgres-js"];

/// The adapter files a comma-separated list names, such as `"bun, node-postgres"`.
pub fn typescript_adapters(list: &str) -> Result<Vec<File>, String> {
    let mut out = Vec::new();
    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let (_, path, body) = TYPESCRIPT_ADAPTERS
            .iter()
            .find(|(known, _, _)| *known == name)
            .ok_or_else(|| {
                let names: Vec<&str> = TYPESCRIPT_ADAPTERS.iter().map(|a| a.0).collect();
                format!("unknown adapter `{name}`; use {}", names.join(", "))
            })?;
        if !out.iter().any(|f: &File| f.path == *path) {
            out.push(File {
                path: (*path).into(),
                body: (*body).into(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_files_are_written_once_and_upgraded_only_while_unedited() {
        let dir = std::env::temp_dir().join(format!("udb-owned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let v1 = vec![
            File {
                path: "runtime/a.ts".into(),
                body: "export const a = 1;\n".into(),
            },
            File {
                path: "runtime/b.ts".into(),
                body: "export const b = 1;\n".into(),
            },
        ];
        let states =
            |found: Vec<(PathBuf, Placed)>| found.into_iter().map(|(_, p)| p).collect::<Vec<_>>();
        assert_eq!(
            states(place(&dir, &v1, false, false).unwrap()),
            [Placed::Written, Placed::Written]
        );
        // The user edits b; a plain run keeps both.
        let b = dir.join("runtime/b.ts");
        let edited = std::fs::read_to_string(&b).unwrap().replace("= 1", "= 42");
        std::fs::write(&b, &edited).unwrap();
        let v2: Vec<File> = v1
            .iter()
            .map(|f| File {
                body: f.body.replace("1", "2"),
                ..f.clone()
            })
            .collect();
        assert_eq!(
            states(place(&dir, &v2, false, false).unwrap()),
            [Placed::Kept, Placed::Kept]
        );
        // Upgrading replaces the unedited file only.
        assert_eq!(
            states(place(&dir, &v2, true, false).unwrap()),
            [Placed::Upgraded, Placed::Edited]
        );
        assert!(
            std::fs::read_to_string(dir.join("runtime/a.ts"))
                .unwrap()
                .ends_with("export const a = 2;\n")
        );
        assert_eq!(std::fs::read_to_string(&b).unwrap(), edited);
        // On request the edited one is replaced too, and the user's copy kept.
        assert_eq!(
            states(place(&dir, &v2, true, true).unwrap()),
            [Placed::Current, Placed::Replaced]
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("runtime/b.ts.bak")).unwrap(),
            edited
        );
        assert!(read(&std::fs::read_to_string(&b).unwrap()).unwrap().1);
        // A file this tool never wrote counts as edited.
        std::fs::write(dir.join("runtime/a.ts"), "mine\n").unwrap();
        assert_eq!(
            states(place(&dir, &v2[..1], true, false).unwrap()),
            [Placed::Edited]
        );
        // Paths stay inside the folder.
        let escape = [File {
            path: "../x.ts".into(),
            body: String::new(),
        }];
        assert!(place(&dir, &escape, false, false).is_err());
        // A second replacement does not overwrite the first backup.
        std::fs::write(&b, "mine again\n").unwrap();
        let error = place(&dir, &v2, true, true).unwrap_err().to_string();
        assert!(
            error.contains("b.ts.bak") && error.contains("move the earlier copy"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("runtime/b.ts.bak")).unwrap(),
            edited
        );
        // Links are never followed: not a linked file, nor a linked folder.
        #[cfg(unix)]
        {
            let outside =
                std::env::temp_dir().join(format!("udb-owned-outside-{}", std::process::id()));
            std::fs::create_dir_all(&outside).unwrap();
            let fresh = [File {
                path: "linked/c.ts".into(),
                body: "c\n".into(),
            }];
            std::os::unix::fs::symlink(&outside, dir.join("linked")).unwrap();
            assert!(
                place(&dir, &fresh, false, false)
                    .unwrap_err()
                    .to_string()
                    .contains("symbolic link")
            );
            std::fs::remove_file(dir.join("linked")).unwrap();
            std::os::unix::fs::symlink(outside.join("c.ts"), dir.join("runtime/c.ts")).unwrap();
            let file = [File {
                path: "runtime/c.ts".into(),
                body: "c\n".into(),
            }];
            assert!(place(&dir, &file, false, false).is_err());
            assert!(!outside.join("c.ts").exists());
            std::fs::remove_dir_all(&outside).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn adapters_are_chosen_by_name() {
        let files = typescript_adapters("bun, node-postgres,bun").unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["adapters/bun.ts", "adapters/node-postgres.ts"]);
        assert!(
            typescript_adapters("mysql")
                .unwrap_err()
                .contains("unknown adapter `mysql`")
        );
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;

    /// A TOML file takes its header in `#` comments, so it still parses, and is told
    /// unedited from edited like any other owned file.
    #[test]
    fn a_toml_file_carries_its_header_in_its_own_comments() {
        let dir = std::env::temp_dir().join(format!("udb-owned-toml-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = |body: &str| File {
            path: "Cargo.toml".into(),
            body: body.into(),
        };
        let placed = place(&dir, &[file("[package]\n")], false, false).unwrap();
        assert_eq!(placed[0].1, Placed::Written);
        let text = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(text.starts_with("# udb:owned ") && text.ends_with("[package]\n"));
        assert!(
            text.lines().take(2).all(|line| line.starts_with('#')),
            "{text}"
        );
        let upgraded = place(&dir, &[file("[package]\nname = \"a\"\n")], true, false).unwrap();
        assert_eq!(upgraded[0].1, Placed::Upgraded);
        std::fs::write(dir.join("Cargo.toml"), format!("{text}# mine\n")).unwrap();
        let kept = place(&dir, &[file("[package]\n")], true, false).unwrap();
        assert_eq!(kept[0].1, Placed::Edited);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
