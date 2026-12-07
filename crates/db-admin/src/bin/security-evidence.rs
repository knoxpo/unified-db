//! Validate tool output and produce the security summary without a second runtime.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_REPORT: u64 = 64 * 1024 * 1024;

fn read(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_REPORT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_REPORT {
        return Err("Security report exceeds 64 MiB".into());
    }
    Ok(bytes)
}

fn text(path: &Path) -> Result<String> {
    Ok(String::from_utf8(read(path)?)?)
}
fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn count(report: &Value, pointer: &str) -> Result<u64> {
    report
        .pointer(pointer)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("Missing/invalid audit count: {pointer}").into())
}

fn timestamp(seconds: u64) -> Result<String> {
    let mut days = seconds / 86_400;
    let mut year = 1970;
    let leap = |year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    loop {
        let length = if leap(year) { 366 } else { 365 };
        if days < length {
            break;
        }
        days -= length;
        year += 1;
        if year > 9999 {
            return Err("UTC timestamp out of supported range".into());
        }
    }
    let months = [
        31,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 0;
    while days >= months[month] {
        days -= months[month];
        month += 1;
    }
    Ok(format!(
        "{year:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        month + 1,
        days + 1,
        seconds % 86_400 / 3600,
        seconds % 3600 / 60,
        seconds % 60
    ))
}

fn summary(
    lock: &Path,
    output: &Path,
    commit: &str,
    audit_exit: u8,
    checked_at: &str,
    expected_components: &BTreeSet<String>,
) -> Result<Value> {
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Cannot establish the advisory database commit".into());
    }
    let report: Value = serde_json::from_slice(&read(&output.join("audit.json"))?)?;
    let mut paths = fs::read_dir(output)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".cdx.json"))
    });
    paths.sort();
    let mut boms = Vec::new();
    for path in paths {
        let bytes = read(&path)?;
        let bom: Value = serde_json::from_slice(&bytes)?;
        if bom["bomFormat"] != "CycloneDX" || bom["specVersion"] != "1.6" {
            return Err(format!("Invalid SBOM envelope: {}", path.display()).into());
        }
        let component = bom
            .pointer("/metadata/component/name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or("Missing SBOM component")?;
        boms.push(json!({"file":path.file_name().ok_or("Invalid SBOM filename")?.to_str().ok_or("Non-UTF-8 SBOM filename")?,
                         "component":component,"sha256":sha256(&bytes)}));
    }
    let components: BTreeSet<_> = boms
        .iter()
        .filter_map(|bom| bom["component"].as_str().map(str::to_owned))
        .collect();
    if components != *expected_components || components.len() != boms.len() {
        return Err(format!("SBOM components do not match workspace: expected {expected_components:?}, found {components:?} ({} files)", boms.len()).into());
    }
    let warning_count = match report.get("warnings") {
        None => 0,
        Some(Value::Object(warnings)) => warnings
            .values()
            .map(|items| {
                items
                    .as_array()
                    .map(|items| items.len() as u64)
                    .ok_or("Invalid audit warnings")
            })
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .sum(),
        _ => return Err("Invalid audit warnings".into()),
    };
    let log = text(&output.join("sbom.log"))?;
    let license_warnings: BTreeSet<_> = log
        .lines()
        .filter_map(|line| {
            let (_, rest) = line.split_once("Package ")?;
            let (package, _) = rest.split_once(" has an invalid license expression")?;
            (!package.is_empty() && !package.chars().any(char::is_whitespace)).then_some(package)
        })
        .collect();
    Ok(json!({
        "checked_at_utc":checked_at, "cargo_lock_sha256":sha256(&read(lock)?),
        "audit_tool":text(&output.join("audit-tool-version.txt"))?.trim(),
        "sbom_tool":text(&output.join("sbom-tool-version.txt"))?.trim(),
        "advisory_database_commit":commit,
        "advisory_count":count(&report, "/database/advisory-count")?,
        "audited_dependency_count":count(&report, "/lockfile/dependency-count")?,
        "vulnerability_count":count(&report, "/vulnerabilities/count")?,
        "warning_count":warning_count, "audit_exit":audit_exit,
        "sbom_license_warnings":license_warnings,
        "sbom_scope":"workspace crates; all Cargo targets and all features; generator excludes development dependency edges",
        "sboms":boms,
    }))
}

