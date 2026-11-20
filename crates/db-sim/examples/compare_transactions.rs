//! Compare two runs of each build; reject failed, duplicate or incomplete samples.
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

type Samples = BTreeMap<(u64, String), Vec<u64>>;

fn read_bounded(path: &Path) -> Result<String, Box<dyn Error>> {
    if fs::metadata(path)?.len() > 16 * 1024 * 1024 {
        return Err("report exceeds comparison input limit".into());
    }
    Ok(fs::read_to_string(path)?)
}

fn load(path: &Path, expected: &Value, samples: &mut Samples) -> Result<(), Box<dyn Error>> {
    let summary: Value = serde_json::from_str(&read_bounded(&path.join("summary.json"))?)?;
    for field in [
        "fixture",
        "contracts",
        "measurement",
        "build_profile",
        "os",
        "architecture",
    ] {
        if summary.get(field).is_none() || summary[field] != expected[field] {
            return Err(format!("incomparable {field} in {}", path.display()).into());
        }
    }
    if summary["build_profile"] != "release" {
        return Err("release builds required".into());
    }
    let mut expected_runs = BTreeMap::new();
    for run in summary["runs"].as_array().ok_or("missing runs")? {
        let rows = run["rows"].as_u64().ok_or("missing rows")?;
        let repeat = run["repeat"].as_u64().ok_or("missing repeat")?;
        let profile = run["profile"].as_str().ok_or("missing profile")?.to_owned();
        let attempts = run["attempted"].as_u64().ok_or("missing attempts")?;
        if attempts == 0
            || run["succeeded"].as_u64() != Some(attempts)
            || !run["errors"]
                .as_object()
                .is_some_and(|errors| errors.is_empty())
            || expected_runs
                .insert((rows, repeat, profile), attempts)
                .is_some()
        {
            return Err("failed or duplicate run cannot establish a successful speedup".into());
        }
    }
    let mut seen = BTreeSet::new();
    let csv = read_bounded(&path.join("latencies.csv"))?;
    let mut lines = csv.lines();
    if lines.next() != Some("rows,repeat,profile,iteration,latency_ns,outcome") {
        return Err("unexpected CSV header".into());
    }
    for line in lines {
        let fields: Vec<_> = line.split(',').collect();
        if fields.len() != 6 || fields[5] != "ok" {
            return Err("failed or malformed sample".into());
        }
        let rows = fields[0].parse::<u64>()?;
        let repeat = fields[1].parse::<u64>()?;
        let profile = fields[2].to_owned();
        let iteration = fields[3].parse::<u64>()?;
        let latency = fields[4].parse::<u64>()?;
        let attempts = expected_runs
            .get(&(rows, repeat, profile.clone()))
            .ok_or("sample has no matching run")?;
        if iteration >= *attempts
            || latency == 0
            || !seen.insert((rows, repeat, profile.clone(), iteration))
        {
            return Err("duplicate or invalid sample".into());
        }
        samples.entry((rows, profile)).or_default().push(latency);
    }
    if seen.len() as u64 != expected_runs.values().sum::<u64>() {
        return Err("incomplete samples".into());
    }
    let expected_iterations = expected["fixture"]["measured_operations"]
        .as_u64()
        .ok_or("missing iterations")?;
    let repeats = expected["fixture"]["repeats"]
        .as_u64()
        .ok_or("missing repeats")?;
    for ((rows, repeat, profile), attempts) in &expected_runs {
        if *attempts != expected_iterations
            || *repeat >= repeats
            || !expected["fixture"]["document_counts"]
                .as_array()
                .ok_or("missing sizes")?
                .contains(&json!(rows))
            || !expected["runs"]
                .as_array()
                .ok_or("missing reference runs")?
                .iter()
                .any(|run| {
                    run["rows"] == *rows && run["repeat"] == *repeat && run["profile"] == *profile
                })
        {
            return Err("run matrix differs from reference".into());
        }
    }
    if expected_runs.len()
        != expected["runs"]
            .as_array()
            .ok_or("missing reference runs")?
            .len()
    {
        return Err("incomplete run matrix".into());
    }
    Ok(())
}

