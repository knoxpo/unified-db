//! Process-restart/backup exercises, deliberately separate from steady-state cells.
use crate::{
    Failure, Result,
    engine::{self, Engine, Kind},
    lab::{self, Lab},
    write_json,
};
use db_client::request_id;
use db_core::wire::Operation;
use serde_json::json;
use std::io::Write;
use std::time::{Duration, Instant};
fn reconnect(lab: &mut Lab) -> Result<Engine> {
    lab.refresh_ports()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match engine::connect(lab.kind, &lab.admin) {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() > deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
pub fn run(lab: &mut Lab, admin: &mut Engine, family: &str, rows: usize) -> Result<()> {
    if !matches!(lab.kind, Kind::Unified | Kind::Postgres) || family == "search" {
        return Ok(());
    }
    let volatile = family == "volatile";
    let prefix = if volatile && lab.kind == Kind::Postgres {
        "UNLOGGED "
    } else {
        ""
    };
    let suffix = if volatile && lab.kind == Kind::Unified {
        " WITH (STORAGE = MEMORY_ONLY)"
    } else {
        ""
    };
    admin.sql(&format!(
        "CREATE {prefix}TABLE recovery_marker (id INTEGER PRIMARY KEY, body TEXT NOT NULL){suffix}"
    ))?;
    admin.sql("INSERT INTO recovery_marker VALUES (1,'acknowledged-before-clean-stop')")?;
    if let Engine::Unified(client) = admin
        && !volatile
    {
        let started = Instant::now();
        client
            .execute(
                None,
                request_id(),
                Operation::Backup {
                    destination: "evaluation-backup".into(),
                },
            )
            .map_err(|_| Failure::error("backup request failed"))?;
        let backup_seconds = started.elapsed().as_secs_f64();
        let started = Instant::now();
        lab::docker(&[
            "exec",
            &lab.name,
            "/usr/local/bin/db-admin",
            "restore",
            "/var/lib/unified-db/backups/evaluation-backup",
            "/eval/certs/database.key",
            "/var/lib/unified-db/restored",
        ])?;
        let restore_seconds = started.elapsed().as_secs_f64();
        lab::docker(&[
            "exec",
            &lab.name,
            "/usr/local/bin/db-admin",
            "check",
            "/var/lib/unified-db/restored",
            "/eval/certs/database.key",
        ])?;
        write_json(
            &lab.directory.join("backup-restore.json"),
            &json!({"status":"passed","backup_seconds":backup_seconds,"restore_seconds":restore_seconds,"verification":"isolated restore and core integrity check; full byte/digest restore verification is separately covered by db-sim fixtures","physical_power_loss_test":false}),
        )?;
    }
    lab.snapshot("before-clean-stop");
    let started = Instant::now();
    lab::docker(&["stop", "--time", "30", &lab.name])?;
    let stop_seconds = started.elapsed().as_secs_f64();
    let started = Instant::now();
    lab::docker(&["start", &lab.name])?;
    let mut recovered = reconnect(lab)?;
    let start_seconds = started.elapsed().as_secs_f64();
    let keep_clean = !volatile || lab.kind == Kind::Postgres;
    let marker = recovered.sql("SELECT body FROM recovery_marker WHERE id=1")?;
    let expected = if keep_clean {
        vec![vec!["acknowledged-before-clean-stop".to_owned()]]
    } else {
        vec![]
    };
    if marker != expected {
        return Err(Failure::invalid("clean restart marker contract"));
    }
    let count = recovered.sql("SELECT COUNT(*) FROM bench")?;
    if count != vec![vec![if keep_clean { rows } else { 0 }.to_string()]] {
        return Err(Failure::invalid("clean restart row count"));
    }
    // Repopulate the marker after clean restart, so the subsequent kill has its own
    // acknowledged write even when memory-only contents were correctly lost.
    if keep_clean {
        recovered.sql("UPDATE recovery_marker SET body='acknowledged-before-kill' WHERE id=1")?;
    } else {
        recovered.sql("INSERT INTO recovery_marker VALUES (1,'acknowledged-before-kill')")?;
    }
    drop(recovered);
    lab.snapshot("before-process-kill");
    lab::docker(&["kill", "--signal", "KILL", &lab.name])?;
    let started = Instant::now();
    lab::docker(&["start", &lab.name])?;
    let mut recovered = reconnect(lab)?;
    let recovery_seconds = started.elapsed().as_secs_f64();
    let marker = recovered.sql("SELECT body FROM recovery_marker WHERE id=1")?;
    let expected = if !volatile {
        vec![vec!["acknowledged-before-kill".to_owned()]]
    } else {
        vec![]
    };
    if marker != expected {
        return Err(Failure::invalid("process-kill acknowledged-write contract"));
    }
    if !volatile {
        let mut csv = std::fs::File::create(lab.directory.join("reopen-reads.csv"))?;
        writeln!(csv, "pass,iteration,id,latency_ns")?;
        let mut passes = Vec::new();
        for pass in 0..2 {
            let mut random = crate::fixture::Random(20261126);
            let mut samples = Vec::new();
            for n in 0..1000 {
                let id = random.next() as usize % rows;
                let started = Instant::now();
                recovered.operation("get", id, n, rows)?;
                let latency = crate::ns(started.elapsed());
                writeln!(csv, "{pass},{n},{id},{latency}")?;
                samples.push(latency);
            }
            passes.push(crate::stats::distribution(samples));
        }
        csv.sync_all()?;
        write_json(
            &lab.directory.join("reopen-reads.json"),
            &json!({
                "passes": passes, "samples_per_pass": 1000,
                "cache": "first random-key pass after process recovery, then identical key stream; OS page cache is retained; acknowledged marker read precedes these probes",
            }),
        )?;
    }
    let count = recovered.sql("SELECT COUNT(*) FROM bench")?;
    if count != vec![vec![if volatile { 0 } else { rows }.to_string()]] {
        return Err(Failure::invalid("process-kill recovered row count"));
    }
    write_json(
        &lab.directory.join("recovery.json"),
        &json!({"status":"passed","stop_seconds":stop_seconds,"clean_start_seconds":start_seconds,"kill_recovery_seconds":recovery_seconds,"acknowledged_marker_verified":true,"row_count_verified":true,"volatile":volatile,"postgres_unlogged_survives_clean_shutdown":lab.kind==Kind::Postgres&&volatile,"physical_power_loss_test":false,"ambiguous_io_simulation":"separate db-sim/core fault tests, not this process-kill exercise"}),
    )?;
    Ok(())
}
