mod support;
use db_client::request_id;
use db_core::{
    AccessPolicy, StoragePolicy,
    wire::{Operation, Output},
};
use std::collections::BTreeSet;
use support::*;

#[test]
fn catalog_discovery_uses_authenticated_table_and_field_authorization() {
    let server = Running::new();
    let mut admin = server.client("admin");
    for name in ["visible", "private"] {
        admin
            .execute(
                None,
                request_id(),
                Operation::CreateTable(table(name, StoragePolicy::Durable)),
            )
            .unwrap();
    }
    admin
        .execute(
            None,
            request_id(),
            Operation::Grant {
                principal: "reader".into(),
                tenant: "tenant-a".into(),
                table: "visible".into(),
                policy: AccessPolicy {
                    read: true,
                    denied_fields: BTreeSet::from(["secret".into()]),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let mut reader = server.client("reader");
    let Output::Catalog(tables) = reader
        .execute(None, request_id(), Operation::Catalog)
        .unwrap()
    else {
        panic!("catalog expected")
    };
    assert_eq!(tables.len(), 1);
    assert_eq!(tables[0].name, "visible");
    assert_eq!(tables[0].columns.len(), 1);
    assert_eq!(tables[0].columns[0].name, "id");
    let mut other = server.client("tenant-b");
    // Administrative schema metadata is global, but grants for ordinary sessions remain tenant-scoped.
    let tx = reader.begin().unwrap();
    assert!(matches!(
        reader
            .execute(Some(tx), request_id(), Operation::Catalog)
            .unwrap(),
        Output::Catalog(_)
    ));
    reader.rollback(tx).unwrap();
    assert!(matches!(
        other
            .execute(None, request_id(), Operation::Catalog)
            .unwrap(),
        Output::Catalog(_)
    ));
}
