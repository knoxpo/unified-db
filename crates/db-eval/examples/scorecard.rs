//! Post-process sealed runner evidence without changing the measured artifacts.
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn read(path: impl AsRef<Path>) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn range(values: impl Iterator<Item = f64>) -> Value {
    let values: Vec<_> = values.collect();
    if values.is_empty() {
        Value::Null
    } else {
        json!([
            values.iter().copied().fold(f64::INFINITY, f64::min),
            values.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        ])
    }
}

fn field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        (parts.next()? == name)
            .then(|| parts.next()?.parse().ok())
            .flatten()
    })
}

fn description(manifest: &Value) -> String {
    let matrix = &manifest["matrix"];
    format!(
        "Rows={}; clients={}; repeats={}; seconds/cell={}; smoke={}. Ranges are per-run minima–maxima, never averaged percentiles. See findings for semantic and failure exclusions.",
        matrix["rows"], matrix["clients"], matrix["repeats"], matrix["seconds"], manifest["smoke"]
    )
}

fn captured_kib(value: &Value) -> Option<u64> {
    (value["exit"] == 0).then_some(())?;
    value["stdout"]
        .as_str()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: scorecard INPUT_DIRECTORY OUTPUT_DIRECTORY".into());
    }
    let input = Path::new(&args[1]);
    let output = Path::new(&args[2]);
    fs::create_dir_all(output)?;
    let results = read(input.join("results.json"))?;
    let cells = results.as_array().ok_or("results must be an array")?;
    let mut groups = BTreeMap::<String, Vec<&Value>>::new();
    let mut resources = Vec::new();
    let mut runs = BTreeMap::new();
    for cell in cells {
        let key = ["profile", "engine", "case"]
            .map(|k| cell[k].as_str().unwrap_or("unknown"))
            .join("/");
        groups.entry(key).or_default().push(cell);
        let Some(relative) = cell["evidence"].as_str() else {
            continue;
        };
        let phase = read(input.join(relative).join("phase.json"))?;
        let start = phase["measurement_start_process_ns"]
            .as_u64()
            .ok_or("missing phase start")?;
        let end = phase["measurement_end_process_ns"]
            .as_u64()
            .ok_or("missing phase end")?;
        let directory = input
            .join(relative)
            .parent()
            .ok_or("missing run directory")?
            .to_owned();
        if !runs.contains_key(&directory) {
            let image = read(directory.join("image.json"))?;
            runs.insert(directory.clone(), json!({
                "run":directory.file_name().and_then(|n|n.to_str()),
                "profile":image["profile"],"repeat":image["repeat"],
                "load":read(directory.join("load.json"))?,
                "final_allocated_directory_kib":captured_kib(&read(directory.join("final-data-kib.json"))?),
            }));
        }
        let mut samples = Vec::new();
        for line in fs::read_to_string(directory.join("resources.jsonl"))?.lines() {
            let sample: Value = serde_json::from_str(line)?;
            let at = sample["process_elapsed_ns"]
                .as_u64()
                .ok_or("missing sample clock")?;
            if at < start || at > end || sample["server"]["exit"] != 0 {
                continue;
            }
            let text = sample["server"]["stdout"]
                .as_str()
                .ok_or("missing resource text")?;
            let mut lines = text.lines();
            let current: u64 = lines.next().ok_or("missing current")?.parse()?;
            let peak: u64 = lines.next().ok_or("missing peak")?.parse()?;
            let driver_rss = sample["driver"]["stdout"]
                .as_str()
                .and_then(|s| s.split_whitespace().nth(2))
                .and_then(|s| s.parse::<u64>().ok());
            samples.push(json!({"at":at,"current":current,"peak":peak,"usage_usec":field(text,"usage_usec"),"oom_kill":field(text,"oom_kill"),"pid1_rss_kib":field(text,"VmRSS:"),"driver_rss_kib":driver_rss}));
        }
        let cpu_cores = samples.first().zip(samples.last()).and_then(|(a, b)| {
            let elapsed = b["at"].as_u64()?.checked_sub(a["at"].as_u64()?)?;
            let usage = b["usage_usec"]
                .as_u64()?
                .checked_sub(a["usage_usec"].as_u64()?)?;
            (elapsed > 0).then_some(usage as f64 * 1000.0 / elapsed as f64)
        });
        resources.push(json!({"evidence":relative,"engine":cell["engine"],"profile":cell["profile"],"case":cell["case"],"repeat":cell["repeat"],"samples":samples.len(),"sampled_current_bytes":range(samples.iter().filter_map(|s|s["current"].as_f64())),"lifetime_peak_bytes":range(samples.iter().filter_map(|s|s["peak"].as_f64())),"cpu_cores":cpu_cores,"oom_kill_max":samples.iter().filter_map(|s|s["oom_kill"].as_u64()).max(),"pid1_rss_kib":range(samples.iter().filter_map(|s|s["pid1_rss_kib"].as_f64())),"driver_rss_kib":range(samples.iter().filter_map(|s|s["driver_rss_kib"].as_f64()))}));
    }
    let mut summaries = Vec::new();
    let mut markdown = format!(
        "# Staged scorecards\n\n{}\n\n| Profile / engine / operation | Runs | Status | Successful ops/s | p50 ms | p95 ms | p99 ms | Max ms | Non-success attempts |\n|---|---:|---|---:|---:|---:|---:|---:|---:|\n",
        description(&read(input.join("manifest.json"))?)
    );
    for (key, group) in groups {
        let mut statuses: Vec<_> = group.iter().filter_map(|c| c["status"].as_str()).collect();
        statuses.sort();
        statuses.dedup();
        let rate = range(
            group
                .iter()
                .filter_map(|c| c["summary"]["successful_ops_per_second"].as_f64()),
        );
        let latency = |name| {
            range(
                group
                    .iter()
                    .filter_map(|c| c["summary"]["response_all_attempts"][name].as_f64())
                    .map(|n| n / 1e6),
            )
        };
        let p50 = latency("p50_ns");
        let p95 = latency("p95_ns");
        let p99 = latency("p99_ns");
        let max = latency("max_ns");
        let errors: u64 = group
            .iter()
            .filter_map(|c| {
                Some(
                    c["summary"]["attempted"]
                        .as_u64()?
                        .saturating_sub(c["summary"]["successful"].as_u64()?),
                )
            })
            .sum();
        let display = |v: &Value| match v.as_array() {
            Some(a) => format!(
                "{:.2}–{:.2}",
                a[0].as_f64().unwrap_or_default(),
                a[1].as_f64().unwrap_or_default()
            ),
            None => "N/A".into(),
        };
        markdown.push_str(&format!(
            "| {key} | {} | {} | {} | {} | {} | {} | {} | {errors} |\n",
            group.len(),
            statuses.join(","),
            display(&rate),
            display(&p50),
            display(&p95),
            display(&p99),
            display(&max)
        ));
        summaries.push(json!({"group":key,"runs":group.len(),"statuses":statuses,"successful_ops_per_second":rate,"p50_ms":p50,"p95_ms":p95,"p99_ms":p99,"max_ms":max,"non_success_attempts":errors}));
    }
    fs::write(output.join("scorecards.md"), markdown)?;
    fs::write(
        output.join("scorecards.json"),
        serde_json::to_vec_pretty(&summaries)?,
    )?;
    fs::write(
        output.join("resources-summary.json"),
        serde_json::to_vec_pretty(
            &json!({"scope":"samples during each measured phase; peak is cgroup lifetime, including preparation; PID1 RSS may be an init wrapper, not database RSS; driver RSS includes retained samples; CPU is cgroup usage delta / observed interval; no device-write amplification inferred","cells":resources}),
        )?,
    )?;
    fs::write(
        output.join("operations-summary.json"),
        serde_json::to_vec_pretty(
            &json!({"scope":"load includes schema and indexing visibility; directory allocation from final du includes WAL, runs and possible merge overlap, not physical-device write amplification","runs":runs.into_values().collect::<Vec<_>>()}),
        )?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn header_reports_actual_settings_including_smoke_runs() {
        let text = description(
            &json!({"matrix":{"rows":[1000],"clients":[8],"seconds":1,"repeats":1},"smoke":true}),
        );
        assert!(text.contains("Rows=[1000]"));
        assert!(text.contains("repeats=1; seconds/cell=1; smoke=true"));
        assert!(!text.contains("60 seconds"));
    }
    #[test]
    fn absent_measurements_remain_missing_and_ranges_preserve_variation() {
        assert_eq!(range([].into_iter()), Value::Null);
        assert_eq!(range([7.0, 2.0, 5.0].into_iter()), json!([2.0, 7.0]));
        assert_eq!(
            field("oom 7\noom_kill 2\nVmRSS:\t42 kB\n", "oom_kill"),
            Some(2)
        );
        assert_eq!(field("oom 7\n", "oom_kill"), None);
        assert_eq!(field("VmRSS:\t42 kB\n", "VmRSS:"), Some(42));
        assert_eq!(
            captured_kib(&json!({"exit":0,"stdout":"123\t/data\n"})),
            Some(123)
        );
        assert_eq!(captured_kib(&json!({"exit":1,"stdout":"0\t/data\n"})), None);
        assert_eq!(
            captured_kib(&json!({"unavailable":"PermissionDenied"})),
            None
        );
    }
}
