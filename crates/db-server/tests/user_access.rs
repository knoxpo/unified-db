//! User access: a person logs in with a password, optionally from a certified device, and is
//! then an ordinary principal. Nothing but a login is accepted first, every refusal looks the
//! same, and a login that cannot be audited is not admitted.
mod support;

use db_client::{Client, ClientError, request_id};
use db_core::{
    Error, Limits, StoragePolicy, Value,
    wire::{self, Operation, Output, Request, Response, Secret},
};
use db_server::{User, UserAccess, UserProof, password};
use std::{collections::BTreeMap, sync::OnceLock};
use support::{Running, receipt, row, table};

const PASSWORD: &str = "a long enough password";

fn user(admin: bool, disabled: bool) -> User {
    // Hashing is slow by design; every test user shares one hash.
    static HASH: OnceLock<String> = OnceLock::new();
    User {
        tenant: "tenant-a".into(),
        password_hash: HASH
            .get_or_init(|| password::hash(PASSWORD).unwrap())
            .clone(),
        admin,
        disabled,
    }
}

fn users() -> BTreeMap<String, User> {
    BTreeMap::from([
        ("ann".into(), user(true, false)),
        ("bob".into(), user(false, false)),
        ("gone".into(), user(true, true)),
    ])
}

fn started(require: UserProof, limits: Limits) -> Running {
    Running::with_user_access(
        limits,
        UserAccess {
            listen: String::new(),
            require,
            max_connections: 4,
            users: users(),
        },
    )
}

fn denied<T>(result: Result<T, ClientError>) {
    match result {
        Err(ClientError::Database(Error::Denied)) => {}
        Err(error) => panic!("expected Denied, got {error}"),
        Ok(_) => panic!("expected Denied, got success"),
    }
}

fn logins(running: &Running) -> Vec<(String, bool)> {
    let database = running.handle.database();
    database
        .audit(&database.admin_session("administration"))
        .unwrap()
        .into_iter()
        .filter(|event| event.operation == "login")
        .map(|event| (event.principal, event.success))
        .collect()
}

#[test]
fn a_user_logs_in_with_a_password_and_is_that_principal() {
    let running = started(UserProof::Password, Limits::default());
    let config = running.user_config(None);
    let mut ann = Client::connect_user(&config, "ann", PASSWORD).unwrap();
    match ann
        .execute(None, request_id(), Operation::Capabilities)
        .unwrap()
    {
        Output::Capabilities(session) => {
            assert_eq!(
                (
                    session.principal.as_str(),
                    session.tenant.as_str(),
                    session.admin
                ),
                ("ann", "tenant-a", true)
            );
        }
        output => panic!("expected capabilities, got {output:?}"),
    }
    receipt(
        ann.execute(
            None,
            request_id(),
            Operation::CreateTable(table("records", StoragePolicy::Durable)),
        )
        .unwrap(),
    );
    let insert = Operation::Insert {
        table: "records".into(),
        row: row("a", "by ann"),
    };
    receipt(ann.execute(None, request_id(), insert).unwrap());
    // The same access rules as any other principal: no grant, no rows.
    let mut bob = Client::connect_user(&config, "bob", PASSWORD).unwrap();
    let read = Operation::Get {
        table: "records".into(),
        key: vec![Value::Text("a".into())],
    };
    denied(bob.execute(None, request_id(), read));
    assert_eq!(
        logins(&running),
        [("ann".to_string(), true), ("bob".to_string(), true)]
    );
}

#[test]
fn every_refused_login_is_the_same_denial_and_is_recorded() {
    let running = started(UserProof::Password, Limits::default());
    let config = running.user_config(None);
    denied(Client::connect_user(&config, "ann", "not the password!"));
    denied(Client::connect_user(&config, "nobody", PASSWORD));
    denied(Client::connect_user(&config, "gone", PASSWORD));
    // An unknown name is the caller's text and is not copied into the record.
    assert_eq!(
        logins(&running),
        [
            ("ann".to_string(), false),
            ("@user-access".to_string(), false),
            ("gone".to_string(), false)
        ]
    );
}

