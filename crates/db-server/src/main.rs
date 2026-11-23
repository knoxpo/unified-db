#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use db_server::{Server, ServerConfig};
use std::{
    fs::File,
    io::BufReader,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("usage: db-server CONFIG.json")?;
    if args.next().is_some() {
        return Err("usage: db-server CONFIG.json".into());
    }
    let config: ServerConfig = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let server = Server::bind(config)?;
    eprintln!(
        "database ready at {} (experimental format 2)",
        server.local_addr()?
    );
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))?;
    let flag = stop.clone();
    // A stdin command provides a portable graceful shutdown without unsafe signal handlers.
    std::thread::spawn(move || {
        let mut line = String::new();
        while std::io::stdin()
            .read_line(&mut line)
            .is_ok_and(|count| count > 0)
        {
            if line.trim() == "shutdown" {
                flag.store(true, Ordering::Relaxed);
                break;
            }
            line.clear();
        }
    });
    server.run(stop)?;
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
