use super::*;
use serde_json::json;
use std::fs;

fn fixture() -> (tempfile::TempDir, App) {
    let directory = tempfile::tempdir().unwrap();
    let client = directory.path().join("client.json");
    let server = directory.path().join("server.json");
    fs::write(
        &client,
        serde_json::to_vec(&json!({
            "address":"127.0.0.1:6432", "server_name":"localhost", "ca_cert":"ca.pem",
            "client_cert":"client.pem", "client_key":"client.key", "timeout_ms":30000
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &server,
        br#"{"listen":"127.0.0.1:6432","identities":{"abc":{"admin":true}}}"#,
    )
    .unwrap();
    let app = App::new(
        Config::load(&client).unwrap(),
        Some(Config::load(&server).unwrap()),
    );
    (directory, app)
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn control(character: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL)
}

fn reply(app: &mut App, id: &str, outcome_id: Option<&str>, result: db_client::Result<Output>) {
    let (sender, receiver) = mpsc::channel();
    sender.send(result).unwrap();
    app.pending = Some(Pending {
        id: id.into(),
        page: 1,
        outcome_id: outcome_id.map(str::to_owned),
        receiver,
        worker: thread::spawn(|| {}),
    });
    assert!(app.complete());
}

#[test]
fn keyboard_settings_workflow_only_saves_the_selected_config() {
    let (directory, mut app) = fixture();
    let server_before = fs::read(directory.path().join("server.json")).unwrap();
    app.key(key(KeyCode::Char('3'))).unwrap();
    app.selected = app
        .client
        .values
        .as_object()
        .unwrap()
        .keys()
        .position(|key| key == "address")
        .unwrap();
    app.key(key(KeyCode::Enter)).unwrap();
    app.key(control('u')).unwrap();
    app.editor
        .as_mut()
        .unwrap()
        .insert("localhost:6433")
        .unwrap();
    app.key(key(KeyCode::Enter)).unwrap();
    assert!(app.client.dirty());
    app.key(control('s')).unwrap();
    assert_eq!(
        Config::load(&app.client.path).unwrap().values["address"],
        "localhost:6433"
    );
    assert_eq!(
        fs::read(directory.path().join("server.json")).unwrap(),
        server_before
    );
    assert!(!app.client.dirty());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn cancelled_edits_and_quit_confirmation_preserve_drafts() {
    let (_directory, mut app) = fixture();
    app.key(key(KeyCode::Char('2'))).unwrap();
    let before = app.sql.clone();
    app.key(key(KeyCode::Char('e'))).unwrap();
    app.editor
        .as_mut()
        .unwrap()
        .insert("SELECT 'draft'")
        .unwrap();
    app.key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.sql, before);
    app.client.values["address"] = json!("new");
    assert!(app.key(key(KeyCode::Char('q'))).unwrap());
    assert!(matches!(app.editor.as_ref().unwrap().target, Target::Quit));
    app.key(key(KeyCode::Esc)).unwrap();
    assert!(app.client.dirty());
    app.key(key(KeyCode::Char('q'))).unwrap();
    app.editor.as_mut().unwrap().insert("yes").unwrap();
    assert!(!app.key(key(KeyCode::Enter)).unwrap());
}

#[test]
fn reload_resets_selection_when_an_external_edit_removes_fields() {
    let (_directory, mut app) = fixture();
    app.page = 2;
    app.selected = app.client.values.as_object().unwrap().len() - 1;
    fs::write(&app.client.path, br#"{"address":"localhost:6432"}"#).unwrap();
    app.key(key(KeyCode::Char('l'))).unwrap();
    assert_eq!(app.selected, 0);
    app.key(key(KeyCode::Enter)).unwrap();
    assert!(
        matches!(&app.editor.as_ref().unwrap().target, Target::Field { key, .. } if key == "address")
    );
}

#[test]
fn literal_sql_and_exact_parameters_are_preserved_and_duplicates_rejected() {
    let (_directory, mut app) = fixture();
    let statement = "SELECT '$(touch /tmp/never); `echo unsafe`'\n";
    app.apply_editor(Editor::new("SQL", Target::Sql, statement.into(), true))
        .unwrap();
    assert_eq!(app.sql, statement);
    let parameters = r#"[{"Json":{"number":123456789012345678901234567890}}]"#;
    let parsed = parse_parameters(parameters).unwrap();
    assert_eq!(serde_json::to_string(&parsed).unwrap(), parameters);
    assert!(parse_parameters(r#"[{"Json":{"a":1,"a":2}}]"#).is_err());
    assert!(parse_parameters("{}").is_err());
}

#[test]
fn in_flight_or_unsaved_settings_prevent_duplicate_submission_save_and_quit() {
    let (_directory, mut app) = fixture();
    let (_sender, receiver) = mpsc::channel();
    app.pending = Some(Pending {
        id: "pending-1".into(),
        page: 1,
        outcome_id: None,
        receiver,
        worker: thread::spawn(|| {}),
    });
    assert!(app.submit(Operation::Status).is_err());
    assert!(app.key(key(KeyCode::Char('q'))).is_err());
    app.page = 2;
    assert!(app.key(control('s')).is_err());
    assert_eq!(app.pending.as_ref().unwrap().id, "pending-1");
    let pending = app.pending.take().unwrap();
    pending.worker.join().unwrap();
    app.client.values["address"] = json!("unsaved");
    assert!(app.submit(Operation::Status).is_err());
    app.client.reload().unwrap();
    app.client.unknown = true;
    assert!(app.submit(Operation::Status).is_err());
}

#[test]
fn unknown_outcomes_retain_the_original_id_without_replay_or_false_rollback() {
    let (_directory, mut app) = fixture();
    reply(
        &mut app,
        "write-1",
        None,
        Err(ClientError::Transport {
            request_id: Some("write-1".into()),
            source: io::Error::other("lost response"),
        }),
    );
    assert_eq!(app.uncertain_id, "write-1");
    assert!(app.pending.is_none());
    reply(
        &mut app,
        "lookup-1",
        Some("write-1"),
        Ok(Output::Outcome(None)),
    );
    assert_eq!(app.uncertain_id, "write-1");
    assert!(app.results[1].join("\n").contains("do not prove rollback"));
    let receipt = db_core::CommitReceipt {
        incarnation: [0; 16],
        sequence: 1,
        request_id: "write-1".into(),
        digest: [0; 32],
        durable: true,
        expires_unix: u64::MAX,
    };
    reply(
        &mut app,
        "lookup-2",
        Some("write-1"),
        Ok(Output::Outcome(Some(receipt))),
    );
    assert!(app.uncertain_id.is_empty());
    assert!(app.pending.is_none());
}

#[test]
fn terminal_controls_are_escaped_and_full_responses_survive_table_preview() {
    let (_directory, mut app) = fixture();
    let value = "\x1b]52;c;clipboard\x07".to_string() + &"x".repeat(80);
    let output = Output::Rows {
        columns: vec!["value".into()],
        rows: vec![vec![Value::Text(value.clone())]],
        affected: 0,
    };
    let raw = serde_json::to_string_pretty(&output).unwrap();
    app.results[1] = format_result("test-1", &Ok(output));
    assert!(app.results[1].join("\n").contains(&raw));
    assert!(
        app.results[1]
            .iter()
            .any(|line| line.contains("1 row(s); 0 affected."))
    );
    app.page = 1;
    let screen = String::from_utf8(app.render(120, 32).unwrap()).unwrap();
    assert!(!screen.contains("\x1b]52"));
    assert!(screen.contains("\\u{1b}") || screen.contains("\\u001b"));
    assert!(screen.contains("SQL console"));
    assert!(app.render(1, 1).is_ok());
    assert!(safe("é界\r").is_ascii());
}

#[test]
fn server_json_edit_preserves_other_fields_and_requires_manual_restart() {
    let (_directory, mut app) = fixture();
    app.page = 3;
    app.apply_editor(Editor::new(
        "identities",
        Target::Field {
            server: true,
            key: "identities".into(),
            plain: false,
        },
        r#"{"abc":{"admin":false}}"#.into(),
        true,
    ))
    .unwrap();
    app.key(control('s')).unwrap();
    let server = app.server.as_ref().unwrap();
    assert_eq!(server.values["listen"], "127.0.0.1:6432");
    assert_eq!(server.values["identities"]["abc"]["admin"], false);
    assert!(app.message.contains("Restart server"));
    assert!(app.pending.is_none());
}