#[test]
fn nothing_but_a_login_is_accepted_first() {
    let running = started(UserProof::Password, Limits::default());
    let config = running.user_config(None);
    let mut stream = support::raw_tls(&config.address, &config.server_name, None);
    let first = Request {
        version: wire::VERSION,
        request_id: request_id(),
        transaction: None,
        deadline_ms: None,
        operation: Operation::Capabilities,
    };
    wire::write_frame(&mut stream, &first).unwrap();
    let reply: Response = wire::read_frame(&mut stream).unwrap();
    assert!(
        matches!(reply.result, Err(Error::Denied)),
        "{:?}",
        reply.result
    );
    // The connection is closed: nothing else is read from it.
    wire::write_frame(&mut stream, &first).ok();
    assert!(wire::read_frame::<Response>(&mut stream).is_err());
    // Before anyone is known, a large frame is refused by its length alone.
    let mut stream = support::raw_tls(&config.address, &config.server_name, None);
    std::io::Write::write_all(&mut stream, &(1024u32 * 1024).to_be_bytes()).unwrap();
    assert!(wire::read_frame::<Response>(&mut stream).is_err());
    assert!(logins(&running).is_empty());
}

#[test]
fn repeated_failures_lock_the_name_and_a_source_is_limited() {
    let running = started(UserProof::Password, Limits::default());
    let config = running.user_config(None);
    for _ in 0..5 {
        denied(Client::connect_user(&config, "ann", "not the password!"));
    }
    // Locked: even the right password is refused, at the same cost and with the same record
    // as any wrong one, so the lock does not show that the name exists.
    denied(Client::connect_user(&config, "ann", PASSWORD));
    assert_eq!(logins(&running), vec![("ann".to_string(), false); 6]);
    // Another user from the same address is unaffected until the address runs out of attempts.
    for _ in 0..4 {
        Client::connect_user(&config, "bob", PASSWORD).unwrap();
    }
    denied(Client::connect_user(&config, "bob", PASSWORD));
    assert_eq!(running.handle.metrics()["refused_logins"], 1);
    assert_eq!(logins(&running).len(), 10);
}

#[test]
fn disabling_a_user_ends_the_session_at_its_next_request() {
    let running = started(UserProof::Password, Limits::default());
    let mut ann = Client::connect_user(&running.user_config(None), "ann", PASSWORD).unwrap();
    ann.execute(None, request_id(), Operation::Capabilities)
        .unwrap();
    let mut changed = users();
    changed.get_mut("ann").unwrap().disabled = true;
    running.handle.replace_users(changed).unwrap();
    denied(ann.execute(None, request_id(), Operation::Capabilities));
    // A user may not take the name of a certificate identity in the same tenant.
    let mut clash = users();
    clash.insert("admin".into(), user(false, false));
    assert!(running.handle.replace_users(clash).is_err());
}

#[test]
fn a_required_device_certificate_is_checked_before_the_password() {
    let running = started(UserProof::CertificateAndPassword, Limits::default());
    // No certificate: the handshake itself fails.
    assert!(Client::connect_user(&running.user_config(None), "ann", PASSWORD).is_err());
    // A certificate from the client CA that names no service is a device.
    let mut ann =
        Client::connect_user(&running.user_config(Some("unmapped")), "ann", PASSWORD).unwrap();
    ann.execute(None, request_id(), Operation::Capabilities)
        .unwrap();
    // A service's certificate is not a person's device, whatever the password.
    denied(Client::connect_user(
        &running.user_config(Some("admin")),
        "ann",
        PASSWORD,
    ));
}

#[test]
fn application_connections_never_accept_a_login() {
    let running = started(UserProof::Password, Limits::default());
    let login = Operation::Login {
        username: "ann".into(),
        password: Secret::new(PASSWORD),
    };
    assert!(!format!("{login:?}").contains(PASSWORD));
    denied(running.client("admin").execute(None, request_id(), login));
    assert!(logins(&running).is_empty());
}

#[test]
fn a_login_that_cannot_be_audited_is_not_admitted() {
    let running = started(UserProof::Password, Limits::default());
    running
        .handle
        .database()
        .inject_audit_fault(Some(db_core::storage::FaultPoint::MidFrame))
        .unwrap();
    assert!(Client::connect_user(&running.user_config(None), "ann", PASSWORD).is_err());
    assert!(logins(&running).is_empty());
}
