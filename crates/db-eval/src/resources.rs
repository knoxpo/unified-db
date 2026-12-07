//! Out-of-band server and load-generator samples; not a device-power-loss model.
use crate::{Result, lab};
use serde_json::json;
use std::{
    fs::OpenOptions,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
pub struct Sampler {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Sampler {
    pub fn start(directory: &Path, container: &str) -> Result<Self> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(directory.join("resources.jsonl"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let name = container.to_owned();
        let pid = std::process::id().to_string();
        let thread = std::thread::spawn(move || {
            let origin = Instant::now();
            while !flag.load(Ordering::Relaxed) {
                let cgroup = lab::capture(
                    "docker",
                    &[
                        "exec",
                        &name,
                        "cat",
                        "/sys/fs/cgroup/memory.current",
                        "/sys/fs/cgroup/memory.peak",
                        "/sys/fs/cgroup/memory.events",
                        "/sys/fs/cgroup/memory.max",
                        "/sys/fs/cgroup/memory.swap.max",
                        "/sys/fs/cgroup/cpu.stat",
                        "/sys/fs/cgroup/cpu.max",
                        "/sys/fs/cgroup/io.stat",
                        "/proc/1/status",
                    ],
                );
                let driver = lab::capture("ps", &["-o", "pid=,%cpu=,rss=,time=", "-p", &pid]);
                let sample = json!({"process_elapsed_ns":crate::process_elapsed_ns(),"elapsed_seconds":origin.elapsed().as_secs_f64(),"cgroup_file_order":["memory.current","memory.peak","memory.events","memory.max","memory.swap.max","cpu.stat","cpu.max","io.stat","/proc/1/status"],"server":cgroup,"driver_ps_columns":["pid","cpu_percent","rss_kib","cpu_time"],"driver":driver,"host_load":lab::capture("uptime",&[])});
                if writeln!(file, "{sample}")
                    .and_then(|_| file.flush())
                    .is_err()
                {
                    break;
                }
                for _ in 0..10 {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            let _ = file.sync_all();
        });
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
