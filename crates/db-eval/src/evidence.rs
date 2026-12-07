use crate::{Failure, Result, lab};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
pub fn hash(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 65536];
    loop {
        let n = f.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub fn source_inventory() -> Result<Value> {
    let files = lab::command(
        "git",
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    )?;
    let mut inventory = serde_json::Map::new();
    for name in files.stdout.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let path = Path::new(
            std::str::from_utf8(name).map_err(|_| Failure::error("source path encoding"))?,
        );
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {
                inventory.insert(path.to_string_lossy().into_owned(), json!(hash(path)?));
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                inventory.insert(path.to_string_lossy().into_owned(), Value::Null);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Value::Object(inventory))
}
fn files(root: &Path, at: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(at)? {
        let entry = entry?;
        if at == root && entry.file_name() == "private" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(Failure::error("evidence symlink rejected"));
        }
        if kind.is_dir() {
            files(root, &entry.path(), output)?;
        } else if entry.file_name() != "SHA256SUMS" {
            output.push(entry.path());
        }
    }
    Ok(())
}
pub fn seal(root: &Path) -> Result<()> {
    let mut paths = Vec::new();
    files(root, root, &mut paths)?;
    paths.sort();
    let mut out = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(root.join("SHA256SUMS"))?;
    for path in paths {
        writeln!(
            out,
            "{}  {}",
            hash(&path)?,
            path.strip_prefix(root)
                .map_err(|_| Failure::error("evidence root mismatch"))?
                .display()
        )?;
    }
    out.sync_all()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventories_never_include_private_keys_or_follow_links() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("report.json"), b"{}").unwrap();
        fs::create_dir(t.path().join("private")).unwrap();
        fs::write(t.path().join("private/key"), b"secret").unwrap();
        seal(t.path()).unwrap();
        let sums = fs::read_to_string(t.path().join("SHA256SUMS")).unwrap();
        assert!(sums.contains("report.json"));
        assert!(!sums.contains("private"));
        assert!(!sums.contains("secret"));
        assert!(seal(t.path()).is_err());
    }
}
