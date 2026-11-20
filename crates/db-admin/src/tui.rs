//! Native terminal UI. All database traffic goes through db-client and mTLS.
mod config;
mod editor;

use config::Config;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers,
    },
    execute, queue,
    style::{Attribute, Print, SetAttribute},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use db_client::{Client, ClientConfig, ClientError, request_id};
use db_core::{
    Value,
    wire::{Operation, Output},
};
use editor::{Action, Editor, Target};
use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread::{self, JoinHandle},
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const PAGES: [&str; 4] = ["Dashboard", "SQL console", "Connection", "Server config"];
const HELP: &str = "db-admin tui [--client CLIENT.json] [--server SERVER.json]\nDefaults: data/local-dev/client.json and optional data/local-dev/server.json";

fn safe(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_ascii_graphic() || character == ' ' {
                character.to_string()
            } else {
                character.escape_default().to_string()
            }
        })
        .collect()
}

struct Terminal;
impl Terminal {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableBracketedPaste,
            Hide
        )?;
        Ok(guard)
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            Show,
            DisableBracketedPaste,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

struct Pending {
    id: String,
    page: usize,
    outcome_id: Option<String>,
    receiver: Receiver<db_client::Result<Output>>,
    worker: JoinHandle<()>,
}

struct App {
    client: Config,
    server: Option<Config>,
    page: usize,
    selected: usize,
    scroll: usize,
    horizontal: usize,
    sql: String,
    parameters: String,
    results: [Vec<String>; 2],
    message: String,
    last_id: String,
    uncertain_id: String,
    pending: Option<Pending>,
    editor: Option<Editor>,
}

impl App {
    fn new(client: Config, server: Option<Config>) -> Self {
        Self {
            client,
            server,
            page: 0,
            selected: 0,
            scroll: 0,
            horizontal: 0,
            sql: "SELECT 1;".into(),
            parameters: "[]".into(),
            results: [
                vec!["Press r to request server status.".into()],
                vec![
                    "Press e to write SQL; r submits it once.".into(),
                    "Each submission has a fresh mTLS connection and autocommit boundary.".into(),
                    "Query text, parameters, results, and receipts stay in memory.".into(),
                ],
            ],
            message: "Ready".into(),
            last_id: String::new(),
            uncertain_id: String::new(),
            pending: None,
            editor: None,
        }
    }

    fn selected_config(&self) -> Option<&Config> {
        if self.page == 2 {
            Some(&self.client)
        } else {
            self.server.as_ref()
        }
    }

    fn config_mut(&mut self, server: bool) -> Result<&mut Config> {
        if server {
            self.server
                .as_mut()
                .ok_or_else(|| "No server config selected".into())
        } else {
            Ok(&mut self.client)
        }
    }

    fn submit(&mut self, operation: Operation) -> Result<()> {
        if self.pending.is_some() {
            return Err("Wait for the current request; it will not be submitted twice".into());
        }
        if self.client.dirty() || self.client.unknown {
            return Err("Save or reload connection settings before sending a request".into());
        }
        let config: ClientConfig = serde_json::from_value(self.client.values.clone())?;
        let id = request_id();
        let page = usize::from(!matches!(operation, Operation::Status));
        let outcome_id = if let Operation::Outcome { id } = &operation {
            Some(id.clone())
        } else {
            None
        };
        let (sender, receiver) = mpsc::channel();
        let request = id.clone();
        let worker = thread::Builder::new()
            .name("terminal-request".into())
            .spawn(move || {
                let result = Client::connect(&config)
                    .and_then(|mut client| client.execute(None, request, operation));
                let _ = sender.send(result);
            })?;
        self.pending = Some(Pending {
            id,
            page,
            outcome_id,
            receiver,
            worker,
        });
        self.message = "Request running. No automatic retries.".into();
        Ok(())
    }

