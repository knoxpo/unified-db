//! The file system under the store: every open, write, sync, rename and removal goes through
//! `FileSystem`, so tests can replace the disk with `SimFs`, which keeps what was written
//! apart from what was synced and can crash, tear sectors and fail any operation.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

/// An open file. `try_clone` shares the file and its position semantics with the original,
/// so a sync can run on the clone without holding the store.
pub trait StorageFile: Read + Write + Seek + Send + Sync {
    fn sync_data(&self) -> io::Result<()>;
    fn sync_all(&self) -> io::Result<()>;
    fn size(&self) -> io::Result<u64>;
    fn try_clone(&self) -> io::Result<FileBox>;
    /// Reads at `offset` without moving or sharing a cursor, so readers on clones of one
    /// handle never disturb each other. Returns the bytes read; fewer at the end of file.
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize>;
}

pub type FileBox = Box<dyn StorageFile>;

pub trait FileSystem: Send + Sync {
    /// Takes the exclusive lock on `path`, creating it; held while the guard lives.
    fn lock(&self, path: &Path) -> io::Result<Box<dyn Send + Sync>>;
    /// Creates a new private file for reading and writing; fails if it exists.
    fn create_new(&self, path: &Path) -> io::Result<FileBox>;
    fn open(&self, path: &Path) -> io::Result<FileBox>;
    fn exists(&self, path: &Path) -> bool;
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
    /// Entry names, and whether each is a plain file.
    fn list(&self, path: &Path) -> io::Result<Vec<(OsString, bool)>>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn remove_dir_all(&self, path: &Path) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Makes the directory's entries durable.
    fn sync_dir(&self, path: &Path) -> io::Result<()>;
}

/// The operating system's file system.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealFs;

pub fn real() -> Arc<dyn FileSystem> {
    Arc::new(RealFs)
}

impl StorageFile for File {
    fn sync_data(&self) -> io::Result<()> {
        File::sync_data(self)
    }
    fn sync_all(&self) -> io::Result<()> {
        File::sync_all(self)
    }
    fn size(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }
    fn try_clone(&self) -> io::Result<FileBox> {
        Ok(Box::new(File::try_clone(self)?))
    }
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_at(self, buffer, offset)
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::FileExt::seek_read(self, buffer, offset)
        }
    }
}

fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

impl FileSystem for RealFs {
    fn lock(&self, path: &Path) -> io::Result<Box<dyn Send + Sync>> {
        use fs2::FileExt;
        let file = private(
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
        )
        .open(path)?;
        file.try_lock_exclusive()?;
        Ok(Box::new(file))
    }
    fn create_new(&self, path: &Path) -> io::Result<FileBox> {
        Ok(Box::new(
            private(OpenOptions::new().read(true).write(true).create_new(true)).open(path)?,
        ))
    }
    fn open(&self, path: &Path) -> io::Result<FileBox> {
        Ok(Box::new(File::open(path)?))
    }
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }
    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path)
    }
    fn list(&self, path: &Path) -> io::Result<Vec<(OsString, bool)>> {
        fs::read_dir(path)?
            .map(|entry| {
                let entry = entry?;
                Ok((entry.file_name(), entry.file_type()?.is_file()))
            })
            .collect()
    }
    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir_all(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }
    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        File::open(path)?.sync_all()
    }
}

#[cfg(any(test, feature = "simulation"))]
pub use sim::{SimFs, SimOp};

#[cfg(any(test, feature = "simulation"))]
mod sim {
    //! An in-memory disk with the failure modes of a real one.
    //!
    //! Each file keeps its written bytes and the bytes known to be on stable storage. A
    //! directory entry (create, rename, removal) is durable only after its directory is
    //! synced. `crash` returns the disk as it could be found after power loss: every file at
    //! its synced content, optionally with some unsynced 512-byte sectors that happened to
    //! reach the disk, and only durable directory entries. Directories themselves are
    //! durable once created.
    //! ponytail: directory creation is never lost; model it if a recovery path depends on it.
    use super::*;
    use std::{
        collections::{BTreeMap, BTreeSet},
        io::SeekFrom,
        sync::Mutex,
    };

    const SECTOR: usize = 512;

