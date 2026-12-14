//! Moving an existing database's block bodies out to flat files (docs/FLATBODIES.md, "Moving an
//! existing chain"): the store side of `arcaded chain-flatten`.
//!
//! The source file is only read. Every table is copied in key order with appends into a new file
//! (so the new file is packed densely: the compaction), and on the way the long values of the body
//! tables (crate::vlog::TABLES) go to the new file's body files and the rows keep pointers.
//!
//! **Resumable.** Each write transaction of the copy also records, in the new file's `_meta`, where
//! the copy stands (`flatten.pos`: table and last key) and what it has copied so far per table
//! (`flatten.sums`: rows, bytes, pointers, and a digest). Both commit with the rows they describe,
//! and the bodies are written before the pointers (crate::vlog), so a stop at any point (kill -9,
//! a power cut) leaves a file that is whole up to its last commit, and the next run goes on from
//! there. The source's identity (`flatten.src`: inode, size, last transaction) is recorded at the
//! start: a source that changed since (the arcade ran on it) makes the copy stale, to start over.
//!
//! **Checked.** [`verify`] reads the whole new file back: every table's row count against the
//! source's, every row (bodies read from their files, each checked against its length and CRC)
//! into the same per-table digest as the copy took of the source, the bodies' total against the
//! files' size, and a random sample of rows read from both files and compared byte for byte.
//!
//! The digest of a table is the sum (mod 2^128) of a BLAKE3 hash of each row (table, key, value):
//! independent of order, so the copy and the check can each take it in one pass.

use crate::{vlog, Result, Store, StoreError, META};
use libmdbx::{TableFlags, WriteFlags};
use std::borrow::Cow;
use std::time::{Duration, Instant};

/// `_meta` keys of a copy in progress (never copied from a source).
pub const PREFIX: &[u8] = b"flatten.";
const SRC: &[u8] = b"flatten.src";
const POS: &[u8] = b"flatten.pos";
const SUMS: &[u8] = b"flatten.sums";
const COPIED: &[u8] = b"flatten.copied";
const VERIFIED: &[u8] = b"flatten.verified";
/// Set when the new file is ready to take the source's place (a short text: when, from what).
pub const DONE: &[u8] = b"flatten.done";

/// Source bytes (keys plus values) per write transaction of the copy, and the longest a
/// transaction stays open (the progress a stop can lose).
#[cfg(not(test))]
const TXN_BYTES: u64 = 256 << 20;
#[cfg(test)]
const TXN_BYTES: u64 = 3000;
const TXN_SECS: u64 = 15;
/// Tests: the copy stops with an error after this many commits (0: never), as a kill would.
#[cfg(test)]
thread_local! {
    static STOP_AFTER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// A flush of the new file (bodies, then the database) at least this often: what a power cut can lose.
const SYNC_SECS: u64 = 120;
/// Persistent table flags mdbx keeps (REVERSE_KEY, DUP_SORT, INTEGER_KEY, DUP_FIXED, INTEGER_DUP, REVERSE_DUP).
const FLAG_MASK: u32 = 0x7e;

/// What has been copied (or checked) of one table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sum {
    pub rows: u64,
    /// Keys plus values, as the source holds them.
    pub bytes: u64,
    /// Rows whose value is in the body files, and those values' bytes.
    pub ptrs: u64,
    pub ptr_bytes: u64,
    pub digest: u128,
}

impl Sum {
    fn add(&mut self, table: &str, k: &[u8], v: &[u8], ptr: bool) {
        self.rows += 1;
        self.bytes += (k.len() + v.len()) as u64;
        if ptr {
            self.ptrs += 1;
            self.ptr_bytes += v.len() as u64;
        }
        let mut h = blake3::Hasher::new();
        h.update(&(table.len() as u32).to_le_bytes());
        h.update(table.as_bytes());
        h.update(&(k.len() as u32).to_le_bytes());
        h.update(k);
        h.update(v);
        let d = h.finalize();
        self.digest = self.digest.wrapping_add(u128::from_le_bytes(d.as_bytes()[..16].try_into().unwrap()));
    }
}

/// One table of a file, from mdbx's own list of tables.
#[derive(Clone, Debug)]
pub struct TableInfo {
    pub name: String,
    pub flags: u32,
    pub entries: u64,
    /// Pages the table takes (leaf, branch and overflow), in bytes.
    pub disk_bytes: u64,
}

impl TableInfo {
    pub fn dup(&self) -> bool {
        self.flags & TableFlags::DUP_SORT.bits() != 0
    }
}

/// Where a copy or check stands, for the progress lines.
#[derive(Clone, Debug)]
pub struct Note {
    pub phase: &'static str,
    pub table: String,
    pub table_no: usize,
    pub tables: usize,
    /// Of the whole job (by the tables' sizes, and the key reached in the current table).
    pub frac: f64,
    /// Bytes (keys plus values) and rows done in this run.
    pub bytes: u64,
    pub rows: u64,
    /// Bytes of the current table's values that went to (or were read from) the body files in this run.
    pub body_bytes: u64,
}

