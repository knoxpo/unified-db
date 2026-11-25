//! Full-core fault/reopen checks over canonical rows and derived cross-model access.
use crate::Seeded;
use db_core::{
    Column, CommitReceipt, DataType, Database, EdgeType, Error, IndexState, JsonPathIndex,
    LabeledRow, OrderedIndex, Row, SearchIndex, StoragePolicy, Table, Transaction, Value,
    storage::FaultPoint,
};
use std::path::Path;

const KEY: [u8; 32] = [0x29; 32];
const FAULTS: [Option<FaultPoint>; 7] = [
    None,
    Some(FaultPoint::BeforeAppend),
    Some(FaultPoint::MidFrame),
    Some(FaultPoint::BeforeSync),
    Some(FaultPoint::AfterSync),
    Some(FaultPoint::BeforeManifestInstall),
    Some(FaultPoint::AfterManifestInstall),
];

fn key(value: &str) -> Vec<Value> {
    vec![Value::Text(value.into())]
}

fn text_column(name: &str) -> Column {
    Column {
        name: name.into(),
        data_type: DataType::Text,
        nullable: false,
    }
}

fn product(candidate: bool, seed: u64) -> Row {
    let (title, gsm) = if candidate {
        ("polyester yarn", 220)
    } else {
        ("cotton fabric", 180)
    };
    Row::from([
        ("id".into(), Value::Text("p1".into())),
        ("title".into(), Value::Text(format!("{title} seed{seed}"))),
        (
            "attributes".into(),
            Value::Json(
                serde_json::json!({"gsm":gsm + seed as i64,"seed":seed,"tags":["local",seed]}),
            ),
        ),
    ])
}

fn edge(candidate: bool) -> Row {
    Row::from([
        (
            "id".into(),
            Value::Text(if candidate { "e2" } else { "e1" }.into()),
        ),
        ("supplier".into(), Value::Text("s1".into())),
        ("product".into(), Value::Text("p1".into())),
    ])
}

