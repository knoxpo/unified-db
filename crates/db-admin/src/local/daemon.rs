use super::{Result, profile::Profile};
use db_client::{Client, request_id};
use db_core::{
    DatabaseStatus,
    wire::{Operation, Output},
};
use fs2::FileExt;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn control_path(profile: &Profile) -> std::path::PathBuf {
    profile.root.join("control.sock")
}

pub(super) fn status(profile: &Profile) -> Result<DatabaseStatus> {
    let mut config = profile.client()?;
    config.timeout_ms = config.timeout_ms.min(2000);
    let mut client = Client::connect(&config)?;
    match client.execute(None, request_id(), Operation::Status)? {
        Output::Status(status) if status.ready => Ok(status),
        _ => Err("Server did not confirm readiness".into()),
    }
}

pub(super) fn start(profile: &Profile) -> Result<bool> {
    profile.validate()?;
    if status(profile).is_ok() {
        return Ok(false);
    }
    let lock = super::lock_file(&profile.root.join("service.lock"))?;
    if lock.try_lock_exclusive().is_err() {
        return Err(format!(
            "A local server is already starting or running. Check 'unified-db status' and {}",
            profile.root.join("logs/server.log").display()
        )
        .into());
    }
    FileExt::unlock(&lock)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(profile.root.join("logs/server.log"))?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--home")
        .arg(&profile.root)
        .arg("_serve")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .process_group(0)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(exit) = child.try_wait()? {
            return Err(format!("Server exited ({exit}). Check {}. Port {} may already be in use; a new profile can use --port with a different --home",
                               profile.root.join("logs/server.log").display(), profile.server()?.listen).into());
        }
        if status(profile).is_ok() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Err(format!("Startup is not confirmed; process {} may still be recovering. Inspect {} and run 'unified-db status' before starting again", child.id(), profile.root.join("logs/server.log").display()).into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn stop(profile: &Profile) -> Result<bool> {
    if !profile.root.exists() {
        return Ok(false);
    }
    let mut stream = match UnixStream::connect(control_path(profile)) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            let lock = super::lock_file(&profile.root.join("service.lock"))?;
            if lock.try_lock_exclusive().is_err() {
                return Err("Server is still starting or stopping; wait and retry status before issuing another lifecycle command".into());
            }
            if status(profile).is_ok() {
                return Err("This server was started outside unified-db; stop it from its original terminal or service manager".into());
            }
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(b"shutdown\n")?;
    let mut reply = [0; 8];
    stream.read_exact(&mut reply).map_err(
        |_| "Shutdown outcome unknown; verify status and the lifecycle lock before restarting",
    )?;
    if &reply != b"stopped\n" {
        return Err("Unexpected shutdown response; verify status before restarting".into());
    }
    Ok(true)
}

pub(super) fn serve(profile: &Profile) -> Result<()> {
    profile.validate()?;
    let lock = super::lock_file(&profile.root.join("service.lock"))?;
    lock.try_lock_exclusive()
        .map_err(|_| "This local database already has a server process")?;
    let path = control_path(profile);
    if let Ok(metadata) = fs::symlink_metadata(&path)
        && !metadata.file_type().is_socket()
    {
        return Err("Refusing to replace an unexpected file at control.sock".into());
    }
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(&path).map_err(|error| {
        format!("Cannot create local control socket (use a shorter --home path if needed): {error}")
    })?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))?;
    let server = match db_server::Server::bind(profile.server()?) {
        Ok(server) => server,
        Err(error) => {
            let _ = fs::remove_file(&path);
            return Err(error.into());
        }
    };
    eprintln!(
        "Unified DB ready at {} (experimental format 2)",
        server.local_addr()?
    );
    let flag = stop.clone();
    let controller = thread::Builder::new().name("local-control".into()).spawn(
        move || -> io::Result<Option<UnixStream>> {
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if let Err(error) = stream
                            .set_read_timeout(Some(Duration::from_millis(250)))
                            .and_then(|_| stream.set_write_timeout(Some(Duration::from_secs(2))))
                        {
                            eprintln!("Rejected local control connection: {error}");
                            continue;
                        }
                        let mut command = [0; 9];
                        if stream.read_exact(&mut command).is_ok() && &command == b"shutdown\n" {
                            flag.store(true, Ordering::Relaxed);
                            return Ok(Some(stream));
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                                | io::ErrorKind::ConnectionAborted
                        ) =>
                    {
                        thread::sleep(Duration::from_millis(20))
                    }
                    Err(error) => {
                        eprintln!("Local control accept failed: {error}");
                        flag.store(true, Ordering::Relaxed);
                        return Err(error);
                    }
                }
            }
            Ok(None)
        },
    )?;
    let result = server.run(stop.clone());
    stop.store(true, Ordering::Relaxed);
    let connection = controller
        .join()
        .map_err(|_| "Local shutdown controller failed")??;
    fs::remove_file(&path)?;
    drop(lock);
    result?;
    if let Some(mut connection) = connection {
        connection.write_all(b"stopped\n")?;
    }
    eprintln!("Unified DB stopped cleanly");
    Ok(())
}