fn other(s: impl Into<String>) -> StoreError {
    StoreError::Other(s.into())
}

fn is_internal_meta(k: &[u8]) -> bool {
    k.starts_with(PREFIX) || k.starts_with(b"vlog.")
}

impl Store {
    /// Every named table in the file, from mdbx's catalogue (so a table no schema knows is seen too),
    /// in name order.
    pub fn all_tables(&self) -> Result<Vec<TableInfo>> {
        let txn = self.db.begin_ro_txn()?;
        let main = txn.open_table(None)?;
        let mut names = Vec::new();
        {
            let mut c = txn.cursor(&main)?;
            let mut cur: Option<(Vec<u8>, Cow<[u8]>)> = c.first()?;
            while let Some((k, _)) = cur {
                if let Ok(n) = String::from_utf8(k) {
                    names.push(n);
                }
                cur = c.next()?;
            }
        }
        let mut out = Vec::new();
        for name in names {
            let Ok(t) = txn.open_table(Some(&name)) else { continue };
            let flags = txn.table_flags(&t)?.bits() & FLAG_MASK;
            let st = txn.table_stat(&t)?;
            let pages = (st.leaf_pages() + st.branch_pages() + st.overflow_pages()) as u64;
            out.push(TableInfo { name, flags, entries: st.entries() as u64, disk_bytes: pages * st.page_size() as u64 });
        }
        Ok(out)
    }

    /// This file as it is now: inode, size and last transaction. Changes with any commit.
    pub fn identity(&self) -> Result<String> {
        let m = std::fs::metadata(&self.path).map_err(|e| other(format!("{}: {e}", self.path.display())))?;
        #[cfg(unix)]
        let ino = std::os::unix::fs::MetadataExt::ino(&m);
        #[cfg(not(unix))]
        let ino = 0u64;
        let txn = self.db.begin_ro_txn()?.id();
        Ok(format!("ino {ino} size {} txn {txn}", m.len()))
    }

    /// A `_meta` value (any key, the copy's own included).
    pub fn meta_get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let txn = self.db.begin_ro_txn()?;
        let meta = txn.open_table(Some(META))?;
        Ok(txn.get(&meta, key)?)
    }

    /// Where this file's body files are recorded to be (crate::vlog): None for a file that has none,
    /// Some(None) beside the file, Some(Some(dir)) in another folder.
    pub fn bodies_recorded(&self) -> Result<Option<Option<std::path::PathBuf>>> {
        if self.meta_get(vlog::END_KEY)?.is_none() {
            return Ok(None);
        }
        Ok(Some(self.meta_get(vlog::DIR_KEY)?.map(|d| std::path::PathBuf::from(String::from_utf8_lossy(&d).into_owned()))))
    }
}

fn enc_pos(idx: u32, k: &[u8], v: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(12 + k.len() + v.len());
    b.extend_from_slice(&idx.to_be_bytes());
    b.extend_from_slice(&(k.len() as u32).to_be_bytes());
    b.extend_from_slice(k);
    b.extend_from_slice(&(v.len() as u32).to_be_bytes());
    b.extend_from_slice(v);
    b
}

/// (table index, last key copied, last value copied: dup tables only). An empty key: none yet.
fn dec_pos(b: &[u8]) -> Option<(u32, Vec<u8>, Vec<u8>)> {
    let idx = u32::from_be_bytes(b.get(..4)?.try_into().ok()?);
    let kl = u32::from_be_bytes(b.get(4..8)?.try_into().ok()?) as usize;
    let k = b.get(8..8 + kl)?.to_vec();
    let vl = u32::from_be_bytes(b.get(8 + kl..12 + kl)?.try_into().ok()?) as usize;
    let v = b.get(12 + kl..12 + kl + vl)?.to_vec();
    Some((idx, k, v))
}

fn enc_sums(s: &[Sum]) -> Vec<u8> {
    let mut b = Vec::with_capacity(s.len() * 48);
    for x in s {
        for n in [x.rows, x.bytes, x.ptrs, x.ptr_bytes] {
            b.extend_from_slice(&n.to_be_bytes());
        }
        b.extend_from_slice(&x.digest.to_be_bytes());
    }
    b
}

fn dec_sums(b: &[u8]) -> Vec<Sum> {
    b.chunks_exact(48)
        .map(|c| {
            let n = |i: usize| u64::from_be_bytes(c[i * 8..i * 8 + 8].try_into().unwrap());
            Sum { rows: n(0), bytes: n(1), ptrs: n(2), ptr_bytes: n(3), digest: u128::from_be_bytes(c[32..48].try_into().unwrap()) }
        })
        .collect()
}

/// The tables to copy, `_meta` first (it registers the add-on tables), then by name.
fn plan(src: &Store) -> Result<Vec<TableInfo>> {
    let mut t = src.all_tables()?;
    t.sort_by(|a, b| (a.name != META, &a.name).cmp(&(b.name != META, &b.name)));
    if t.first().map(|t| t.name.as_str()) != Some(META) {
        return Err(other("the source has no _meta table"));
    }
    Ok(t)
}

