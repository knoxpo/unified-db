//! Deterministic replay ordering: a peer commits between lookup and execution.
use super::*;
use db_core::{Column, DataType, Row, StoragePolicy, Table};

fn fixture() -> (tempfile::TempDir, Database, Session) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [14; 32]).unwrap();
    let session = db.admin_session("replay");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(Table::new(
        "records",
        vec![Column {
            name: "id".into(),
            data_type: DataType::Int,
            nullable: false,
        }],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.commit("schema").unwrap();
    (directory, db, session)
}

fn peer_commit(db: &Database, session: &Session, digest: [u8; 32]) -> db_core::CommitReceipt {
    let mut tx = db.begin(session).unwrap();
    tx.bind_request_digest(digest);
    tx.insert("records", Row::from([("id".into(), Value::Int(1))]))
        .unwrap();
    tx.commit("duplicate").unwrap()
}

#[test]
fn peer_receipt_wins_over_later_constraint_or_no_write_result() {
    for failed in [true, false] {
        let (_directory, db, session) = fixture();
        if !failed {
            let mut initial = db.begin(&session).unwrap();
            initial
                .insert("records", Row::from([("id".into(), Value::Int(1))]))
                .unwrap();
            initial.commit("initial-row").unwrap();
        }
        let mut committed = None;
        let result = replay_or_execute(&db, &session, "duplicate", [7; 32], || {
            let mut peer = db.begin(&session)?;
            peer.bind_request_digest([7; 32]);
            if failed {
                peer.insert("records", Row::from([("id".into(), Value::Int(1))]))?;
            } else {
                assert!(peer.delete("records", &vec![Value::Int(1)])?);
            }
            committed = Some(peer.commit("duplicate")?);
            let mut duplicate = db.begin(&session)?;
            if failed {
                duplicate.insert("records", Row::from([("id".into(), Value::Int(1))]))?;
            } else {
                assert!(!duplicate.delete("records", &vec![Value::Int(1)])?);
            }
            duplicate.rollback()?;
            Ok(Output::Ok)
        })
        .unwrap();
        let Output::Receipt(receipt) = result else {
            panic!("lost peer receipt");
        };
        assert_eq!(Some(receipt), committed);
    }
}

#[test]
fn peer_receipt_rejects_different_payload_after_initial_miss() {
    let (_directory, db, session) = fixture();
    let result = replay_or_execute(&db, &session, "duplicate", [7; 32], || {
        peer_commit(&db, &session, [8; 32]);
        Ok(Output::Ok)
    });
    assert!(matches!(result, Err(Error::RequestMismatch)));
}

#[test]
fn known_receipt_skips_execution_and_absent_receipt_preserves_result() {
    let (_directory, db, session) = fixture();
    let expected = peer_commit(&db, &session, [7; 32]);
    let output = replay_or_execute(&db, &session, "duplicate", [7; 32], || {
        panic!("replayed request executed again");
    })
    .unwrap();
    assert!(matches!(output, Output::Receipt(receipt) if receipt == expected));
    assert!(matches!(
        replay_or_execute(&db, &session, "new", [7; 32], || Err(Error::Constraint)),
        Err(Error::Constraint)
    ));
    assert!(matches!(
        replay_or_execute(&db, &session, "new", [7; 32], || Ok(Output::Ok)),
        Ok(Output::Ok)
    ));
    assert_eq!(db.lookup_receipt(&session, "new").unwrap(), None);
}