fn setup(path: &Path, seed: u64) -> (Database, CommitReceipt) {
    let db = Database::open(path, KEY).unwrap();
    let mut tx = db.begin(&db.admin_session("recovery")).unwrap();
    tx.create_table(Table::new(
        "suppliers",
        vec![text_column("id")],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.create_table(Table::new(
        "products",
        vec![
            text_column("id"),
            text_column("title"),
            Column {
                name: "attributes".into(),
                data_type: DataType::Json { schema: None },
                nullable: false,
            },
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.create_index(
        "products",
        OrderedIndex {
            name: "title".into(),
            columns: vec!["title".into()],
            unique: false,
            state: IndexState::Ready,
        },
    )
    .unwrap();
    tx.create_json_index(
        "products",
        JsonPathIndex {
            name: "gsm".into(),
            field: "attributes".into(),
            path: "$.gsm".into(),
            data_type: DataType::Int,
            state: IndexState::Ready,
        },
    )
    .unwrap();
    tx.create_search_index(
        "products",
        SearchIndex::new("text", [("title".into(), 1.0)]),
    )
    .unwrap();
    let mut supplies = Table::new(
        "supplies",
        vec![
            text_column("id"),
            text_column("supplier"),
            text_column("product"),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    supplies.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "suppliers".into(),
        to_table: "products".into(),
        from_columns: vec!["supplier".into()],
        to_columns: vec!["product".into()],
    });
    tx.create_table(supplies).unwrap();
    tx.insert(
        "suppliers",
        Row::from([("id".into(), Value::Text("s1".into()))]),
    )
    .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&db.admin_session("recovery")).unwrap();
    tx.insert("products", product(false, seed)).unwrap();
    tx.insert("supplies", edge(false)).unwrap();
    let receipt = tx.commit("baseline").unwrap();
    assert!(receipt.durable);
    (db, receipt)
}

fn read(db: &Database) -> Transaction {
    db.begin(&db.admin_session("recovery")).unwrap()
}

fn values(rows: &[LabeledRow]) -> Vec<Row> {
    rows.iter().map(LabeledRow::values).collect()
}

fn verify(tx: &mut Transaction, candidate: bool, seed: u64) {
    let expected = product(candidate, seed);
    let (title, gsm, term, absent_term, expected_edge, absent_edge) = if candidate {
        ("polyester yarn", 220, "polyester", "cotton", "e2", "e1")
    } else {
        ("cotton fabric", 180, "cotton", "polyester", "e1", "e2")
    };
    let title = format!("{title} seed{seed}");
    let gsm = gsm + seed as i64;
    assert_eq!(
        tx.get("products", &key("p1")).unwrap().unwrap().values(),
        expected
    );
    assert_eq!(
        values(&tx.scan("products").unwrap().rows),
        vec![expected.clone()]
    );
    assert_eq!(
        values(
            &tx.lookup_index("products", "title", &key(&title))
                .unwrap()
                .rows
        ),
        vec![expected.clone()]
    );
    assert_eq!(
        values(
            &tx.lookup_index("products", "gsm", &vec![Value::Int(gsm)])
                .unwrap()
                .rows
        ),
        vec![expected.clone()]
    );
    assert!(
        tx.lookup_index(
            "products",
            "gsm",
            &vec![Value::Int(if candidate { 180 } else { 220 } + seed as i64)]
        )
        .unwrap()
        .rows
        .is_empty()
    );
    let absent_title = format!(
        "{} seed{seed}",
        if candidate {
            "cotton fabric"
        } else {
            "polyester yarn"
        }
    );
    assert!(
        tx.lookup_index("products", "title", &key(&absent_title))
            .unwrap()
            .rows
            .is_empty()
    );
    let search = tx.search("products", "text", term, 10).unwrap();
    assert_eq!(search.hits.len(), 1);
    assert_eq!(search.hits[0].row.values(), expected);
    // Independent one-document BM25: tf=df=N=1 and dl=avgdl.
    assert!((search.hits[0].score - (4.0_f64 / 3.0).ln()).abs() < 1e-12);
    assert!(
        tx.search("products", "text", absent_term, 10)
            .unwrap()
            .hits
            .is_empty()
    );
    assert_eq!(
        values(&tx.scan("supplies").unwrap().rows),
        vec![edge(candidate)]
    );
    assert!(tx.get("supplies", &key(absent_edge)).unwrap().is_none());
    let outgoing = tx.traverse("supplies", &key("s1"), 1, false).unwrap();
    assert_eq!(outgoing.rows.len(), 1);
    assert_eq!(
        outgoing.rows[0].fields["title"].value(),
        &Value::Text(title)
    );
    assert_eq!(
        outgoing.rows[0].fields["__edge_id"].value(),
        &Value::Array(key(expected_edge))
    );
    let incoming = tx.traverse("supplies", &key("p1"), 1, true).unwrap();
    assert_eq!(incoming.rows.len(), 1);
    assert_eq!(
        incoming.rows[0].fields["id"].value(),
        &Value::Text("s1".into())
    );
    assert_eq!(
        incoming.rows[0].fields["__edge_id"].value(),
        &Value::Array(key(expected_edge))
    );
}

fn cycle(path: &Path, fault: Option<FaultPoint>, seed: u64) {
    let (db, acknowledged_baseline) = setup(path, seed);
    let mut old = read(&db);
    verify(&mut old, false, seed);
    let mut writer = read(&db);
    writer.put("products", product(true, seed)).unwrap();
    writer.delete("supplies", &key("e1")).unwrap();
    writer.insert("supplies", edge(true)).unwrap();
    verify(&mut writer, true, seed);
    verify(&mut old, false, seed);
    let checkpoint_fault = matches!(
        fault,
        Some(FaultPoint::BeforeManifestInstall | FaultPoint::AfterManifestInstall)
    );
    if !checkpoint_fault {
        db.inject_storage_fault(fault).unwrap();
    }
    let outcome = writer.commit("candidate");
    let acknowledged_candidate = match fault {
        None | Some(FaultPoint::BeforeManifestInstall | FaultPoint::AfterManifestInstall) => {
            let receipt = outcome.unwrap();
            assert!(receipt.durable);
            verify(&mut old, false, seed);
            verify(&mut read(&db), true, seed);
            Some(receipt)
        }
        // These cycles write records far smaller than a log extent; the storage tests drive
        // the extension faults directly.
        Some(FaultPoint::ExtensionFull | FaultPoint::AfterExtension) => {
            unreachable!("extension faults are not part of these cycles")
        }
        Some(FaultPoint::BeforeAppend) => {
            assert_eq!(outcome, Err(Error::StorageUnavailable));
            None
        }
        Some(FaultPoint::MidFrame | FaultPoint::BeforeSync | FaultPoint::AfterSync) => {
            assert_eq!(outcome, Err(Error::CommitUnknown));
            None
        }
    };
    if matches!(
        fault,
        Some(
            FaultPoint::BeforeAppend
                | FaultPoint::MidFrame
                | FaultPoint::BeforeSync
                | FaultPoint::AfterSync
        )
    ) {
        assert!(matches!(
            db.begin(&db.admin_session("recovery")),
            Err(Error::StorageUnavailable)
        ));
    }
    if checkpoint_fault {
        db.inject_storage_fault(fault).unwrap();
        let result = db.checkpoint(&db.admin_session("recovery"));
        assert_eq!(
            result,
            Err(if fault == Some(FaultPoint::BeforeManifestInstall) {
                Error::StorageUnavailable
            } else {
                Error::CommitUnknown
            })
        );
    }
    drop(old);
    drop(db);

    let db = Database::open(path, KEY).unwrap();
    let session = db.admin_session("recovery");
    assert_eq!(
        db.lookup_receipt(&session, "baseline").unwrap(),
        Some(acknowledged_baseline)
    );
    let recovered = db.lookup_receipt(&session, "candidate").unwrap();
    if let Some(receipt) = acknowledged_candidate {
        assert_eq!(
            recovered,
            Some(receipt),
            "acknowledged candidate lost at {fault:?}"
        );
    }
    match fault {
        None
        | Some(
            FaultPoint::AfterSync
            | FaultPoint::BeforeManifestInstall
            | FaultPoint::AfterManifestInstall,
        ) => assert!(recovered.is_some()),
        Some(FaultPoint::BeforeAppend | FaultPoint::MidFrame) => assert!(recovered.is_none()),
        Some(FaultPoint::BeforeSync) => {}
        Some(FaultPoint::ExtensionFull | FaultPoint::AfterExtension) => {
            unreachable!("extension faults are not part of these cycles")
        }
    }
    // Unknown persistence is reconciled from recovery; it never counts as an acknowledgment.
    verify(&mut read(&db), recovered.is_some(), seed);
    db.check_integrity().unwrap();
    let mut tail = read(&db);
    tail.insert(
        "suppliers",
        Row::from([("id".into(), Value::Text("s2".into()))]),
    )
    .unwrap();
    let tail_receipt = tail.commit("after-recovery").unwrap();
    assert!(tail_receipt.durable);
    drop(db);
    let db = Database::open(path, KEY).unwrap();
    assert_eq!(
        db.lookup_receipt(&db.admin_session("recovery"), "after-recovery")
            .unwrap(),
        Some(tail_receipt)
    );
    assert!(read(&db).get("suppliers", &key("s2")).unwrap().is_some());
    verify(&mut read(&db), recovered.is_some(), seed);
}

#[test]
fn full_core_cross_model_recovery_at_every_injected_boundary() {
    let directory = tempfile::tempdir().unwrap();
    for (index, fault) in FAULTS.into_iter().enumerate() {
        cycle(
            &directory.path().join(index.to_string()),
            fault,
            index as u64 + 1,
        );
    }
}

#[test]
fn full_core_cross_model_recovery_1000_seeded_cycles() {
    let directory = tempfile::tempdir().unwrap();
    let mut coverage = [0usize; FAULTS.len()];
    for seed in 1..=1000 {
        let selected = Seeded::new(seed).choose(FAULTS.len());
        coverage[selected] += 1;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cycle(
                &directory.path().join(seed.to_string()),
                FAULTS[selected],
                seed,
            );
        }));
        if let Err(panic) = outcome {
            eprintln!(
                "failed full-core seed {seed}, boundary {:?}",
                FAULTS[selected]
            );
            std::panic::resume_unwind(panic);
        }
    }
    assert!(coverage.into_iter().all(|count| count > 0));
    eprintln!("full-core recovery: 1000 seeded cycles; boundary counts {coverage:?}");
}

// The 64-commit automatic checkpoint runs after the commit is already durable.
// A checkpoint fault there must stop service without losing that acknowledgment.
#[test]
fn automatic_checkpoint_fault_keeps_every_acknowledged_commit() {
    let directory = tempfile::tempdir().unwrap();
    for (case, fault) in [
        FaultPoint::BeforeManifestInstall,
        FaultPoint::AfterManifestInstall,
    ]
    .into_iter()
    .enumerate()
    {
        let path = directory.path().join(case.to_string());
        let (db, baseline) = setup(&path, 1);
        db.inject_storage_fault(Some(fault)).unwrap();
        let mut acknowledged = vec![baseline];
        // The fault only fires inside a checkpoint, so every commit is acknowledged until
        // the leader installing the background checkpoint, begun at the threshold commit
        // and finished a few commits later, trips it and stops the writer.
        while let Ok(mut tx) = db.begin(&db.admin_session("recovery")) {
            let id = format!("auto-{}", acknowledged.len());
            assert!(acknowledged.len() <= 20_000, "no automatic checkpoint ran");
            tx.insert(
                "suppliers",
                Row::from([("id".into(), Value::Text(id.clone()))]),
            )
            .unwrap();
            // The leader that trips the fault refuses its own batch: writes have stopped.
            let receipt = match tx.commit(&id) {
                Ok(receipt) => receipt,
                Err(db_core::Error::StorageUnavailable) => break,
                Err(error) => panic!("{error:?}"),
            };
            assert!(receipt.durable);
            acknowledged.push(receipt);
        }
        assert!(acknowledged.len() > 1);
        drop(db);

        let db = Database::open(&path, KEY).unwrap();
        let session = db.admin_session("recovery");
        for receipt in &acknowledged {
            assert_eq!(
                db.lookup_receipt(&session, &receipt.request_id).unwrap(),
                Some(receipt.clone()),
                "acknowledged commit lost at automatic checkpoint {fault:?}"
            );
        }
        for index in 1..acknowledged.len() {
            assert!(
                read(&db)
                    .get("suppliers", &key(&format!("auto-{index}")))
                    .unwrap()
                    .is_some()
            );
        }
        verify(&mut read(&db), false, 1);
        db.check_integrity().unwrap();
        let mut tail = read(&db);
        tail.insert(
            "suppliers",
            Row::from([("id".into(), Value::Text("after".into()))]),
        )
        .unwrap();
        assert!(tail.commit("after-auto-checkpoint").unwrap().durable);
    }
}