    /// Operations a test can make fail.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SimOp {
        Write,
        Sync,
        Rename,
        Create,
        Remove,
    }

    #[derive(Default)]
    struct Node {
        data: Vec<u8>,
        synced: Vec<u8>,
    }

    #[derive(Default)]
    struct Disk {
        nodes: Vec<Arc<Mutex<Node>>>,
        /// Live entries by full path.
        live: BTreeMap<PathBuf, usize>,
        /// Entries that survive a crash.
        durable: BTreeMap<PathBuf, usize>,
        dirs: BTreeSet<PathBuf>,
        locks: BTreeSet<PathBuf>,
        /// Mutating operations so far.
        operations: u64,
        /// Every mutating operation from this count on fails, as after a crash or a dead disk.
        fail_from: Option<u64>,
        /// One-shot failure of the next operation of this kind.
        fail_next: Option<SimOp>,
    }

    impl Disk {
        /// Counts a mutating operation and decides whether it fails.
        fn step(&mut self, op: SimOp) -> io::Result<()> {
            self.operations += 1;
            if self.fail_from.is_some_and(|from| self.operations >= from) {
                return Err(io::Error::other("simulated device failure"));
            }
            if self.fail_next == Some(op) {
                self.fail_next = None;
                return Err(io::Error::other(format!("simulated {op:?} failure")));
            }
            Ok(())
        }
    }

    /// A simulated disk. Clones share it.
    #[derive(Clone, Default)]
    pub struct SimFs {
        disk: Arc<Mutex<Disk>>,
    }

    impl SimFs {
        pub fn new() -> Self {
            Self::default()
        }

        /// Mutating operations performed so far.
        pub fn operations(&self) -> u64 {
            self.disk.lock().unwrap().operations
        }

        /// Fails every mutating operation from the `n`th (counting from 1) on.
        pub fn fail_from(&self, n: Option<u64>) {
            self.disk.lock().unwrap().fail_from = n;
        }

        /// Fails the next operation of this kind once.
        pub fn fail_next(&self, op: SimOp) {
            self.disk.lock().unwrap().fail_next = Some(op);
        }

        /// The disk as found after power loss. `torn` decides, per unsynced sector of each
        /// file (by file index and sector index), whether that sector reached the disk.
        pub fn crash(&self, mut torn: impl FnMut(usize, usize) -> bool) -> SimFs {
            let disk = self.disk.lock().unwrap();
            let mut after = Disk {
                dirs: disk.dirs.clone(),
                ..Disk::default()
            };
            let mut remap = BTreeMap::new();
            for (path, index) in &disk.durable {
                let new = *remap.entry(*index).or_insert_with(|| {
                    let node = disk.nodes[*index].lock().unwrap();
                    let mut image = node.synced.clone();
                    let length = node.data.len().max(node.synced.len());
                    let mut sector = 0;
                    while sector * SECTOR < length {
                        let range = sector * SECTOR..((sector + 1) * SECTOR).min(length);
                        let written = node.data.get(range.clone());
                        let durable = node.synced.get(range.clone());
                        if written != durable && torn(*index, sector) {
                            if image.len() < range.end {
                                image.resize(range.end.min(node.data.len()).max(image.len()), 0);
                            }
                            if let Some(bytes) = written {
                                image[range.start..range.start + bytes.len()]
                                    .copy_from_slice(bytes);
                            }
                        }
                        sector += 1;
                    }
                    after.nodes.push(Arc::new(Mutex::new(Node {
                        synced: image.clone(),
                        data: image,
                    })));
                    after.nodes.len() - 1
                });
                after.live.insert(path.clone(), new);
                after.durable.insert(path.clone(), new);
            }
            SimFs {
                disk: Arc::new(Mutex::new(after)),
            }
        }
    }

    struct SimFile {
        disk: Arc<Mutex<Disk>>,
        node: Arc<Mutex<Node>>,
        position: u64,
        writable: bool,
    }

    impl Read for SimFile {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let node = self.node.lock().unwrap();
            let start = (self.position as usize).min(node.data.len());
            let count = output.len().min(node.data.len() - start);
            output[..count].copy_from_slice(&node.data[start..start + count]);
            self.position += count as u64;
            Ok(count)
        }
    }

    impl Write for SimFile {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if !self.writable {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "read only"));
            }
            self.disk.lock().unwrap().step(SimOp::Write)?;
            let mut node = self.node.lock().unwrap();
            let start = self.position as usize;
            if node.data.len() < start + bytes.len() {
                node.data.resize(start + bytes.len(), 0);
            }
            node.data[start..start + bytes.len()].copy_from_slice(bytes);
            self.position += bytes.len() as u64;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for SimFile {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            let length = self.node.lock().unwrap().data.len() as i64;
            let position = match to {
                SeekFrom::Start(n) => n as i64,
                SeekFrom::End(n) => length + n,
                SeekFrom::Current(n) => self.position as i64 + n,
            };
            if position < 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
            }
            self.position = position as u64;
            Ok(self.position)
        }
    }

    impl StorageFile for SimFile {
        fn sync_data(&self) -> io::Result<()> {
            self.disk.lock().unwrap().step(SimOp::Sync)?;
            let mut node = self.node.lock().unwrap();
            node.synced = node.data.clone();
            Ok(())
        }
        fn sync_all(&self) -> io::Result<()> {
            self.sync_data()
        }
        fn size(&self) -> io::Result<u64> {
            Ok(self.node.lock().unwrap().data.len() as u64)
        }
        fn try_clone(&self) -> io::Result<FileBox> {
            Ok(Box::new(SimFile {
                disk: self.disk.clone(),
                node: self.node.clone(),
                position: self.position,
                writable: self.writable,
            }))
        }
        fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
            let node = self.node.lock().unwrap();
            let start = (offset as usize).min(node.data.len());
            let count = buffer.len().min(node.data.len() - start);
            buffer[..count].copy_from_slice(&node.data[start..start + count]);
            Ok(count)
        }
    }

    fn missing(path: &Path) -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, path.display().to_string())
    }

    struct SimLock {
        disk: Arc<Mutex<Disk>>,
        path: PathBuf,
    }
    impl Drop for SimLock {
        fn drop(&mut self) {
            if let Ok(mut disk) = self.disk.lock() {
                disk.locks.remove(&self.path);
            }
        }
    }

    impl SimFs {
        fn file(&self, path: &Path, writable: bool) -> io::Result<FileBox> {
            let disk = self.disk.lock().unwrap();
            let index = *disk.live.get(path).ok_or_else(|| missing(path))?;
            Ok(Box::new(SimFile {
                disk: self.disk.clone(),
                node: disk.nodes[index].clone(),
                position: 0,
                writable,
            }))
        }

        fn require_parent(disk: &Disk, path: &Path) -> io::Result<()> {
            match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() && !disk.dirs.contains(parent) => {
                    Err(missing(parent))
                }
                _ => Ok(()),
            }
        }
    }

    impl FileSystem for SimFs {
        fn lock(&self, path: &Path) -> io::Result<Box<dyn Send + Sync>> {
            let mut disk = self.disk.lock().unwrap();
            if !disk.locks.insert(path.to_path_buf()) {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "locked"));
            }
            if !disk.live.contains_key(path) {
                let index = disk.nodes.len();
                disk.nodes.push(Arc::default());
                disk.live.insert(path.to_path_buf(), index);
                disk.durable.insert(path.to_path_buf(), index);
            }
            Ok(Box::new(SimLock {
                disk: self.disk.clone(),
                path: path.to_path_buf(),
            }))
        }
        fn create_new(&self, path: &Path) -> io::Result<FileBox> {
            {
                let mut disk = self.disk.lock().unwrap();
                Self::require_parent(&disk, path)?;
                if disk.live.contains_key(path) {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"));
                }
                disk.step(SimOp::Create)?;
                let index = disk.nodes.len();
                disk.nodes.push(Arc::default());
                disk.live.insert(path.to_path_buf(), index);
            }
            self.file(path, true)
        }
        fn open(&self, path: &Path) -> io::Result<FileBox> {
            self.file(path, false)
        }
        fn exists(&self, path: &Path) -> bool {
            let disk = self.disk.lock().unwrap();
            disk.live.contains_key(path) || disk.dirs.contains(path)
        }
        fn create_dir(&self, path: &Path) -> io::Result<()> {
            let mut disk = self.disk.lock().unwrap();
            Self::require_parent(&disk, path)?;
            if disk.dirs.contains(path) || disk.live.contains_key(path) {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"));
            }
            disk.dirs.insert(path.to_path_buf());
            Ok(())
        }
        fn create_dir_all(&self, path: &Path) -> io::Result<()> {
            let mut disk = self.disk.lock().unwrap();
            for ancestor in path.ancestors() {
                if !ancestor.as_os_str().is_empty() {
                    disk.dirs.insert(ancestor.to_path_buf());
                }
            }
            Ok(())
        }
        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
            if self.exists(path) {
                Ok(path.to_path_buf())
            } else {
                Err(missing(path))
            }
        }
        fn list(&self, path: &Path) -> io::Result<Vec<(OsString, bool)>> {
            let disk = self.disk.lock().unwrap();
            if !disk.dirs.contains(path) {
                return Err(missing(path));
            }
            let files = disk
                .live
                .keys()
                .filter(|p| p.parent() == Some(path))
                .map(|p| (p.file_name().unwrap().to_os_string(), true));
            let dirs = disk
                .dirs
                .iter()
                .filter(|p| p.parent() == Some(path))
                .map(|p| (p.file_name().unwrap().to_os_string(), false));
            Ok(files.chain(dirs).collect())
        }
        fn remove_file(&self, path: &Path) -> io::Result<()> {
            let mut disk = self.disk.lock().unwrap();
            disk.step(SimOp::Remove)?;
            disk.live
                .remove(path)
                .map(|_| ())
                .ok_or_else(|| missing(path))
        }
        fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
            let mut disk = self.disk.lock().unwrap();
            disk.step(SimOp::Remove)?;
            disk.live.retain(|p, _| !p.starts_with(path));
            disk.durable.retain(|p, _| !p.starts_with(path));
            disk.dirs.retain(|p| !p.starts_with(path));
            Ok(())
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            let mut disk = self.disk.lock().unwrap();
            disk.step(SimOp::Rename)?;
            let index = disk.live.remove(from).ok_or_else(|| missing(from))?;
            disk.live.insert(to.to_path_buf(), index);
            Ok(())
        }
        fn sync_dir(&self, path: &Path) -> io::Result<()> {
            let mut disk = self.disk.lock().unwrap();
            disk.step(SimOp::Sync)?;
            let live: Vec<_> = disk
                .live
                .iter()
                .filter(|(p, _)| p.parent() == Some(path))
                .map(|(p, i)| (p.clone(), *i))
                .collect();
            disk.durable.retain(|p, _| p.parent() != Some(path));
            disk.durable.extend(live);
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_crash_keeps_synced_bytes_and_only_durable_entries() {
            let fs = SimFs::new();
            fs.create_dir_all(Path::new("/d")).unwrap();
            let mut kept = fs.create_new(Path::new("/d/kept")).unwrap();
            kept.write_all(b"synced").unwrap();
            kept.sync_data().unwrap();
            kept.write_all(&[7; 2000]).unwrap();
            let mut lost = fs.create_new(Path::new("/d/lost")).unwrap();
            lost.write_all(b"x").unwrap();
            lost.sync_data().unwrap();
            // Synced data is not enough: neither file's directory entry is durable yet.
            let before = fs.crash(|_, _| false);
            assert!(!before.exists(Path::new("/d/kept")));
            assert!(!before.exists(Path::new("/d/lost")));
            let mut bytes = Vec::new();
            fs.sync_dir(Path::new("/d")).unwrap();
            let after = fs.crash(|_, _| false);
            bytes.clear();
            after
                .open(Path::new("/d/kept"))
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(bytes, b"synced");
            let torn = fs.crash(|_, sector| sector == 1);
            bytes.clear();
            torn.open(Path::new("/d/kept"))
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(
                bytes.len(),
                1024,
                "sector 1 reached the disk, sector 2 did not"
            );
            assert_eq!(&bytes[..6], b"synced");
            assert!(
                bytes[6..512].iter().all(|b| *b == 0),
                "sector 0 kept its synced image"
            );
            assert!(bytes[512..].iter().all(|b| *b == 7));
        }

        #[test]
        fn renames_are_durable_only_after_the_directory_sync_and_failures_are_injected() {
            let fs = SimFs::new();
            fs.create_dir_all(Path::new("/d")).unwrap();
            let file = fs.create_new(Path::new("/d/tmp")).unwrap();
            file.sync_all().unwrap();
            fs.sync_dir(Path::new("/d")).unwrap();
            fs.rename(Path::new("/d/tmp"), Path::new("/d/CURRENT"))
                .unwrap();
            assert!(fs.crash(|_, _| true).exists(Path::new("/d/tmp")));
            fs.sync_dir(Path::new("/d")).unwrap();
            assert!(fs.crash(|_, _| true).exists(Path::new("/d/CURRENT")));
            fs.fail_next(SimOp::Sync);
            assert!(file.sync_data().is_err());
            assert!(file.sync_data().is_ok());
            fs.fail_from(Some(fs.operations() + 1));
            assert!(fs.create_new(Path::new("/d/new")).is_err());
        }
    }
}