fn run() -> Result<()> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments.len() != 4 {
        return Err("usage: security-evidence CARGO_LOCK OUTPUT ADVISORY_DB AUDIT_EXIT".into());
    }
    let commit = Command::new("git")
        .arg("-C")
        .arg(&arguments[2])
        .args(["rev-parse", "HEAD"])
        .output()?;
    if !commit.status.success() {
        return Err("Cannot establish the advisory database commit".into());
    }
    let commit = String::from_utf8(commit.stdout)?;
    let exit: u8 = arguments[3]
        .to_str()
        .ok_or("Invalid audit exit code")?
        .parse()?;
    let checked_at = timestamp(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let output = Path::new(&arguments[1]);
    let metadata = Command::new("cargo")
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(Path::new(&arguments[0]).with_file_name("Cargo.toml"))
        .output()?;
    if !metadata.status.success() {
        return Err("Cannot establish the workspace SBOM inventory".into());
    }
    let metadata: Value = serde_json::from_slice(&metadata.stdout)?;
    let members = metadata["workspace_members"]
        .as_array()
        .ok_or("Missing workspace members")?;
    let expected_components: BTreeSet<String> = metadata["packages"]
        .as_array()
        .ok_or("Missing workspace packages")?
        .iter()
        .filter(|package| members.contains(&package["id"]))
        .map(|package| {
            package["name"]
                .as_str()
                .map(str::to_owned)
                .ok_or("Missing workspace package name")
        })
        .collect::<std::result::Result<_, _>>()?;
    if expected_components.is_empty() || expected_components.len() != members.len() {
        return Err("Invalid workspace SBOM inventory".into());
    }
    let mut summary = summary(
        Path::new(&arguments[0]),
        output,
        commit.trim(),
        exit,
        &checked_at,
        &expected_components,
    )?;
    let mut file = File::create(output.join("summary.json"))?;
    serde_json::to_writer_pretty(&mut file, &summary)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    summary
        .as_object_mut()
        .ok_or("Invalid summary")?
        .remove("sboms");
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn expected() -> BTreeSet<String> {
        (0..6).map(|index| format!("crate-{index}")).collect()
    }

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let lock = root.join("Cargo.lock");
        fs::write(&lock, "exact lock bytes\n").unwrap();
        fs::write(root.join("audit.json"), r#"{"database":{"advisory-count":42},"lockfile":{"dependency-count":17},"vulnerabilities":{"count":2},"warnings":{"notice":[{},{}]}}"#).unwrap();
        fs::write(root.join("audit-tool-version.txt"), "cargo-audit test\n").unwrap();
        fs::write(root.join("sbom-tool-version.txt"), "cargo-cyclonedx test\n").unwrap();
        fs::write(root.join("sbom.log"), "WARN Package dep@1 has an invalid license expression\nWARN Package dep@1 has an invalid license expression\n").unwrap();
        for index in 0..6 {
            fs::write(root.join(format!("crate-{index}.cdx.json")), serde_json::to_vec(&json!({
                "bomFormat":"CycloneDX", "specVersion":"1.6", "metadata":{"component":{"name":format!("crate-{index}")}}
            })).unwrap()).unwrap();
        }
        (directory, lock)
    }

    #[test]
    fn evidence_preserves_failures_hashes_counts_and_six_boms() {
        let (directory, lock) = fixture();
        let report = summary(
            &lock,
            directory.path(),
            &"a".repeat(40),
            7,
            "UTC",
            &expected(),
        )
        .unwrap();
        assert_eq!(report["audit_exit"], 7);
        assert_eq!(report["vulnerability_count"], 2);
        assert_eq!(report["warning_count"], 2);
        assert_eq!(report["cargo_lock_sha256"], sha256(b"exact lock bytes\n"));
        assert_eq!(report["sbom_license_warnings"], json!(["dep@1"]));
        assert_eq!(report["sboms"].as_array().unwrap().len(), 6);
        assert_eq!(
            report["sboms"][0]["sha256"],
            sha256(&read(&directory.path().join("crate-0.cdx.json")).unwrap())
        );
    }

    #[test]
    fn incomplete_or_invalid_evidence_never_becomes_a_valid_summary() {
        let (directory, lock) = fixture();
        assert!(summary(&lock, directory.path(), "unknown", 0, "UTC", &expected()).is_err());
        let path = directory.path().join("crate-0.cdx.json");
        fs::write(&path, r#"{"bomFormat":"CycloneDX","specVersion":"1.5"}"#).unwrap();
        assert!(
            summary(
                &lock,
                directory.path(),
                &"a".repeat(40),
                0,
                "UTC",
                &expected()
            )
            .is_err()
        );
        fs::remove_file(path).unwrap();
        assert!(
            summary(
                &lock,
                directory.path(),
                &"a".repeat(40),
                0,
                "UTC",
                &expected()
            )
            .is_err()
        );
        assert!(!directory.path().join("summary.json").exists());
    }

    #[test]
    fn inventory_tracks_workspace_growth_and_rejects_duplicates_and_substitutions() {
        let (directory, lock) = fixture();
        let mut expected = expected();
        expected.insert("new-member".into());
        assert!(
            summary(
                &lock,
                directory.path(),
                &"a".repeat(40),
                0,
                "UTC",
                &expected
            )
            .is_err()
        );
        let extra = directory.path().join("new-member.cdx.json");
        fs::write(&extra, serde_json::to_vec(&json!({"bomFormat":"CycloneDX", "specVersion":"1.6", "metadata":{"component":{"name":"new-member"}}})).unwrap()).unwrap();
        assert!(
            summary(
                &lock,
                directory.path(),
                &"a".repeat(40),
                0,
                "UTC",
                &expected
            )
            .is_ok()
        );
        fs::copy(&extra, directory.path().join("duplicate.cdx.json")).unwrap();
        fs::remove_file(directory.path().join("crate-0.cdx.json")).unwrap();
        assert!(
            summary(
                &lock,
                directory.path(),
                &"a".repeat(40),
                0,
                "UTC",
                &expected
            )
            .is_err()
        );
    }

    #[test]
    fn utc_conversion_handles_epoch_and_leap_centuries() {
        assert_eq!(timestamp(0).unwrap(), "1970-01-01T00:00:00+00:00");
        assert_eq!(timestamp(951_782_400).unwrap(), "2000-02-29T00:00:00+00:00");
        assert_eq!(
            timestamp(4_107_542_400).unwrap(),
            "2100-03-01T00:00:00+00:00"
        );
        assert!(timestamp(u64::MAX).is_err());
    }
}