/// How far `k` is between `first` and `last` (0..1), reading the bytes after their common prefix.
fn key_frac(k: &[u8], first: &[u8], last: &[u8]) -> f64 {
    let common = first.iter().zip(last).take_while(|(a, b)| a == b).count();
    let num = |b: &[u8]| -> f64 {
        let mut x = [0u8; 8];
        for (i, v) in b.iter().skip(common).take(8).enumerate() {
            x[i] = *v;
        }
        u64::from_be_bytes(x) as f64
    };
    let (f, l, x) = (num(first), num(last), num(k));
    if l <= f {
        return 0.0;
    }
    ((x - f) / (l - f)).clamp(0.0, 1.0)
}

/// First and last key of a table (for the progress estimate).
fn ends(s: &Store, name: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    let txn = s.db.begin_ro_txn()?;
    let t = txn.open_table(Some(name))?;
    let mut c = txn.cursor(&t)?;
    let f: Option<(Vec<u8>, Cow<[u8]>)> = c.first()?;
    let l: Option<(Vec<u8>, Cow<[u8]>)> = c.last()?;
    Ok((f.map(|x| x.0).unwrap_or_default(), l.map(|x| x.0).unwrap_or_default()))
}

/// The state a new file's copy is in.
#[derive(Debug, PartialEq, Eq)]
pub enum State {
    /// Nothing copied yet (a new file).
    New,
    /// Made from another source (or the same one since changed): start over.
    Stale,
    Copying,
    Copied,
    Verified,
    Done,
}

/// Where the copy into `dst` stands, for a source whose [`Store::identity`] is `src_id`.
pub fn state(dst: &Store, src_id: &str) -> Result<State> {
    let v = [SRC, DONE, VERIFIED, COPIED].iter().map(|k| dst.meta_get(k)).collect::<Result<Vec<_>>>()?;
    Ok(state_of_meta(&v, src_id))
}

fn state_of_meta(v: &[Option<Vec<u8>>], src_id: &str) -> State {
    match &v[0] {
        None => State::New,
        Some(id) if id != src_id.as_bytes() => State::Stale,
        _ if v[1].is_some() => State::Done,
        _ if v[2].is_some() => State::Verified,
        _ if v[3].is_some() => State::Copied,
        _ => State::Copying,
    }
}

/// [`state`] of the file at `path` before opening it as a store, and where its body files are
/// recorded to be (as [`Store::bodies_recorded`]). Safe after a kill (crate::Store::probe_meta).
pub fn probe(path: &std::path::Path, schema: &'static crate::Schema, src_id: &str) -> Result<(State, Option<Option<std::path::PathBuf>>)> {
    let v = Store::probe_meta(path, schema, &[SRC, DONE, VERIFIED, COPIED, vlog::END_KEY, vlog::DIR_KEY])?;
    let bodies = v[4].as_ref().map(|_| v[5].as_ref().map(|d| std::path::PathBuf::from(String::from_utf8_lossy(d).into_owned())));
    Ok((state_of_meta(&v, src_id), bodies))
}

