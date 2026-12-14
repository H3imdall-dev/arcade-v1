//! Block bodies outside the B-tree: flat, append-only files beside the database (docs/FLATBODIES.md,
//! a prototype of docs/TIERED.md §2.1).
//!
//! A value of a chosen table that is at least [`MIN_LEN`] bytes long is appended to the current body
//! file (`<chain.mdbx>.bodies/00000001.dat`, a new file every [`FILE_MAX`] bytes) and the row keeps a
//! [`PTR_LEN`]-byte pointer instead: `0xfd | file u32 | offset u64 | length u32 | crc32 u32`. Reads
//! give back the bytes as if they were in the row, so no caller changes.
//!
//! **Integrity: the data first, the pointer second.** A commit that wrote bodies flushes them and
//! fdatasyncs every body file it touched, then records the end of the log (`vlog.end` in `_meta`) in
//! the same mdbx transaction as the pointers, then commits. A crash leaves at most bytes past the
//! recorded end, which the next open cuts off; an aborted transaction cuts its bytes off at once.
//! Every read checks the length and CRC, so a damaged file is reported, never served.
//!
//! A pointer can't be mistaken for a stored value: it is [`PTR_LEN`] bytes, and only values of at
//! least [`MIN_LEN`] bytes move out (a raw transaction is at least 60 bytes; a pruned stub is 33
//! bytes starting with 0xff, and stays in the row).
//!
//! Bytes of rows that are later deleted or replaced (a reorg, a pruned or sealed body) stay in the
//! files until a compaction rewrites them; that is left for later.

use crate::{Result, StoreError};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub const PTR_LEN: usize = 21;
pub const TAG: u8 = 0xfd;
/// Values shorter than this stay in the row.
pub const MIN_LEN: usize = 64;
/// One body file holds at most this many bytes (a value never spans two files).
#[cfg(not(test))]
pub const FILE_MAX: u64 = 1 << 30;
#[cfg(test)]
pub const FILE_MAX: u64 = 4096;
/// Tables whose long values move to the body files.
pub const TABLES: &[&str] = &["core.v1.block_tx"];
/// `_meta` keys: where the log ends at the last commit (file u32 | offset u64), and the folder
/// when it isn't the default one beside the file.
pub(crate) const END_KEY: &[u8] = b"vlog.end";
pub(crate) const DIR_KEY: &[u8] = b"vlog.dir";
/// Buffered appends are written out once this many bytes wait.
const BUF_MAX: usize = 8 << 20;

/// Read exactly `buf.len()` bytes at `off` (pread on Unix, seek_read on Windows).
pub(crate) fn read_at(f: &File, buf: &mut [u8], off: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(f, buf, off)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let n = std::os::windows::fs::FileExt::seek_read(f, &mut buf[done..], off + done as u64)?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
        }
        Ok(())
    }
}

fn write_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::write_all_at(f, buf, off)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            done += std::os::windows::fs::FileExt::seek_write(f, &buf[done..], off + done as u64)?;
        }
        Ok(())
    }
}

/// A new file's name reaches the disk (fsync of the folder; Windows has no such call and needs none).
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

pub(crate) fn is_ptr(v: &[u8]) -> bool {
    v.len() == PTR_LEN && v[0] == TAG
}

pub(crate) fn ptr_len(v: &[u8]) -> u32 {
    u32::from_be_bytes(v[13..17].try_into().unwrap())
}

/// The default folder for a database's bodies: `<file>.bodies`.
pub fn default_dir(db_path: &Path) -> PathBuf {
    let mut s = db_path.as_os_str().to_owned();
    s.push(".bodies");
    PathBuf::from(s)
}

fn file_path(dir: &Path, no: u32) -> PathBuf {
    dir.join(format!("{no:08}.dat"))
}

fn other(e: impl std::fmt::Display) -> StoreError {
    StoreError::Other(format!("body files: {e}"))
}

struct Writer {
    /// The file being appended to, its number, and the offset where the next value goes.
    no: u32,
    file: Option<File>,
    pos: u64,
    /// Bytes appended but not yet written to the file; they start at `buf_at`.
    buf: Vec<u8>,
    buf_at: u64,
    /// Files written since the last commit, to fdatasync before it.
    unsynced: Vec<u32>,
    /// Where the log ended at the last commit.
    committed: (u32, u64),
    /// A file was started since the last commit (its name must reach the disk too).
    new_file: bool,
}

pub struct VLog {
    dir: PathBuf,
    /// Whether the folder is the default one (a copy of the database can take its bodies along).
    pub(crate) default_dir: bool,
    readers: RwLock<HashMap<u32, Arc<File>>>,
    w: Mutex<Writer>,
    /// (file, offset) of the end of what is written to the current file, for readers outside the writer.
    flushed: AtomicU64,
    flushed_no: AtomicU64,
    read_only: bool,
    /// The database doesn't flush each commit (SafeNoSync): the bodies aren't either; they are synced
    /// before every flush the database does ([`VLog::sync`]), so the last steady state a power cut rolls
    /// back to always has its bodies on disk. A program crash loses nothing either way.
    lazy: bool,
}