fn percentile(sorted: &[u64], percent: usize) -> u64 {
    sorted[(sorted.len() * percent).div_ceil(100).max(1) - 1]
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [output, before_one, before_two, after_one, after_two] = args.as_slice() else {
        return Err(
            "usage: compare_transactions OUTPUT_JSON BEFORE_ONE BEFORE_TWO AFTER_ONE AFTER_TWO"
                .into(),
        );
    };
    let reference: Value =
        serde_json::from_str(&read_bounded(&Path::new(before_one).join("summary.json"))?)?;
    let mut before = Samples::new();
    let mut after = Samples::new();
    for path in [before_one, before_two] {
        load(Path::new(path), &reference, &mut before)?;
    }
    for path in [after_one, after_two] {
        load(Path::new(path), &reference, &mut after)?;
    }
    if before.keys().ne(after.keys()) {
        return Err("profile matrices differ".into());
    }
    let mut cases = Vec::new();
    for ((rows, profile), mut old) in before {
        let mut new = after
            .remove(&(rows, profile.clone()))
            .ok_or("missing after samples")?;
        if old.len() != new.len() || old.is_empty() {
            return Err("unequal sample counts".into());
        }
        old.sort_unstable();
        new.sort_unstable();
        let old_p50 = percentile(&old, 50);
        let new_p50 = percentile(&new, 50);
        cases.push(json!({
            "rows": rows, "profile": profile, "samples_each_build": old.len(),
            "before_p50_ns": old_p50, "after_p50_ns": new_p50,
            "before_p95_ns": percentile(&old, 95), "after_p95_ns": percentile(&new, 95),
            "before_p99_ns": percentile(&old, 99), "after_p99_ns": percentile(&new, 99),
            "p50_speedup": old_p50 as f64 / new_p50 as f64,
            "p50_latency_reduction_percent": 100.0 * (1.0 - new_p50 as f64 / old_p50 as f64),
        }));
    }
    let report = json!({
        "experimental": true, "fixture": reference["fixture"],
        "method": "pooled nearest-rank percentiles of all successful attempts across two runs per build; six repeats per size/profile",
        "inputs": {"before": [before_one, before_two], "after": [after_one, after_two]},
        "limitations": ["warm sequential embedded API, shared macOS development host", "no CPU/allocation/RSS or PostgreSQL baseline", "durable storage device unverified; elapsed latency includes synchronization"],
        "cases": cases,
    });
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    serde_json::to_writer_pretty(&mut file, &report)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    println!("{output}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_samples_are_rejected_and_percentiles_use_nearest_rank() {
        assert_eq!(percentile(&[1, 2, 3, 4, 5, 6], 50), 3);
        let directory = tempfile::tempdir().unwrap();
        let reference = json!({"build_profile": "release", "os": "macos", "architecture": "aarch64", "contracts": {}, "measurement": {}, "fixture": {"measured_operations": 2, "repeats": 1, "document_counts": [8]}, "runs": [{"rows": 8, "repeat": 0, "profile": "begin", "attempted": 2, "succeeded": 2, "errors": {}}]});
        fs::write(directory.path().join("summary.json"), reference.to_string()).unwrap();
        let csv = "rows,repeat,profile,iteration,latency_ns,outcome\n8,0,begin,0,10,ok\n";
        fs::write(directory.path().join("latencies.csv"), csv).unwrap();
        assert!(load(directory.path(), &reference, &mut Samples::new()).is_err());
        fs::write(
            directory.path().join("latencies.csv"),
            format!("{csv}8,0,begin,1,20,ok\n"),
        )
        .unwrap();
        assert!(load(directory.path(), &reference, &mut Samples::new()).is_ok());
        fs::write(
            directory.path().join("latencies.csv"),
            format!("{csv}8,0,begin,0,20,ok\n"),
        )
        .unwrap();
        assert!(load(directory.path(), &reference, &mut Samples::new()).is_err());
    }
}