/// Copy every table of `src` into `dst` (which must use body files), from where an earlier run
/// stopped. `src_id` is `src`'s [`Store::identity`]. `note` is called every few seconds.
pub fn copy(src: &Store, dst: &Store, src_id: &str, note: &mut dyn FnMut(&Note)) -> Result<Vec<Sum>> {
    if src.vlog.is_some() {
        return Err(other("the source already keeps block bodies in body files"));
    }
    if dst.vlog.is_none() {
        return Err(other("the new file has no body files"));
    }
    let tables = plan(src)?;
    match state(dst, src_id)? {
        State::Stale => return Err(other("the new file was made from another source (or the source changed since): start over")),
        State::New => {
            // Every table as the source has it, then the start: one commit.
            let w = dst.begin_write()?;
            for t in &tables {
                w.txn.create_table(Some(&t.name), TableFlags::from_bits_retain(t.flags))?;
            }
            let meta = w.txn.open_table(Some(META))?;
            w.txn.put(&meta, SRC, src_id.as_bytes(), WriteFlags::UPSERT)?;
            w.txn.put(&meta, POS, enc_pos(0, &[], &[]), WriteFlags::UPSERT)?;
            w.txn.put(&meta, SUMS, enc_sums(&vec![Sum::default(); tables.len()]), WriteFlags::UPSERT)?;
            drop(meta);
            w.commit()?;
        }
        State::Copying => {}
        _ => return Ok(dec_sums(&dst.meta_get(SUMS)?.unwrap_or_default())),
    }
    let mut sums = dec_sums(&dst.meta_get(SUMS)?.unwrap_or_default());
    if sums.len() != tables.len() {
        return Err(other(format!("the copy in progress has {} tables, the source {}: start over", sums.len(), tables.len())));
    }
    let (start, mut last_k, mut last_v) = dst.meta_get(POS)?.as_deref().and_then(dec_pos).ok_or_else(|| other("the copy's position is unreadable"))?;
    let total: f64 = tables.iter().map(|t| t.disk_bytes.max(1) as f64).sum();
    let (mut run_bytes, mut run_rows, mut last_note, mut last_sync) = (0u64, 0u64, Instant::now(), Instant::now());
    let _ahead = src.streaming();
    for idx in start as usize..tables.len() {
        let t = &tables[idx];
        let (name, dup, is_meta) = (t.name.as_str(), t.dup(), t.name == META);
        let body_table = vlog::TABLES.contains(&name);
        let done_before: f64 = tables[..idx].iter().map(|t| t.disk_bytes.max(1) as f64).sum();
        let (first, last) = ends(src, name)?;
        let mut body_run = 0u64;
        let rtxn = src.db.begin_ro_txn()?;
        let st = rtxn.open_table(Some(name))?;
        let mut cur = rtxn.cursor(&st)?;
        // From the start, or just past the last row an earlier run committed.
        let mut row: Option<(Cow<[u8]>, Cow<[u8]>)> = if last_k.is_empty() {
            cur.first()?
        } else {
            let mut r: Option<(Cow<[u8]>, Cow<[u8]>)> = cur.set_range(&last_k)?;
            while let Some((k, v)) = &r {
                if k.as_ref() == last_k.as_slice() && (!dup || v.as_ref() <= last_v.as_slice()) {
                    r = cur.next()?;
                } else {
                    break;
                }
            }
            r
        };
        loop {
            let w = dst.begin_write()?;
            let (mut in_txn, opened) = (0u64, Instant::now());
            let mut end_of_table = false;
            {
                let dt = w.txn.open_table(Some(name))?;
                loop {
                    let Some((k, v)) = row.take() else {
                        end_of_table = true;
                        break;
                    };
                    if !(is_meta && is_internal_meta(&k)) {
                        let ptr = if body_table { w.body(name, &v)? } else { None };
                        let stored: &[u8] = ptr.as_ref().map_or(&v[..], |p| &p[..]);
                        let flags = if is_meta {
                            WriteFlags::UPSERT
                        } else if dup {
                            WriteFlags::APPEND_DUP
                        } else {
                            WriteFlags::APPEND
                        };
                        match w.txn.put(&dt, &k, stored, flags) {
                            Ok(()) => {}
                            Err(libmdbx::Error::KeyMismatch) | Err(libmdbx::Error::KeyExist) => w.txn.put(&dt, &k, stored, WriteFlags::UPSERT)?,
                            Err(e) => return Err(e.into()),
                        }
                        sums[idx].add(name, &k, &v, ptr.is_some());
                        if ptr.is_some() {
                            body_run += v.len() as u64;
                        }
                        let n = (k.len() + v.len()) as u64;
                        in_txn += n;
                        run_bytes += n;
                        run_rows += 1;
                    }
                    last_k.clear();
                    last_k.extend_from_slice(&k);
                    last_v.clear();
                    if dup {
                        last_v.extend_from_slice(&v);
                    }
                    row = cur.next()?;
                    if in_txn >= TXN_BYTES || opened.elapsed() >= Duration::from_secs(TXN_SECS) {
                        break;
                    }
                }
            }
            let meta = w.txn.open_table(Some(META))?;
            let pos = if end_of_table { enc_pos(idx as u32 + 1, &[], &[]) } else { enc_pos(idx as u32, &last_k, &last_v) };
            w.txn.put(&meta, POS, pos, WriteFlags::UPSERT)?;
            w.txn.put(&meta, SUMS, enc_sums(&sums), WriteFlags::UPSERT)?;
            if end_of_table && idx + 1 == tables.len() {
                w.txn.put(&meta, COPIED, b"1", WriteFlags::UPSERT)?;
            }
            drop(meta);
            w.commit()?;
            #[cfg(test)]
            {
                let n = STOP_AFTER.with(|c| c.get());
                if n > 0 {
                    STOP_AFTER.with(|c| c.set(n - 1));
                    if n == 1 {
                        return Err(other("stopped (test)"));
                    }
                }
            }
            if last_sync.elapsed() >= Duration::from_secs(SYNC_SECS) {
                dst.sync()?;
                last_sync = Instant::now();
            }
            if last_note.elapsed() >= Duration::from_secs(5) || end_of_table {
                let f = if end_of_table { 1.0 } else { key_frac(&last_k, &first, &last) };
                note(&Note {
                    phase: "copy",
                    table: name.to_string(),
                    table_no: idx + 1,
                    tables: tables.len(),
                    frac: (done_before + f * t.disk_bytes.max(1) as f64) / total,
                    bytes: run_bytes,
                    rows: run_rows,
                    body_bytes: body_run,
                });
                last_note = Instant::now();
            }
            if end_of_table {
                break;
            }
        }
        last_k.clear();
        last_v.clear();
    }
    dst.sync()?;
    Ok(sums)
}