impl VLog {
    /// Open the log at `dir`, cutting off whatever lies past `end` (a crash between the body write
    /// and the commit). `end` is None for a log no commit has used yet.
    pub(crate) fn open(dir: PathBuf, default_dir: bool, end: Option<(u32, u64)>, read_only: bool, lazy: bool) -> Result<VLog> {
        if !read_only {
            // A log that has been written to must find its folder: one on another drive that isn't
            // mounted is refused, never started again on the empty mount point.
            if end.is_some() && !dir.is_dir() {
                return Err(StoreError::Other(format!("body files: the folder {} isn't there (a drive not mounted?)", dir.display())));
            }
            std::fs::create_dir_all(&dir).map_err(other)?;
        }
        let (no, pos) = end.unwrap_or((1, 0));
        if !read_only {
            // Files past the last committed one hold nothing a row points at.
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name();
                    let Some(n) = name.to_str().and_then(|s| s.strip_suffix(".dat")).and_then(|s| s.parse::<u32>().ok()) else { continue };
                    if n > no {
                        std::fs::remove_file(e.path()).map_err(other)?;
                    }
                }
            }
            let f = OpenOptions::new().create(true).read(true).write(true).open(file_path(&dir, no)).map_err(other)?;
            let len = f.metadata().map_err(other)?.len();
            if len < pos {
                return Err(StoreError::Other(format!(
                    "body file {} is {len} bytes, the database says {pos} were written: the files don't match the database",
                    file_path(&dir, no).display()
                )));
            }
            if len > pos {
                f.set_len(pos).map_err(other)?;
            }
            f.sync_data().map_err(other)?;
            sync_dir(&dir).map_err(other)?;
        }
        Ok(VLog {
            dir,
            default_dir,
            readers: RwLock::new(HashMap::new()),
            w: Mutex::new(Writer { no, file: None, pos, buf: Vec::new(), buf_at: pos, unsynced: Vec::new(), committed: (no, pos), new_file: false }),
            flushed: AtomicU64::new(pos),
            flushed_no: AtomicU64::new(no as u64),
            read_only,
            lazy,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn applies(table: &str, value: &[u8]) -> bool {
        value.len() >= MIN_LEN && TABLES.contains(&table)
    }

    /// Append `value`; returns the pointer to keep in the row. Only inside a write transaction.
    pub(crate) fn append(&self, value: &[u8]) -> Result<[u8; PTR_LEN]> {
        if self.read_only {
            return Err(other("opened read-only"));
        }
        let mut w = self.w.lock().unwrap();
        let len = value.len() as u64;
        if w.pos > 0 && w.pos + len > FILE_MAX {
            self.write_out(&mut w)?;
            let next = w.no + 1;
            if !w.unsynced.contains(&w.no) {
                let n = w.no;
                w.unsynced.push(n);
            }
            w.no = next;
            w.new_file = true;
            w.file = None;
            w.pos = 0;
            w.buf_at = 0;
            self.flushed_no.store(next as u64, Ordering::Release);
            self.flushed.store(0, Ordering::Release);
        }
        let (no, off) = (w.no, w.pos);
        w.buf.extend_from_slice(value);
        w.pos += len;
        if w.buf.len() >= BUF_MAX {
            self.write_out(&mut w)?;
        }
        let mut p = [0u8; PTR_LEN];
        p[0] = TAG;
        p[1..5].copy_from_slice(&no.to_be_bytes());
        p[5..13].copy_from_slice(&off.to_be_bytes());
        p[13..17].copy_from_slice(&(value.len() as u32).to_be_bytes());
        p[17..21].copy_from_slice(&crc32fast::hash(value).to_be_bytes());
        Ok(p)
    }

    fn current(&self, w: &mut Writer) -> Result<()> {
        if w.file.is_none() {
            w.file = Some(OpenOptions::new().create(true).read(true).write(true).open(file_path(&self.dir, w.no)).map_err(other)?);
        }
        Ok(())
    }

    /// Write the buffered bytes to the current file (not synced).
    fn write_out(&self, w: &mut Writer) -> Result<()> {
        if w.buf.is_empty() {
            return Ok(());
        }
        self.current(w)?;
        let at = w.buf_at;
        let buf = std::mem::take(&mut w.buf);
        write_at(w.file.as_ref().unwrap(), &buf, at).map_err(other)?;
        w.buf_at = at + buf.len() as u64;
        if !w.unsynced.contains(&w.no) {
            let n = w.no;
            w.unsynced.push(n);
        }
        self.flushed.store(w.buf_at, Ordering::Release);
        Ok(())
    }

    /// Before a commit: everything appended is on disk. Returns the end to record, or None when
    /// this transaction appended nothing.
    pub(crate) fn prepare_commit(&self) -> Result<Option<(u32, u64)>> {
        let mut w = self.w.lock().unwrap();
        if (w.no, w.pos) == w.committed {
            return Ok(None);
        }
        self.write_out(&mut w)?;
        if !self.lazy {
            self.sync_locked(&mut w)?;
        }
        Ok(Some((w.no, w.pos)))
    }

    /// Every body written so far is on disk (before the database flushes its commits).
    pub(crate) fn sync(&self) -> Result<()> {
        if self.read_only {
            return Ok(());
        }
        let mut w = self.w.lock().unwrap();
        self.write_out(&mut w)?;
        self.sync_locked(&mut w)
    }

    fn sync_locked(&self, w: &mut Writer) -> Result<()> {
        for n in std::mem::take(&mut w.unsynced) {
            if n == w.no {
                self.current(w)?;
                w.file.as_ref().unwrap().sync_data().map_err(other)?;
            } else {
                File::open(file_path(&self.dir, n)).and_then(|f| f.sync_data()).map_err(other)?;
            }
        }
        if std::mem::take(&mut w.new_file) {
            sync_dir(&self.dir).map_err(other)?;
        }
        Ok(())
    }

    /// After the commit that recorded `end`.
    pub(crate) fn committed(&self, end: (u32, u64)) {
        self.w.lock().unwrap().committed = end;
    }

    /// The transaction didn't commit: cut its bytes off.
    pub(crate) fn rollback(&self) {
        let mut w = self.w.lock().unwrap();
        let (no, pos) = w.committed;
        if (w.no, w.pos) == (no, pos) {
            return;
        }
        w.buf.clear();
        for n in (no + 1)..=w.no {
            let _ = std::fs::remove_file(file_path(&self.dir, n));
            self.readers.write().unwrap().remove(&n);
        }
        if w.no != no {
            w.file = None;
        }
        w.no = no;
        w.pos = pos;
        w.buf_at = pos;
        w.unsynced.clear();
        w.new_file = false;
        if let Ok(f) = OpenOptions::new().write(true).open(file_path(&self.dir, no)) {
            let _ = f.set_len(pos);
        }
        self.flushed_no.store(no as u64, Ordering::Release);
        self.flushed.store(pos, Ordering::Release);
    }

    fn reader(&self, no: u32) -> Result<Arc<File>> {
        if let Some(f) = self.readers.read().unwrap().get(&no) {
            return Ok(f.clone());
        }
        let f = Arc::new(File::open(file_path(&self.dir, no)).map_err(other)?);
        self.readers.write().unwrap().insert(no, f.clone());
        Ok(f)
    }

    /// The bytes a pointer stands for, checked.
    pub(crate) fn resolve(&self, table: &str, p: &[u8]) -> Result<Vec<u8>> {
        let no = u32::from_be_bytes(p[1..5].try_into().unwrap());
        let off = u64::from_be_bytes(p[5..13].try_into().unwrap());
        let len = ptr_len(p) as usize;
        let crc = u32::from_be_bytes(p[17..21].try_into().unwrap());
        let mut v = vec![0u8; len];
        let on_disk = (no as u64) < self.flushed_no.load(Ordering::Acquire)
            || off + len as u64 <= self.flushed.load(Ordering::Acquire);
        if on_disk {
            read_at(&*self.reader(no)?, &mut v, off).map_err(other)?;
        } else {
            // Appended in this write transaction and still in the buffer.
            let w = self.w.lock().unwrap();
            if no == w.no && off >= w.buf_at && off + len as u64 <= w.buf_at + w.buf.len() as u64 {
                let s = (off - w.buf_at) as usize;
                v.copy_from_slice(&w.buf[s..s + len]);
            } else {
                drop(w);
                read_at(&*self.reader(no)?, &mut v, off).map_err(other)?;
            }
        }
        if crc32fast::hash(&v) != crc {
            let _ = table;
            return Err(StoreError::Other(format!("body file {} at {off}: the bytes don't match their check ({len} bytes)", file_path(&self.dir, no).display())));
        }
        Ok(v)
    }

    /// Total bytes in the body files.
    pub fn bytes(&self) -> u64 {
        std::fs::read_dir(&self.dir)
            .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
            .unwrap_or(0)
    }

    /// Copy every body file into `dest` (for a copy of the database).
    pub(crate) fn copy_to(&self, dest: &Path) -> Result<()> {
        std::fs::create_dir_all(dest).map_err(other)?;
        let rd = std::fs::read_dir(&self.dir).map_err(other)?;
        for e in rd.flatten() {
            std::fs::copy(e.path(), dest.join(e.file_name())).map_err(other)?;
        }
        Ok(())
    }
}

pub(crate) fn encode_end(end: (u32, u64)) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[..4].copy_from_slice(&end.0.to_be_bytes());
    b[4..].copy_from_slice(&end.1.to_be_bytes());
    b
}

pub(crate) fn decode_end(b: &[u8]) -> Option<(u32, u64)> {
    (b.len() == 12).then(|| (u32::from_be_bytes(b[..4].try_into().unwrap()), u64::from_be_bytes(b[4..].try_into().unwrap())))
}
