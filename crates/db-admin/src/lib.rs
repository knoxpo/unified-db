pub mod local;
pub mod schema;
pub mod studio;
mod tui;

use db_client::{Client, ClientConfig, request_id};
use db_core::{
    Database, Value,
    wire::{Operation, Output},
};
use fs2::FileExt;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Write},
    path::Path,
};

const USAGE: &str = "usage:\n  db-admin keygen KEY_FILE\n  db-admin check|inspect|checkpoint DATA_DIR KEY_FILE\n  db-admin backup DATA_DIR KEY_FILE DESTINATION\n  db-admin restore BACKUP_DIR KEY_FILE DESTINATION\n  db-admin rotate-key DATA_DIR OLD_KEY_FILE NEW_KEY_FILE\n  db-admin status CLIENT.json\n  db-admin outcome CLIENT.json REQUEST_ID\n  db-admin sql CLIENT.json SQL [PARAMETERS_JSON]\n  db-admin copy CLIENT.json SOURCE DESTINATION [CHUNK_ROWS]\n  db-admin tui [--client CLIENT.json] [--server SERVER.json]\n  db-admin studio --client CLIENT.json [--web-port PORT] [--no-open]\n  db-admin studio --hosted\n  db-admin schema validate|format FILE\n  db-admin schema pull|diff|push CLIENT.json [FILE] [--accept-data-loss] [--prune]\n  db-admin generate FILE --out DIR [--lang rust|typescript] [--emit-ir]";

pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.first().is_some_and(|arg| arg == "_studio-host") {
        return studio::hosted::serve();
    }
    let command = args.first().map(String::as_str).ok_or(USAGE)?;
    match command {
        "studio" => studio::run(&args[1..])?,
        "_studio-request" if args.len() == 2 => studio::bridge(Path::new(&args[1]))?,
        "_studio-session" if args.len() >= 2 => studio::bridge_session_args(&args[1..])?,
        "_studio-profiles" if args.len() == 2 => studio::profile_request(Path::new(&args[1]))?,
        "schema"
            if args
                .get(1)
                .is_some_and(|sub| matches!(sub.as_str(), "pull" | "diff" | "push")) =>
        {
            let path = args.get(2).ok_or(USAGE)?.clone();
            let rest: Vec<String> = std::iter::once(args[1].clone())
                .chain(args[3..].iter().cloned())
                .collect();
            schema::run(&rest, &move || connect(&path))?
        }
        "schema" => schema::run(&args[1..], &|| Err(USAGE.into()))?,
        "generate" => schema::generate(&args[1..])?,
        "tui" if args.len() == 1 => local::run(&["ui".into()])?,
        "tui" => tui::run(&args[1..])?,
        "keygen" if args.len() == 2 => {
            let path = Path::new(&args[1]);
            let mut key = [0; 32];
            getrandom::getrandom(&mut key).map_err(|_| "entropy unavailable")?;
            let mut file = private_file(path)?;
            file.write_all(&key)?;
            file.sync_all()?;
            sync_parent(path)?;
            println!("created private key file");
        }
        "check" | "inspect" | "checkpoint" if args.len() == 3 => {
            let database = Database::open(&args[1], read_key(Path::new(&args[2]))?)?;
            let session = database.admin_session("administration");
            match command {
                "check" => {
                    database.check_integrity()?;
                    println!("integrity check passed");
                }
                "checkpoint" => {
                    database.checkpoint(&session)?;
                    println!("checkpoint installed");
                }
                _ => println!(
                    "{}",
                    serde_json::to_string_pretty(&database.status(&session)?)?
                ),
            }
        }
        "backup" if args.len() == 4 => {
            let key = read_key(Path::new(&args[2]))?;
            let database = Database::open(&args[1], key)?;
            database.backup(
                &database.admin_session("administration"),
                Path::new(&args[3]),
            )?;
            let restored = Database::open(&args[3], key)?;
            restored.check_integrity()?;
            println!("backup created and verified; memory-only contents excluded");
        }
        "restore" if args.len() == 4 => {
            restore(
                Path::new(&args[1]),
                read_key(Path::new(&args[2]))?,
                Path::new(&args[3]),
            )?;
            println!("restore verified; memory-only contents absent");
        }
        "rotate-key" if args.len() == 4 => {
            let database = Database::open(&args[1], read_key(Path::new(&args[2]))?)?;
            database.rotate_key(
                &database.admin_session("administration"),
                read_key(Path::new(&args[3]))?,
            )?;
            println!("key rotated; configure the new key file before restarting the server");
        }
        "status" if args.len() == 2 => {
            let mut client = connect(&args[1])?;
            let result = client.execute(None, request_id(), Operation::Status)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        "outcome" if args.len() == 3 => {
            let mut client = connect(&args[1])?;
            let result = client.execute(
                None,
                request_id(),
                Operation::Outcome {
                    id: args[2].clone(),
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        "sql" if (3..=4).contains(&args.len()) => {
            let params: Vec<Value> = args
                .get(3)
                .map(|json| serde_json::from_str(json))
                .transpose()?
                .unwrap_or_default();
            let mut client = connect(&args[1])?;
            let id = request_id();
            eprintln!("request_id={id}");
            let result = client.execute(
                None,
                id,
                Operation::Sql {
                    query: args[2].clone(),
                    params,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        "copy" if (4..=5).contains(&args.len()) => {
            let chunk_rows = args
                .get(4)
                .map(|value| value.parse::<usize>())
                .transpose()?
                .unwrap_or(1000);
            let mut client = connect(&args[1])?;
            let Output::CopyStarted(job) = client.execute(
                None,
                request_id(),
                Operation::CopyBegin {
                    source: args[2].clone(),
                    destination: args[3].clone(),
                    chunk_rows,
                },
            )?
            else {
                return Err("unexpected copy response".into());
            };
            eprintln!("explicit export: destination becomes durable; chunks commit independently");
            loop {
                let id = request_id();
                eprintln!("request_id={id}");
                let Output::CopyProgress(progress) =
                    client.execute(None, id, Operation::CopyNext { job })?
                else {
                    return Err("unexpected copy progress".into());
                };
                println!(
                    "copied={} complete={} cancelled={}",
                    progress.copied, progress.complete, progress.cancelled
                );
                if progress.complete || progress.cancelled {
                    break;
                }
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn connect(path: &str) -> Result<Client, Box<dyn std::error::Error>> {
    let config: ClientConfig = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    Ok(Client::connect(&config)?)
}

fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).read(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn read_key(path: &Path) -> Result<[u8; 32], Box<dyn std::error::Error>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() != 32 {
        return Err("key file must be a regular 32-byte file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("key file must have private permissions (0600)".into());
        }
    }
    Ok(fs::read(path)?
        .try_into()
        .map_err(|_| "invalid key length")?)
}

fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    File::open(parent)?.sync_all()
}

fn restore(
    source: &Path,
    key: [u8; 32],
    destination: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if !source.join("CURRENT").is_file() || source.join("INCOMPLETE").exists() {
        return Err("source is not a complete backup".into());
    }
    let mut lock_options = OpenOptions::new();
    lock_options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.mode(0o600);
    }
    let lock = lock_options.open(source.join("LOCK"))?;
    lock.try_lock_exclusive()
        .map_err(|_| "backup directory is currently in use")?;
    fs::create_dir(destination)?;
    let marker = private_file(&destination.join("INCOMPLETE"))?;
    marker.sync_all()?;
    copy_store_files(source, destination)?;
    // The audit log is a store of the same layout beside the data; older backups have none.
    if source.join("audit").exists() {
        fs::create_dir(destination.join("audit"))?;
        copy_store_files(&source.join("audit"), &destination.join("audit"))?;
        File::open(destination.join("audit"))?.sync_all()?;
    }
    File::open(destination)?.sync_all()?;
    fs::remove_file(destination.join("INCOMPLETE"))?;
    File::open(destination)?.sync_all()?;
    sync_parent(destination)?;
    match Database::open(destination, key).and_then(|database| {
        database.check_integrity()?;
        database.record_event(&database.admin_session("administration"), "restore", true)
    }) {
        Ok(()) => Ok(()),
        Err(error) => {
            let marker = private_file(&destination.join("INCOMPLETE"))?;
            marker.sync_all()?;
            File::open(destination)?.sync_all()?;
            Err(error.into())
        }
    }
}

/// Copies one store's log, snapshot runs and manifest; anything else in them is refused.
fn copy_store_files(source: &Path, destination: &Path) -> Result<(), Box<dyn std::error::Error>> {
    for subdir in ["wal", "runs"] {
        fs::create_dir(destination.join(subdir))?;
        for entry in fs::read_dir(source.join(subdir))? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                return Err("backup contains an unsupported entry".into());
            }
            copy_file(
                &entry.path(),
                &destination.join(subdir).join(entry.file_name()),
            )?;
        }
        File::open(destination.join(subdir))?.sync_all()?;
    }
    copy_file(&source.join("CURRENT"), &destination.join("CURRENT"))?;
    Ok(())
}

fn copy_file(source: &Path, destination: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(source)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "backup file must be regular",
        ));
    }
    let mut input = File::open(source)?;
    let mut output = private_file(destination)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_commands_fail_without_mutation() {
        assert!(run(&["unknown".into()]).is_err());
        assert!(run(&[]).is_err());
    }

    #[test]
    fn keys_backup_restore_and_rotation_are_verified_without_overwrite() {
        let temp = tempfile::TempDir::new().unwrap();
        let key = temp.path().join("master.key");
        run(&["keygen".into(), key.display().to_string()]).unwrap();
        assert!(run(&["keygen".into(), key.display().to_string()]).is_err());
        let bytes = read_key(&key).unwrap();
        let data = temp.path().join("data");
        {
            let db = Database::open(&data, bytes).unwrap();
            let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
            tx.create_table(db_core::Table::new(
                "records",
                vec![db_core::Column {
                    name: "id".into(),
                    data_type: db_core::DataType::Text,
                    nullable: false,
                }],
                vec!["id".into()],
                db_core::StoragePolicy::Durable,
            ))
            .unwrap();
            tx.commit("catalog").unwrap();
        }
        let backup = temp.path().join("backup");
        run(&[
            "backup".into(),
            data.display().to_string(),
            key.display().to_string(),
            backup.display().to_string(),
        ])
        .unwrap();
        let restored = temp.path().join("restored");
        run(&[
            "restore".into(),
            backup.display().to_string(),
            key.display().to_string(),
            restored.display().to_string(),
        ])
        .unwrap();
        assert!(
            run(&[
                "restore".into(),
                backup.display().to_string(),
                key.display().to_string(),
                restored.display().to_string()
            ])
            .is_err()
        );
        let new_key = temp.path().join("new.key");
        run(&["keygen".into(), new_key.display().to_string()]).unwrap();
        run(&[
            "rotate-key".into(),
            restored.display().to_string(),
            key.display().to_string(),
            new_key.display().to_string(),
        ])
        .unwrap();
        assert!(Database::open(&restored, bytes).is_err());
        let restored_database = Database::open(&restored, read_key(&new_key).unwrap()).unwrap();
        restored_database.check_integrity().unwrap();
        assert!(
            restored_database
                .audit(&restored_database.admin_session("administration"))
                .unwrap()
                .iter()
                .any(|event| event.operation == "restore" && event.success)
        );
    }
}