/// What [`verify`] found (it returns an error at the first difference).
#[derive(Debug, Clone)]
pub struct Verified {
    pub tables: usize,
    pub rows: u64,
    pub bytes: u64,
    pub ptrs: u64,
    pub body_bytes: u64,
    pub samples: usize,
}

/// Reads body files front to back in large pieces (the pointers of a copied table come in the
/// order their bodies were written), checking each value's length and CRC as crate::vlog does.
struct SeqBodies<'a> {
    log: &'a vlog::VLog,
    no: u32,
    at: u64,
    buf: Vec<u8>,
    file: Option<std::fs::File>,
}

const SEQ_CHUNK: usize = 16 << 20;

impl SeqBodies<'_> {
    fn get(&mut self, p: &[u8]) -> Result<Vec<u8>> {
        let no = u32::from_be_bytes(p[1..5].try_into().unwrap());
        let off = u64::from_be_bytes(p[5..13].try_into().unwrap());
        let len = vlog::ptr_len(p) as usize;
        let crc = u32::from_be_bytes(p[17..21].try_into().unwrap());
        if len > SEQ_CHUNK / 2 {
            return self.log.resolve(vlog::TABLES[0], p);
        }
        let inside = no == self.no && off >= self.at && off + len as u64 <= self.at + self.buf.len() as u64;
        if !inside {
            if no != self.no || self.file.is_none() {
                self.file = Some(std::fs::File::open(self.log.dir().join(format!("{no:08}.dat"))).map_err(|e| other(format!("body file {no}: {e}")))?);
                self.no = no;
            }
            let f = self.file.as_ref().unwrap();
            let size = f.metadata().map_err(|e| other(e.to_string()))?.len();
            if off + len as u64 > size {
                return Err(other(format!("body file {no:08}.dat is {size} bytes; a row points at {off}+{len}")));
            }
            let n = (SEQ_CHUNK as u64).min(size - off) as usize;
            self.buf.resize(n, 0);
            vlog::read_at(f, &mut self.buf, off).map_err(|e| other(format!("body file {no:08}.dat at {off}: {e}")))?;
            self.at = off;
        }
        let s = (off - self.at) as usize;
        let v = self.buf[s..s + len].to_vec();
        if crc32fast::hash(&v) != crc {
            return Err(other(format!("body file {no:08}.dat at {off}: the bytes don't match their check ({len} bytes)")));
        }
        Ok(v)
    }
}