    fn complete(&mut self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(ClientError::Protocol(
                "request worker ended; outcome unknown",
            )),
        };
        let pending = self.pending.take().unwrap();
        let _ = pending.worker.join();
        self.last_id = pending.id.clone();
        match &result {
            Err(
                ClientError::Transport {
                    request_id: Some(_),
                    ..
                }
                | ClientError::Protocol(_)
                | ClientError::Database(
                    db_core::Error::CommitUnknown | db_core::Error::UploadUnknown,
                ),
            ) => {
                self.uncertain_id.clone_from(&pending.id);
            }
            Ok(Output::Outcome(Some(_)))
                if pending.outcome_id.as_deref() == Some(&self.uncertain_id) =>
            {
                self.uncertain_id.clear();
            }
            _ => {}
        }
        self.message = match &result {
            Ok(Output::Status(_)) => format!(
                "Connected to {}. Press 2 for SQL, then Enter to run.",
                self.client.values["address"].as_str().unwrap_or("server")
            ),
            Ok(_) => "Request completed.".into(),
            Err(_) => "Request failed. Press r to retry or 3 to check connection settings.".into(),
        };
        self.results[pending.page] = format_result(&pending.id, &result);
        self.scroll = 0;
        true
    }

    fn edit(&mut self, title: &str, target: Target, text: String, multiline: bool) {
        self.editor = Some(Editor::new(title, target, text, multiline));
    }

    fn apply_editor(&mut self, editor: Editor) -> Result<bool> {
        match editor.target {
            Target::StorageOperation => {
                let operation: Operation =
                    serde_json::from_value(db_core::parse_json(&editor.text)?)?;
                if !matches!(
                    operation,
                    Operation::SaveStorageConnection(_)
                        | Operation::ValidateStorageConnection(_)
                        | Operation::RemoveStorageConnection { .. }
                        | Operation::BindStorageConnection { .. }
                ) {
                    return Err("Expected a storage management operation".into());
                }
                self.submit(operation)?;
            }
            Target::Sql => self.sql = editor.text,
            Target::Parameters => {
                parse_parameters(&editor.text)?;
                self.parameters = editor.text;
            }
            Target::Outcome if !editor.text.trim().is_empty() => {
                self.submit(Operation::Outcome {
                    id: editor.text.trim().into(),
                })?;
            }
            Target::Outcome => {}
            Target::Field { server, key, plain } => {
                let value = if plain {
                    serde_json::Value::String(editor.text)
                } else {
                    db_core::parse_json(&editor.text)?
                };
                self.config_mut(server)?.values[&key] = value;
                self.message = "Draft updated; Ctrl-S saves it.".into();
            }
            Target::Quit if editor.text == "yes" => return Ok(false),
            Target::Quit => {}
            Target::Reload(server) if editor.text == "yes" => {
                self.config_mut(server)?.reload()?;
                self.selected = 0;
                self.message = "Config reloaded.".into();
            }
            Target::Reload(_) => {}
        }
        Ok(true)
    }

    fn key(&mut self, key: KeyEvent) -> Result<bool> {
        if let Some(editor) = &mut self.editor {
            return match editor.key(key)? {
                Action::Continue => Ok(true),
                Action::Cancel => {
                    self.editor = None;
                    Ok(true)
                }
                Action::Apply => {
                    let editor = self.editor.take().unwrap();
                    self.apply_editor(editor)
                }
            };
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('q') | KeyCode::F(10) | KeyCode::Char('c')
                if key.code != KeyCode::Char('c') || control =>
            {
                if self.pending.is_some() {
                    return Err("Wait for the request outcome before quitting".into());
                }
                if self.client.dirty() || self.server.as_ref().is_some_and(Config::dirty) {
                    self.edit(
                        "Discard unsaved settings? Type yes to quit",
                        Target::Quit,
                        String::new(),
                        false,
                    );
                } else {
                    return Ok(false);
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.page = (self.page + if key.code == KeyCode::Tab { 1 } else { 3 }) % 4;
                self.selected = 0;
                self.scroll = 0;
                self.horizontal = 0;
            }
            KeyCode::Char(c @ '1'..='4') => {
                self.page = c as usize - '1' as usize;
                self.selected = 0;
                self.scroll = 0;
                self.horizontal = 0;
            }
            KeyCode::PageDown if self.page < 2 => self.scroll = self.scroll.saturating_add(10),
            KeyCode::PageUp if self.page < 2 => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Left if self.page < 2 => self.horizontal = self.horizontal.saturating_sub(16),
            KeyCode::Right if self.page < 2 => self.horizontal = self.horizontal.saturating_add(16),
            KeyCode::Char('r') if self.page == 0 => self.submit(Operation::Status)?,
            KeyCode::Char('b') if self.page == 0 => self.submit(Operation::StorageConnections)?,
            KeyCode::Char('s') if self.page == 0 => self.edit("Storage connection / field binding", Target::StorageOperation,
                r#"{"SaveStorageConnection":{"name":"files","endpoint":"https://s3.amazonaws.com","bucket":"my-private-bucket","region":"us-east-1","prefix":"unified","path_style":false,"credential_alias":"FILES","enabled":true}}"#.into(), true),
            KeyCode::Char('e') if self.page == 1 => {
                self.edit("SQL editor", Target::Sql, self.sql.clone(), true)
            }
            KeyCode::Char('p') if self.page == 1 => self.edit(
                "Parameters (tagged Value JSON array)",
                Target::Parameters,
                self.parameters.clone(),
                true,
            ),
            KeyCode::Char('o') if self.page == 1 => {
                let id = if self.uncertain_id.is_empty() {
                    &self.last_id
                } else {
                    &self.uncertain_id
                };
                self.edit(
                    "Look up request outcome (no SQL replay)",
                    Target::Outcome,
                    id.clone(),
                    false,
                );
            }
            KeyCode::Char('r') | KeyCode::Enter | KeyCode::F(5) if self.page == 1 => {
                if self.sql.trim().is_empty() {
                    return Err("Enter a SQL statement first (e)".into());
                }
                let params = parse_parameters(&self.parameters)?;
                self.submit(Operation::Sql {
                    query: self.sql.clone(),
                    params,
                })?;
            }
            _ if self.page >= 2 && self.selected_config().is_some() => self.settings_key(key)?,
            _ => {}
        }
        Ok(true)
    }

    fn settings_key(&mut self, key: KeyEvent) -> Result<()> {
        let server = self.page == 3;
        match key.code {
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(
                    self.selected_config()
                        .unwrap()
                        .values
                        .as_object()
                        .unwrap()
                        .len()
                        - 1,
                );
            }
            KeyCode::Enter => {
                let object = self.selected_config().unwrap().values.as_object().unwrap();
                let (key, value) = object.iter().nth(self.selected).unwrap();
                let plain = value.is_string();
                let text = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or(serde_json::to_string_pretty(value)?);
                self.edit(
                    &format!("{key} ({})", if plain { "text" } else { "JSON value" }),
                    Target::Field {
                        server,
                        key: key.clone(),
                        plain,
                    },
                    text,
                    !plain,
                );
            }
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.pending.is_some() {
                    return Err("Wait for the request before saving settings".into());
                }
                self.config_mut(server)?.save()?;
                self.message = if server {
                    "Config saved. Restart server to apply."
                } else {
                    "Config saved. Used on the next request."
                }
                .into();
            }
            KeyCode::Char('l') => {
                if self.selected_config().unwrap().dirty() {
                    self.edit(
                        "Discard config draft and reload? Type yes",
                        Target::Reload(server),
                        String::new(),
                        false,
                    );
                } else {
                    self.config_mut(server)?.reload()?;
                    self.selected = 0;
                    self.message = "Config reloaded.".into();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn event_loop(&mut self) -> Result<()> {
        if let Err(error) = self.submit(Operation::Status) {
            self.message = error.to_string();
        }
        let mut redraw = true;
        loop {
            redraw |= self.complete();
            if redraw {
                let (width, height) = terminal::size()?;
                let frame = self.render(width, height)?;
                let mut stdout = io::stdout().lock();
                stdout.write_all(&frame)?;
                stdout.flush()?;
                redraw = false;
            }
            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let result = match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
                Event::Paste(text) => self
                    .editor
                    .as_mut()
                    .map_or(Ok(true), |editor| editor.insert(&text).map(|_| true)),
                _ => Ok(true),
            };
            match result {
                Ok(false) => return Ok(()),
                Ok(true) => {}
                Err(error) => self.message = error.to_string(),
            }
            redraw = true;
        }
    }

    fn render(&mut self, width: u16, height: u16) -> io::Result<Vec<u8>> {
        let mut frame = Frame {
            bytes: Vec::new(),
            width: usize::from(width),
            height: usize::from(height),
        };
        queue!(frame.bytes, Hide, Clear(ClearType::All))?;
        if let Some(editor) = &self.editor {
            frame.put(2, 0, &editor.title, true, false)?;
            frame.put(
                2,
                1,
                "Ctrl-G Apply draft  Esc Cancel  Arrows/Home/End Move  Ctrl-U Clear",
                false,
                false,
            )?;
            let (line, column) = editor.position();
            let capacity = frame.height.saturating_sub(4).max(1);
            let top = line.saturating_sub(capacity - 1);
            let left = column.saturating_sub(frame.width.saturating_sub(6));
            for (index, text) in editor.text.split('\n').skip(top).take(capacity).enumerate() {
                frame.put_safe(
                    2,
                    index + 3,
                    safe(text).get(left..).unwrap_or(""),
                    false,
                    false,
                )?;
            }
            if width > 3 && height > 4 {
                queue!(
                    frame.bytes,
                    MoveTo(
                        (2 + column - left).min(frame.width - 2) as u16,
                        (3 + line - top).min(frame.height - 1) as u16
                    ),
                    Show
                )?;
            }
            return Ok(frame.bytes);
        }
        frame.put(2, 0, "UNIFIED DB  /  RUST TERMINAL WORKBENCH", true, false)?;
        frame.put(
            2,
            1,
            self.client.values["address"]
                .as_str()
                .unwrap_or("No address"),
            false,
            false,
        )?;
        if width < 80 || height < 24 {
            frame.put(
                2,
                4,
                "Resize to at least 80 columns x 24 rows. Press q to quit.",
                false,
                false,
            )?;
            return Ok(frame.bytes);
        }
        for (index, page) in PAGES.iter().enumerate() {
            frame.put(
                2,
                4 + index * 2,
                &format!(" {}  {page:<15}", index + 1),
                false,
                self.page == index,
            )?;
        }
        frame.put(2, 14, "mTLS / Rust SDK", true, false)?;
        frame.put(2, 16, "Tab   Switch page", false, false)?;
        frame.put(2, 17, "q     Quit", false, false)?;
        if self.page == 0 {
            frame.put(2, 19, "b List storage", false, false)?;
            frame.put(2, 20, "s Edit storage", false, false)?;
        }
        frame.put(27, 3, PAGES[self.page], true, false)?;
        let bottom = frame.height - 4;
        if self.page < 2 {
            let mut row = 5;
            if self.page == 1 {
                for line in self.sql.lines().take(3) {
                    frame.put(27, row, line, false, false)?;
                    row += 1;
                }
                if self.sql.is_empty() {
                    frame.put(27, row, "Press e to enter SQL", false, false)?;
                    row += 1;
                }
                if self.sql.lines().count() > 3 {
                    frame.put(27, row, "... (e opens the full editor)", false, false)?;
                    row += 1;
                }
                frame.put(
                    27,
                    row,
                    &format!("Parameters: {}", self.parameters),
                    false,
                    false,
                )?;
                row += 2;
            }
            let capacity = bottom.saturating_sub(row).max(1);
            let lines = &self.results[self.page];
            self.scroll = self.scroll.min(lines.len().saturating_sub(capacity));
            for (index, line) in lines.iter().skip(self.scroll).take(capacity).enumerate() {
                frame.put_safe(
                    27,
                    row + index,
                    safe(line).get(self.horizontal..).unwrap_or(""),
                    false,
                    false,
                )?;
            }
            frame.put(
                27,
                bottom,
                &format!(
                    "Lines {}-{} / {}  PgUp/PgDn scroll; Left/Right pan",
                    self.scroll + 1,
                    (self.scroll + capacity).min(lines.len()),
                    lines.len()
                ),
                false,
                false,
            )?;
        } else if let Some(config) = self.selected_config() {
            frame.put(27, 5, &config.path.display().to_string(), false, false)?;
            frame.put(
                27,
                6,
                if config.dirty() {
                    "Unsaved changes"
                } else {
                    "Saved settings"
                },
                true,
                false,
            )?;
            let capacity = frame.height - 13;
            let start = self.selected.saturating_sub(capacity - 1);
            for (index, (key, value)) in config
                .values
                .as_object()
                .unwrap()
                .iter()
                .enumerate()
                .skip(start)
                .take(capacity)
            {
                frame.put(
                    27,
                    8 + index - start,
                    &format!("{key}: {value}"),
                    false,
                    index == self.selected,
                )?;
            }
            frame.put(
                27,
                bottom,
                if self.page == 2 {
                    "Used on the next request. TLS is always required."
                } else {
                    "Restart required. Server validates settings on startup."
                },
                false,
                false,
            )?;
        } else {
            frame.put(
                27,
                5,
                "No server config selected. Launch with --server PATH.",
                false,
                false,
            )?;
        }
        frame.put(
            2,
            frame.height - 3,
            match self.page {
                0 => "r Refresh status",
                1 => "Enter/F5 Run  e Edit SQL  p Parameters  o Request outcome",
                _ => "Up/Down Select  Enter Edit  Ctrl-S Save  l Reload",
            },
            true,
            false,
        )?;
        let notice = if !self.uncertain_id.is_empty() {
            format!("Unresolved request {}. {}", self.uncertain_id, self.message)
        } else {
            self.message.clone()
        };
        frame.put(2, frame.height - 2, &notice, false, false)?;
        Ok(frame.bytes)
    }
}

struct Frame {
    bytes: Vec<u8>,
    width: usize,
    height: usize,
}
impl Frame {
    fn put(
        &mut self,
        x: usize,
        y: usize,
        text: &str,
        bold: bool,
        selected: bool,
    ) -> io::Result<()> {
        self.put_safe(x, y, &safe(text), bold, selected)
    }
    fn put_safe(
        &mut self,
        x: usize,
        y: usize,
        text: &str,
        bold: bool,
        selected: bool,
    ) -> io::Result<()> {
        if y >= self.height || x >= self.width.saturating_sub(1) {
            return Ok(());
        }
        queue!(
            self.bytes,
            MoveTo(x as u16, y as u16),
            SetAttribute(Attribute::Reset)
        )?;
        if bold {
            queue!(self.bytes, SetAttribute(Attribute::Bold))?;
        }
        if selected {
            queue!(self.bytes, SetAttribute(Attribute::Reverse))?;
        }
        queue!(
            self.bytes,
            Print(&text[..text.len().min(self.width - x - 1)]),
            SetAttribute(Attribute::Reset)
        )
    }
}

fn parse_parameters(text: &str) -> Result<Vec<Value>> {
    Ok(serde_json::from_value(db_core::parse_json(text)?)?)
}

fn format_result(id: &str, result: &db_client::Result<Output>) -> Vec<String> {
    let mut lines = vec![
        if result.is_ok() {
            "SUCCESS"
        } else {
            "REQUEST FAILED"
        }
        .into(),
        format!("request_id={id}"),
        String::new(),
    ];
    match result {
        Ok(output) => {
            if let Output::Rows {
                columns,
                rows,
                affected,
            } = output
            {
                let cells: Vec<Vec<String>> = rows
                    .iter()
                    .take(200)
                    .map(|row| {
                        row.iter()
                            .map(|value| {
                                safe(&match value {
                                    Value::Null => "NULL".into(),
                                    Value::Text(value) => value.clone(),
                                    Value::Int(value) => value.to_string(),
                                    Value::Float(value) => value.to_string(),
                                    Value::Bool(value) => value.to_string(),
                                    Value::Json(value) => value.to_string(),
                                    other => serde_json::to_string(other)
                                        .unwrap_or_else(|_| "<encoding error>".into()),
                                })
                            })
                            .collect()
                    })
                    .collect();
                let widths: Vec<usize> = columns
                    .iter()
                    .enumerate()
                    .map(|(index, column)| {
                        cells
                            .iter()
                            .filter_map(|row| row.get(index))
                            .map(String::len)
                            .chain(std::iter::once(safe(column).len()))
                            .max()
                            .unwrap_or(1)
                            .clamp(1, 40)
                    })
                    .collect();
                let row = |values: &[String]| {
                    values
                        .iter()
                        .zip(&widths)
                        .map(|(value, width)| {
                            let value = safe(value);
                            let clipped = if value.len() > *width && *width > 3 {
                                format!("{}...", &value[..width - 3])
                            } else if value.len() > *width {
                                ".".repeat(*width)
                            } else {
                                value
                            };
                            format!("{clipped:width$}", width = *width)
                        })
                        .collect::<Vec<_>>()
                        .join(" | ")
                };
                lines.push(row(columns));
                lines.push(
                    widths
                        .iter()
                        .map(|width| "-".repeat(*width))
                        .collect::<Vec<_>>()
                        .join("-+-"),
                );
                lines.extend(cells.iter().map(|values| row(values)));
                lines.push(format!("{} row(s); {affected} affected.", rows.len()));
                lines.push(
                    "Preview: up to 200 rows, 40 characters per cell. Full JSON below.".into(),
                );
            }
            lines.extend(
                serde_json::to_string_pretty(output)
                    .unwrap_or_else(|error| error.to_string())
                    .lines()
                    .map(str::to_owned),
            );
            if matches!(output, Output::Outcome(None)) {
                lines.push("No retained receipt. Missing/expired receipts do not prove rollback after restart.".into());
            }
        }
        Err(error) => {
            lines.push(error.to_string());
            lines.push(
                "No automatic retry. Keep this request ID; use o to reconcile an unknown outcome."
                    .into(),
            );
        }
    }
    lines
}

pub(super) fn run(arguments: &[String]) -> Result<()> {
    if arguments == ["--help"] {
        println!("{HELP}");
        return Ok(());
    }
    let mut client = PathBuf::from("data/local-dev/client.json");
    let default_server = PathBuf::from("data/local-dev/server.json");
    let mut server = default_server.exists().then_some(default_server);
    let mut arguments = arguments.iter();
    while let Some(flag) = arguments.next() {
        let value = arguments.next().ok_or(HELP)?;
        match flag.as_str() {
            "--client" => client = value.into(),
            "--server" => server = Some(value.into()),
            _ => return Err(HELP.into()),
        }
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("Run db-admin tui in an interactive terminal".into());
    }
    let mut app = App::new(
        Config::load(Path::new(&client))?,
        server.as_deref().map(Config::load).transpose()?,
    );
    let terminal = Terminal::enter()?;
    let result = app.event_loop();
    drop(terminal);
    if let Some(pending) = app.pending.take() {
        eprintln!(
            "Terminal closed during request {}; waiting for its outcome.",
            pending.id
        );
        let reply = pending.receiver.recv().unwrap_or(Err(ClientError::Protocol(
            "request worker ended; outcome unknown",
        )));
        let _ = pending.worker.join();
        for line in format_result(&pending.id, &reply) {
            println!("{}", safe(&line));
        }
    }
    result
}

#[cfg(test)]
mod tests;
