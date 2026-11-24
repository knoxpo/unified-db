//! The client shares one TLS configuration per set of certificate files, so reconnects resume.
//! The files are still read on every connect: replacing them must take effect at once, never
//! leave a process connecting with credentials it was told to drop.
mod support;

use db_client::{Client, request_id};
use db_core::wire::{Operation, Output};
use std::fs;
use support::{Running, certificate, key};

fn principal(client: &mut Client) -> String {
    match client
        .execute(None, request_id(), Operation::Capabilities)
        .unwrap()
    {
        Output::Capabilities(session) => session.principal,
        output => panic!("expected capabilities, got {output:?}"),
    }
}

#[test]
fn replacing_the_certificate_files_takes_effect_on_the_next_connect() {
    let running = Running::new();
    let directory = tempfile::tempdir().unwrap();
    let mut config = running.config("admin");
    config.client_cert = directory.path().join("client.pem");
    config.client_key = directory.path().join("client.key");
    let install = |name: &str| {
        fs::copy(certificate(name), &config.client_cert).unwrap();
        fs::copy(key(name), &config.client_key).unwrap();
    };
    install("admin");
    for _ in 0..3 {
        assert_eq!(principal(&mut Client::connect(&config).unwrap()), "admin");
    }
    install("reader");
    assert_eq!(principal(&mut Client::connect(&config).unwrap()), "reader");
    // A certificate the server does not know is refused, whatever was cached before it.
    install("unmapped");
    let refused = Client::connect(&config)
        .and_then(|mut client| client.execute(None, request_id(), Operation::Capabilities));
    assert!(refused.is_err());
    install("admin");
    assert_eq!(principal(&mut Client::connect(&config).unwrap()), "admin");
}