/// Read the whole of `dst` back and check it against `src` and the copy's sums (see the module
/// notes); then a random sample of `samples` rows from both files, compared byte for byte.
/// Marks `dst` verified.
pub fn verify(src: &Store, dst: &Store, src_id: &str, samples: usize, note: &mut dyn FnMut(&Note)) -> Result<Verified> {
    match state(dst, src_id)? {
        State::Copied => {}
        State::Verified | State::Done => {}
        s => return Err(other(format!("the copy isn't finished ({s:?})"))),
    }
    let Some(log) = dst.vlog.as_ref() else { return Err(other("the new file has no body files")) };
    let tables = plan(src)?;
    let want = dec_sums(&dst.meta_get(SUMS)?.unwrap_or_default());
    if want.len() != tables.len() {
        return Err(other("the copy's sums don't match the source's tables"));
    }
    // Row counts: mdbx's own, per table (the source's _meta is compared by the digest: the new
    // file's has the copy's own keys too). A table only the new file has must be empty.
    let dst_tables = dst.all_tables()?;
    for t in &tables {
        let Some(d) = dst_tables.iter().find(|d| d.name == t.name) else { return Err(other(format!("{}: missing in the new file", t.name))) };
        if d.flags != t.flags {
            return Err(other(format!("{}: flags {:#x} in the new file, {:#x} in the source", t.name, d.flags, t.flags)));
        }
        if t.name != META && d.entries != t.entries {
            return Err(other(format!("{}: {} rows in the new file, {} in the source", t.name, d.entries, t.entries)));
        }
        if t.name != META && want[tables.iter().position(|x| x.name == t.name).unwrap()].rows != t.entries {
            return Err(other(format!("{}: {} rows copied, {} in the source", t.name, want[tables.iter().position(|x| x.name == t.name).unwrap()].rows, t.entries)));
        }
    }
    for d in &dst_tables {
        if d.entries > 0 && !tables.iter().any(|t| t.name == d.name) {
            return Err(other(format!("{}: in the new file only, with {} rows", d.name, d.entries)));
        }
    }
    // Every row, read back.
    let total: f64 = dst_tables.iter().filter(|d| tables.iter().any(|t| t.name == d.name)).map(|d| d.disk_bytes.max(1) as f64).sum::<f64>()
        + want.iter().map(|s| s.ptr_bytes as f64).sum::<f64>();
    let mut done = 0f64;
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let (mut rng, mut seen_b, mut seen_o) = (0x9e37_79b9_7f4a_7c15u64 ^ seed ^ ((std::process::id() as u64) << 17) | 1, 0u64, 0u64);
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let half = samples / 2;
    let (mut pick_b, mut pick_o): (Vec<(usize, Vec<u8>)>, Vec<(usize, Vec<u8>)>) = (Vec::new(), Vec::new());
    let (mut run_bytes, mut run_rows, mut last_note) = (0u64, 0u64, Instant::now());
    let mut out = Verified { tables: tables.len(), rows: 0, bytes: 0, ptrs: 0, body_bytes: 0, samples: 0 };
    let _ahead = dst.streaming();
    for (idx, t) in tables.iter().enumerate() {
        let name = t.name.as_str();
        let is_meta = name == META;
        let body_table = vlog::TABLES.contains(&name);
        let d_bytes = dst_tables.iter().find(|d| d.name == t.name).map_or(1, |d| d.disk_bytes.max(1)) as f64;
        let (first, last) = ends(dst, name)?;
        let mut got = Sum::default();
        let mut seq = SeqBodies { log, no: 0, at: 0, buf: Vec::new(), file: None };
        let mut body_run = 0u64;
        let txn = dst.db.begin_ro_txn()?;
        let dt = txn.open_table(Some(name))?;
        let mut c = txn.cursor(&dt)?;
        let mut cur: Option<(Cow<[u8]>, Cow<[u8]>)> = c.first()?;
        let mut n = 0u64;
        while let Some((k, v)) = cur {
            if !(is_meta && is_internal_meta(&k)) {
                let ptr = body_table && vlog::is_ptr(&v);
                let val: Cow<[u8]> = if ptr { Cow::Owned(seq.get(&v)?) } else { v };
                got.add(name, &k, &val, ptr);
                if ptr {
                    body_run += val.len() as u64;
                }
                run_bytes += (k.len() + val.len()) as u64;
                run_rows += 1;
                // Sample rows: half of them block bodies, half from every other table (not _meta).
                if !is_meta {
                    let (seen, pick) = if body_table { (&mut seen_b, &mut pick_b) } else { (&mut seen_o, &mut pick_o) };
                    *seen += 1;
                    if pick.len() < half {
                        pick.push((idx, k.to_vec()));
                    } else if half > 0 {
                        let j = next() % *seen;
                        if (j as usize) < half {
                            pick[j as usize] = (idx, k.to_vec());
                        }
                    }
                }
            }
            n += 1;
            if n % 4096 == 0 && last_note.elapsed() >= Duration::from_secs(5) {
                let f = key_frac(&k, &first, &last);
                note(&Note {
                    phase: "verify",
                    table: name.to_string(),
                    table_no: idx + 1,
                    tables: tables.len(),
                    frac: ((done + f * (d_bytes + want[idx].ptr_bytes as f64)) / total).min(1.0),
                    bytes: run_bytes,
                    rows: run_rows,
                    body_bytes: body_run,
                });
                last_note = Instant::now();
            }
            cur = c.next()?;
        }
        done += d_bytes + want[idx].ptr_bytes as f64;
        if got != want[idx] {
            return Err(other(format!(
                "{name}: read back {} rows, {} bytes, {} bodies, digest {:032x}; the copy took {} rows, {} bytes, {} bodies, digest {:032x}",
                got.rows, got.bytes, got.ptrs, got.digest, want[idx].rows, want[idx].bytes, want[idx].ptrs, want[idx].digest
            )));
        }
        out.rows += got.rows;
        out.bytes += got.bytes;
        out.ptrs += got.ptrs;
        out.body_bytes += got.ptr_bytes;
    }
    note(&Note { phase: "verify", table: "(all)".into(), table_no: tables.len(), tables: tables.len(), frac: 1.0, bytes: run_bytes, rows: run_rows, body_bytes: 0 });
    // The bodies are exactly the files: nothing past the last pointer, nothing missing.
    let files = log.bytes();
    if files != out.body_bytes {
        return Err(other(format!("the body files hold {files} bytes, the rows point at {}", out.body_bytes)));
    }
    // A sample read through each file's own reads (the source's rows, the new file's resolved).
    let mut picks = pick_b;
    picks.extend(pick_o);
    let (rs, rd) = (src.db.begin_ro_txn()?, dst.db.begin_ro_txn()?);
    for (idx, k) in &picks {
        let name = tables[*idx].name.as_str();
        let (ts, td) = (rs.open_table(Some(name))?, rd.open_table(Some(name))?);
        let a: Option<Vec<u8>> = rs.get(&ts, k)?;
        let b: Option<Vec<u8>> = rd.get(&td, k)?;
        let b = match b {
            Some(v) if vlog::TABLES.contains(&name) && vlog::is_ptr(&v) => Some(log.resolve(name, &v)?),
            v => v,
        };
        if a != b || a.is_none() {
            return Err(other(format!("{name}: the row {} reads differently in the new file", hex(k))));
        }
    }
    out.samples = picks.len();
    drop((rs, rd));
    dst.write(|w| {
        let meta = w.txn.open_table(Some(META))?;
        w.txn.put(&meta, VERIFIED, b"1", WriteFlags::UPSERT)?;
        Ok(())
    })?;
    dst.sync()?;
    Ok(out)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The last step before the swap: the new file will be opened at `final_path`; when its bodies are
/// the default folder beside that path, the folder it was built with is forgotten (it is the same
/// one). Records `note` as [`DONE`]. After this the new file opens correctly only at `final_path`.
pub fn finish(dst: &Store, final_path: &std::path::Path, note: &str) -> Result<()> {
    if state_of(dst)? != Some(true) {
        return Err(other("the new file isn't verified"));
    }
    let Some(log) = dst.vlog.as_ref() else { return Err(other("the new file has no body files")) };
    let canon_final = canon_new(final_path);
    let default = vlog::default_dir(&canon_final);
    let same = std::fs::canonicalize(log.dir()).ok() == std::fs::canonicalize(&default).ok() && default.exists();
    dst.write(|w| {
        let meta = w.txn.open_table(Some(META))?;
        if same {
            let _ = w.txn.del(&meta, vlog::DIR_KEY, None)?;
        }
        w.txn.put(&meta, DONE, note.as_bytes(), WriteFlags::UPSERT)?;
        Ok(())
    })?;
    dst.sync()
}

/// Whether `dst` is verified (Some(true)), only copying (Some(false)), or not a copy (None).
fn state_of(dst: &Store) -> Result<Option<bool>> {
    if dst.meta_get(SRC)?.is_none() {
        return Ok(None);
    }
    Ok(Some(dst.meta_get(VERIFIED)?.is_some()))
}

/// The canonical form a path will have once a file exists there (its folder canonicalized).
pub fn canon_new(p: &std::path::Path) -> std::path::PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(d), Some(n)) => std::fs::canonicalize(d).map(|d| d.join(n)).unwrap_or_else(|_| p.to_path_buf()),
        _ => p.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Schema, TableDef};

    static TABLES: &[TableDef] = &[TableDef::plain("core.v1.block_tx"), TableDef::dup("t.v1.dup"), TableDef::plain("t.v1.plain")];
    static SCHEMA: Schema = Schema { name: "chain", version: 1, tables: TABLES, migrations: &[], max_size: 1 << 30 };
    const T: &str = "core.v1.block_tx";

    fn val(i: u32, len: usize) -> Vec<u8> {
        (0..len).map(|j| (i as usize * 131 + j * 7) as u8).collect()
    }

    /// A source with inline bodies (long and short), a dup table, a plain one and an add-on table.
    /// None when ARCADE_FLAT_BODIES makes every new file flat (nothing to move then).
    fn source(p: &std::path::Path) -> Option<Store> {
        let s = Store::open_sync(p, &SCHEMA, false).unwrap();
        if s.vlog().is_some() {
            return None;
        }
        s.add_table(TableDef::dup("ord.v1.x")).unwrap();
        s.write(|w| {
            for i in 0..300u32 {
                let len = if i % 10 == 0 { 33 } else { 64 + (i as usize * 37) % 900 };
                w.put(T, &i.to_be_bytes(), &val(i, len))?;
                w.put("t.v1.dup", &(i / 3).to_be_bytes(), &val(i, 8))?;
                w.put("t.v1.plain", &(i * 7).to_be_bytes(), &val(i, 120))?;
                w.put("ord.v1.x", &(i % 5).to_be_bytes(), &i.to_be_bytes())?;
            }
            Ok(())
        })
        .unwrap();
        Some(s)
    }

    fn all_rows(s: &Store, t: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
        s.read(|r| r.scan_prefix(t, &[])).unwrap()
    }

    fn check_same(a: &Store, b: &Store) {
        for t in [T, "t.v1.dup", "t.v1.plain", "ord.v1.x"] {
            assert_eq!(all_rows(a, t), all_rows(b, t), "{t}");
        }
        assert_eq!(a.addon_defs().unwrap(), b.addon_defs().unwrap());
    }

    #[test]
    fn copy_verify_finish_and_reopen() {
        let d = tempfile::tempdir().unwrap();
        let Some(src) = source(&d.path().join("src.mdbx")) else { return };
        let id = src.identity().unwrap();
        let part = d.path().join("chain.mdbx.flat-part");
        let fin = d.path().join("chain.mdbx");
        let bodies = d.path().join("chain.mdbx.bodies");
        std::fs::create_dir_all(&bodies).unwrap();
        let dst = Store::open_bodies(&part, &SCHEMA, false, Some(Some(std::fs::canonicalize(&bodies).unwrap()))).unwrap();
        let sums = copy(&src, &dst, &id, &mut |_| {}).unwrap();
        let bt = &sums[plan(&src).unwrap().iter().position(|t| t.name == T).unwrap()];
        assert_eq!((bt.rows, bt.ptrs), (300, 270));
        let v = verify(&src, &dst, &id, 100, &mut |_| {}).unwrap();
        assert_eq!((v.ptrs, v.samples), (270, 100));
        check_same(&src, &dst);
        finish(&dst, &fin, "test").unwrap();
        drop(dst);
        std::fs::rename(&part, &fin).unwrap();
        // Opened at its own name it finds its bodies beside it (no folder recorded), and reads the same.
        let s = Store::open(&fin, &SCHEMA).unwrap();
        assert!(s.meta_get(vlog::DIR_KEY).unwrap().is_none());
        assert_eq!(s.vlog().unwrap().dir(), std::fs::canonicalize(&bodies).unwrap());
        check_same(&src, &s);
        assert_eq!(state(&s, &id).unwrap(), State::Done);
        // Written to after the move, it stays flat.
        s.write(|w| w.put(T, &999u32.to_be_bytes(), &val(999, 500))).unwrap();
        assert_eq!(s.read(|r| r.get(T, &999u32.to_be_bytes())).unwrap().unwrap(), val(999, 500));
        assert!(s.vlog().unwrap().bytes() > v.body_bytes);
    }

    #[test]
    fn a_stopped_copy_goes_on_and_a_changed_source_is_stale() {
        let d = tempfile::tempdir().unwrap();
        let Some(src) = source(&d.path().join("src.mdbx")) else { return };
        let id = src.identity().unwrap();
        let part = d.path().join("p.mdbx");
        let other_dir = tempfile::tempdir().unwrap();
        let bodies = other_dir.path().join("pep");
        std::fs::create_dir_all(&bodies).unwrap();
        // Stopped three times part way (each after a few commits), reopened each time.
        for n in [3u64, 5, 9] {
            let dst = Store::open_bodies(&part, &SCHEMA, false, Some(Some(bodies.clone()))).unwrap();
            STOP_AFTER.with(|c| c.set(n));
            assert!(copy(&src, &dst, &id, &mut |_| {}).is_err());
            assert_eq!(state(&dst, &id).unwrap(), State::Copying);
        }
        STOP_AFTER.with(|c| c.set(0));
        let dst = Store::open_bodies(&part, &SCHEMA, false, Some(Some(bodies.clone()))).unwrap();
        copy(&src, &dst, &id, &mut |_| {}).unwrap();
        verify(&src, &dst, &id, 50, &mut |_| {}).unwrap();
        check_same(&src, &dst);
        // Bodies in another folder: kept recorded by finish (not the default beside the final name).
        finish(&dst, &d.path().join("chain.mdbx"), "test").unwrap();
        assert!(dst.meta_get(vlog::DIR_KEY).unwrap().is_some());
        drop(dst);
        let (st, recorded) = probe(&part, &SCHEMA, &id).unwrap();
        assert_eq!((st, recorded), (State::Done, Some(Some(bodies.clone()))));
        // The source written to since: the copy is stale.
        src.write(|w| w.put("t.v1.plain", b"new", b"row")).unwrap();
        let id2 = src.identity().unwrap();
        assert_ne!(id, id2);
        let ro = Store::open_readonly(&part, &SCHEMA).unwrap();
        assert_eq!(state(&ro, &id2).unwrap(), State::Stale);
    }

    #[test]
    fn verify_finds_a_damaged_body_and_a_missing_row() {
        let d = tempfile::tempdir().unwrap();
        let Some(src) = source(&d.path().join("src.mdbx")) else { return };
        let id = src.identity().unwrap();
        let bodies = d.path().join("b");
        std::fs::create_dir_all(&bodies).unwrap();
        let bodies = std::fs::canonicalize(&bodies).unwrap();
        let mk = |n: &str| {
            let p = d.path().join(n);
            let b = bodies.join(n);
            std::fs::create_dir_all(&b).unwrap();
            let dst = Store::open_bodies(&p, &SCHEMA, false, Some(Some(b))).unwrap();
            copy(&src, &dst, &id, &mut |_| {}).unwrap();
            dst
        };
        // One byte of one body changed.
        let a = mk("a.mdbx");
        let f = a.vlog().unwrap().dir().join("00000001.dat");
        let mut bytes = std::fs::read(&f).unwrap();
        bytes[100] ^= 1;
        std::fs::write(&f, bytes).unwrap();
        assert!(verify(&src, &a, &id, 10, &mut |_| {}).is_err());
        assert_eq!(state(&a, &id).unwrap(), State::Copied);
        // One row gone.
        let b = mk("b.mdbx");
        b.write(|w| w.del("t.v1.plain", &(7u32 * 7).to_be_bytes()).map(|_| ())).unwrap();
        assert!(verify(&src, &b, &id, 10, &mut |_| {}).is_err());
        // One row changed (same count).
        let c = mk("c.mdbx");
        c.write(|w| w.put("t.v1.plain", &(7u32 * 7).to_be_bytes(), &val(8, 120))).unwrap();
        assert!(verify(&src, &c, &id, 10, &mut |_| {}).is_err());
        assert!(finish(&c, &d.path().join("chain.mdbx"), "x").is_err());
    }
}
