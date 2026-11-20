#[path = "../tests/support/restore_fixture.rs"]
mod support;

#[test]
#[ignore = "Linux x86_64 release only; 64 GiB nominal RAM (60 GiB OS/cgroup capacity), 44 GiB available RAM, 60 GiB free disk, UDB_10GIB_ROOT"]
fn linux_reference_10gib_snapshot_restore() {
    let config = support::Config::full_from_environment().unwrap();
    assert_eq!(config.logical_bytes(), 10 * 1024 * 1024 * 1024);
    support::execute(config).unwrap();
}

/// Uses the same generator, backup copy, restore and independent verification path.
#[test]
fn restore_fixture_small() {
    let config = support::Config::small_from_environment().unwrap();
    let expected_rows = config.rows;
    let expected_bytes = config.logical_bytes();
    let report = support::execute(config).unwrap();
    assert_eq!(report.status, "passed");
    assert_eq!(report.verified_rows, expected_rows);
    assert_eq!(report.verified_bytes, expected_bytes);
    assert_eq!(report.expected_digest, report.actual_digest);
    assert_eq!(report.volatile_restored_rows, Some(0));
    assert!(report.backup_unchanged);
}

#[test]
fn restore_fixture_verification_renews_lease_between_chunks() {
    let root = tempfile::tempdir().unwrap();
    let mut config = support::Config::small(root.path().into());
    config.rows = 3;
    config.payload_bytes = 128;
    config.verify_chunk_rows = 1;
    config.limits.transaction_ms = 1_000;
    config.verify_pause_ms = 1_100;
    let report = support::execute(config).unwrap();
    assert_eq!(report.verified_transactions, 3);
    assert!(report.timings["verify_seconds"] > 2.0);
    assert_eq!(report.verified_rows, 3);
}
