//! Journal files (docs/INDEXFILES.md §11): the settled index journal records (crate::journal)
//! kept outside chain.mdbx, one file per index family and range of 10,000 heights, each record
//! the same bytes as its `core.v1.journal` row, compressed with zstd.
//!
//! Where: `<chain's own folder>/journals/f<family>/<first height in the file, 10 digits>.jrn`. A range's
//! records go to its first file, and to a new one (named by the height that starts it) each time the
//! last fills past [`CHUNK`]: a range of giant ord moves is many files of about a GiB, not one of tens
//! of GiB, and the files whose heights are all sealed into the open segment go as soon as they are
//! ([`remove_sealed`]), not when the range's segment closes. A height's record is in the file with the
//! highest first height at or below it in its range.
//!
//! A file is a log that is only added to: the header (8 bytes: `ARCJRN`, 0, version 1), then
//! records, each: height u32 LE, raw length u32 LE, compressed length u32 LE, the first 8 bytes
//! of the raw record's sha256, the zstd bytes (level 3). A height may have more than one record
//! (an append done again after a stop between the file and the table): the last one counts, and
//! they are the same bytes anyway. A record cut short at the file's end (a stop in the middle of
//! an append) is not read, and is cut off by the next append or truncate.
//!
//! Who writes: the ord bulk build (crate::ixbulk), at each save and before its MDBX write, so a
//! record is on disk before the index height that covers it; and
//! [`ChainDb::move_settled_journals`], which moves the rows the walk wrote once they are below
//! what a reorg may undo. The two never write the same file: the move stays below a range start
//! under the index's height, the build writes from that height on.
//! Who reads: [`ChainDb::journal`](crate::db::ChainDb::journal), after the table and before the
//! sealed copy.

use crate::db::{ChainDb, UNDO_DEPTH};
use crate::schema::{k_journal, JOURNAL};
use arcade_chain::hash::sha256;
use arcade_chain::params::ChainParams;
use arcade_store::key::be_u32;
use arcade_store::{Result, StoreError};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Heights per file. Must equal `arcade_arc::params::RANGE` (segments are cut on whole ranges,
/// so a sealed segment covers whole files; this crate does not depend on arcade-arc, arcaded's
/// test `journal_files_are_cut_as_segments_are` holds the two together).
pub const RANGE: u32 = 10_000;
/// The folder, in the chain's own one (it goes when the chain is removed, and moves with it).
pub const DIR: &str = "journals";

const MAGIC: &[u8; 8] = b"ARCJRN\x00\x01";
const HEAD: u64 = MAGIC.len() as u64;
/// A record's fixed part: height, raw length, compressed length, 8 bytes of sha256.
const REC: u64 = 20;
const LEVEL: i32 = 3;
/// The longest record the format holds (its lengths are u32). One block's rows can pass 1 GiB: Dogecoin's
/// block 5,823,131 moved several coins each carrying millions of inscriptions, and its ord record is 1.32 GB
/// (before ord packs, docs/ORDPACKS.md, which a chain's ord index uses only from its scheduled height).
const MAX_RAW: u32 = u32::MAX;
/// A range's last file takes no more records past this size: the next height starts a new file
/// (`ARCADE_JOURNAL_CHUNK_MB` sets it; 1 GiB by default).
pub const CHUNK: u64 = 1 << 30;
/// Files whose record offsets are kept in memory (80 KB each).
const CACHED: usize = 64;
/// The raw bytes one move takes from the table at most, whatever the rows asked for.
const MOVE_BYTES: usize = 16 << 20;

/// Whether journals go to files (`ARCADE_JOURNAL_FILES`, default on; `0`, `off`, `no`, `false`:
/// every record stays a table row, as before). Files already written are read either way.
pub fn on() -> bool {
    !std::env::var("ARCADE_JOURNAL_FILES").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "no" | "false"))
}

/// The size a range's last file grows to before the next height starts a new one.
pub fn chunk_bytes() -> u64 {
    std::env::var("ARCADE_JOURNAL_CHUNK_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|mb| *mb > 0).map(|mb| mb << 20).unwrap_or(CHUNK)
}

fn io(path: &Path, e: impl std::fmt::Display) -> StoreError {
    StoreError::Other(format!("journal file {}: {e}", path.display()))
}

/// The first height of the range `height` is in.
pub fn range_first(height: u32) -> u32 {
    height / RANGE * RANGE
}

/// The height below which an index's journal rows are settled: under `at` (the lower of the
/// chain's tip and the index's height) by more than a reorg may undo, down to a range start.
pub fn settled_below(at: u32) -> u32 {
    range_first(at.saturating_sub(UNDO_DEPTH))
}

fn family_dir(dir: &Path, family: u8) -> PathBuf {
    dir.join(format!("f{family}"))
}

/// The file whose first height is `first` (a range's first file starts at the range's start).
pub fn path_of(dir: &Path, family: u8, first: u32) -> PathBuf {
    family_dir(dir, family).join(format!("{first:010}.jrn"))
}

/// A family's files, with the first height of each.
fn files_of(dir: &Path, family: u8) -> Result<Vec<(u32, PathBuf)>> {
    let fdir = family_dir(dir, family);
    let rd = match std::fs::read_dir(&fdir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(&fdir, e)),
    };
    let mut v = Vec::new();
    for e in rd {
        let p = e.map_err(|e| io(&fdir, e))?.path();
        let first = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".jrn")).filter(|n| n.len() == 10).and_then(|n| n.parse::<u32>().ok());
        if let Some(first) = first {
            v.push((first, p));
        }
    }
    v.sort_unstable();
    Ok(v)
}

/// The file holding `height`'s record, if any: the one with the highest first height at or below it in its range.
fn chunk_for(dir: &Path, family: u8, height: u32) -> Result<Option<(u32, PathBuf)>> {
    let r = range_first(height);
    Ok(files_of(dir, family)?.into_iter().filter(|(f, _)| range_first(*f) == r && *f <= height).next_back())
}

#[derive(Clone, Copy)]
struct Rec {
    height: u32,
    /// Where the record starts in the file (its fixed part).
    off: u64,
    raw: u32,
    comp: u32,
}

impl Rec {
    fn end(&self) -> u64 {
        self.off + REC + self.comp as u64
    }
}

fn rec_at(path: &Path, f: &mut File, off: u64) -> Result<[u8; REC as usize]> {
    let mut b = [0u8; REC as usize];
    f.seek(SeekFrom::Start(off)).map_err(|e| io(path, e))?;
    f.read_exact(&mut b).map_err(|e| io(path, e))?;
    Ok(b)
}

/// The whole records of a file of `len` bytes from offset `from` (a record's start, or 0 for
/// the file's start) on, and where the last of them ends. What follows that end is a record cut
/// short (or bytes that never reached the disk before a power cut, read back as zeros): not
/// read. Anything else that is no record is an error.
fn scan(path: &Path, f: &mut File, first: u32, from: u64, len: u64) -> Result<(Vec<Rec>, u64)> {
    let mut recs = Vec::new();
    let mut at = from;
    if at == 0 {
        if len < HEAD {
            return Ok((recs, 0));
        }
        let mut m = [0u8; HEAD as usize];
        f.seek(SeekFrom::Start(0)).map_err(|e| io(path, e))?;
        f.read_exact(&mut m).map_err(|e| io(path, e))?;
        if m != *MAGIC {
            return Err(io(path, "not a journal file of this version"));
        }
        at = HEAD;
    }
    while at + REC <= len {
        let b = rec_at(path, f, at)?;
        let le = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let r = Rec { height: le(0), off: at, raw: le(4), comp: le(8) };
        if r.comp == 0 || r.height < first || range_first(r.height) != range_first(first) {
            if b.iter().all(|x| *x == 0) {
                break;
            }
            return Err(io(path, format!("no record at byte {at}")));
        }
        if r.end() > len {
            break;
        }
        at = r.end();
        recs.push(r);
    }
    Ok((recs, at))
}

/// Where each height's record (the last written) starts in a file.
struct Index {
    /// The file's length when it was read.
    len: u64,
    /// Where its last whole record ends.
    end: u64,
    /// By height less the file's first: the record's offset, 0 for none.
    at: Vec<u64>,
    /// The highest height with a record here.
    max: Option<u32>,
}

static CACHE: Mutex<Option<HashMap<PathBuf, Arc<Index>>>> = Mutex::new(None);

fn forget(path: &Path) {
    if let Some(m) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.remove(path);
    }
}

/// The file's index (None: no such file), read once and again from where it ended when the
/// file has grown; whoever shortens or rewrites a file forgets its index.
fn index(path: &Path, first: u32) -> Result<Option<Arc<Index>>> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            forget(path);
            return Ok(None);
        }
        Err(e) => return Err(io(path, e)),
    };
    let len = f.metadata().map_err(|e| io(path, e))?.len();
    let had = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(path).cloned());
    let (mut at, from) = match had {
        Some(i) if i.len == len => return Ok(Some(i)),
        Some(i) if i.len < len && i.end >= HEAD => (i.at.clone(), i.end),
        _ => (vec![0u64; RANGE as usize], 0),
    };
    let (recs, end) = scan(path, &mut f, first, from, len)?;
    for r in recs {
        at[(r.height - first) as usize] = r.off;
    }
    let max = at.iter().rposition(|o| *o != 0).map(|i| first + i as u32);
    let i = Arc::new(Index { len, end, at, max });
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() >= CACHED && !m.contains_key(path) {
        m.clear();
    }
    m.insert(path.to_path_buf(), i.clone());
    Ok(Some(i))
}

/// The record of `height` in a family's files under `dir`: its raw bytes, checked against its
/// hash. None when no file holds one. A record that does not check is an error, never None.
pub fn get(dir: &Path, family: u8, height: u32) -> Result<Option<Vec<u8>>> {
    let Some((first, path)) = chunk_for(dir, family, height)? else { return Ok(None) };
    let Some(ix) = index(&path, first)? else { return Ok(None) };
    let off = ix.at[(height - first) as usize];
    if off == 0 {
        return Ok(None);
    }
    let mut f = match File::open(&path) {
        Ok(f) => f,
        // Removed since its index was read (remove_sealed: sealed into the open segment just now): the sealed
        // reader answers for it.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            forget(&path);
            return Ok(None);
        }
        Err(e) => return Err(io(&path, e)),
    };
    let b = rec_at(&path, &mut f, off)?;
    let le = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    if le(0) != height || le(8) == 0 {
        return Err(io(&path, format!("the record at byte {off} is not block {height}'s")));
    }
    // The header's two lengths are believed only as far as the file bears them out, before any memory is asked for
    // on their word. Since records may be up to 4 GiB (Dogecoin block 5,823,131's is 1.32 GB), a damaged header
    // could otherwise ask for a 4 GiB buffer twice over (second review of #91). The packed bytes must be in the file;
    // the unpacked length must be the one the packed bytes themselves declare (zstd writes it at their start).
    let len = f.metadata().map_err(|e| io(&path, e))?.len();
    if off + REC + le(8) as u64 > len {
        return Err(io(&path, format!("block {height}'s record at byte {off} says it is {} bytes packed, past the file's end: the file is damaged", le(8))));
    }
    let mut z = vec![0u8; le(8) as usize];
    f.read_exact(&mut z).map_err(|e| io(&path, e))?;
    if zstd::zstd_safe::get_frame_content_size(&z).ok().flatten() != Some(le(4) as u64) {
        return Err(io(&path, format!("block {height}'s record at byte {off} says it unpacks to {} bytes and its packed bytes say otherwise: the file is damaged", le(4))));
    }
    let raw = zstd::bulk::decompress(&z, le(4) as usize).map_err(|e| io(&path, format!("block {height}'s record does not unpack: {e}")))?;
    if raw.len() != le(4) as usize || sha256(&raw)[..8] != b[12..20] {
        return Err(io(&path, format!("block {height}'s record fails its hash")));
    }
    Ok(Some(raw))
}

fn sync_dir(dir: &Path) {
    // A new or renamed file's name reaches the disk with its folder (where a folder can be synced).
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Adds records to a family's files: buffered, on disk once [`sync`](Writer::sync) returns.
pub struct Writer {
    dir: PathBuf,
    /// By (family, file's first height).
    open: HashMap<(u8, u32), (PathBuf, BufWriter<File>)>,
    /// By (family, range): the file this writer last added to in the range, its size and highest height.
    last: HashMap<(u8, u32), (u32, u64, Option<u32>)>,
    chunk: u64,
    /// Raw and written (compressed, with the fixed parts) bytes since the writer was made.
    pub raw_bytes: u64,
    pub file_bytes: u64,
}

impl Writer {
    pub fn new(dir: &Path) -> Writer {
        Self::with_chunk(dir, chunk_bytes())
    }

    /// A writer whose ranges start a new file past `chunk` bytes.
    pub fn with_chunk(dir: &Path, chunk: u64) -> Writer {
        Writer { dir: dir.to_path_buf(), open: HashMap::new(), last: HashMap::new(), chunk: chunk.max(1), raw_bytes: 0, file_bytes: 0 }
    }

    /// The file `height`'s record goes in: the one holding the heights around it, or a new one starting at it when
    /// that is the range's last file, full, and `height` is past every height in it.
    fn chunk_of(&self, family: u8, height: u32) -> Result<(u32, u64, Option<u32>)> {
        let r = range_first(height);
        if let Some(&(f, size, max)) = self.last.get(&(family, r)).filter(|l| l.0 <= height) {
            if size >= self.chunk && max.is_some_and(|m| height > m) {
                return Ok((height, 0, None));
            }
            return Ok((f, size, max));
        }
        let files: Vec<u32> = files_of(&self.dir, family)?.into_iter().map(|(f, _)| f).filter(|f| range_first(*f) == r).collect();
        let Some(&f) = files.iter().rev().find(|f| **f <= height) else {
            return Ok((if files.is_empty() { r } else { height }, 0, None));
        };
        // Heights only go on past what is written: one below a later file of its range means a reorg or rebuild whose
        // cut (truncate_from, which drops the later files) didn't come first, and its record would land in a file
        // the reads past it don't look in for long.
        debug_assert!(files.last() == Some(&f), "journal family {family}: height {height} written below the later file {:?} without a cut", files.last());
        let (size, max) = index(&path_of(&self.dir, family, f), f)?.map(|i| (i.end, i.max)).unwrap_or((0, None));
        if files.last() == Some(&f) && size >= self.chunk && max.is_some_and(|m| height > m) {
            return Ok((height, 0, None));
        }
        Ok((f, size, max))
    }

    /// The range's file, open to add to: made with its header when new, and cut back to its
    /// last whole record when a stop left one cut short.
    fn file(dir: &Path, family: u8, first: u32) -> Result<(PathBuf, BufWriter<File>)> {
        let path = path_of(dir, family, first);
        let fdir = family_dir(dir, family);
        let end = index(&path, first)?.map(|i| (i.end, i.len));
        match end {
            Some((end, len)) if end >= HEAD => {
                if end < len {
                    let f = OpenOptions::new().write(true).open(&path).map_err(|e| io(&path, e))?;
                    f.set_len(end).map_err(|e| io(&path, e))?;
                    forget(&path);
                }
            }
            _ => {
                std::fs::create_dir_all(&fdir).map_err(|e| io(&fdir, e))?;
                let mut f = File::create(&path).map_err(|e| io(&path, e))?;
                f.write_all(MAGIC).map_err(|e| io(&path, e))?;
                forget(&path);
                sync_dir(&fdir);
            }
        }
        let f = OpenOptions::new().append(true).open(&path).map_err(|e| io(&path, e))?;
        Ok((path, BufWriter::with_capacity(1 << 20, f)))
    }

    /// Add block `height`'s record (`raw`: the journal row's bytes).
    pub fn add(&mut self, family: u8, height: u32, raw: &[u8]) -> Result<()> {
        if raw.len() as u64 > MAX_RAW as u64 {
            return Err(StoreError::Other(format!("block {height}'s journal record is {} bytes: too long for a journal file", raw.len())));
        }
        let (first, size, max) = self.chunk_of(family, height)?;
        if !self.open.contains_key(&(family, first)) {
            let f = Self::file(&self.dir, family, first)?;
            self.open.insert((family, first), f);
        }
        let (path, w) = self.open.get_mut(&(family, first)).unwrap();
        let z = zstd::bulk::compress(raw, LEVEL).map_err(|e| io(path, format!("zstd: {e}")))?;
        if z.len() as u64 > u32::MAX as u64 {
            return Err(StoreError::Other(format!("block {height}'s journal record packs to {} bytes: too long for a journal file", z.len())));
        }
        let mut head = [0u8; REC as usize];
        head[0..4].copy_from_slice(&height.to_le_bytes());
        head[4..8].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        head[8..12].copy_from_slice(&(z.len() as u32).to_le_bytes());
        head[12..20].copy_from_slice(&sha256(raw)[..8]);
        w.write_all(&head).and_then(|_| w.write_all(&z)).map_err(|e| io(path, e))?;
        let size = size.max(HEAD) + REC + z.len() as u64;
        self.last.insert((family, range_first(height)), (first, size, Some(max.map_or(height, |m| m.max(height)))));
        self.raw_bytes += raw.len() as u64;
        self.file_bytes += REC + z.len() as u64;
        Ok(())
    }

    /// Everything added so far is on disk when this returns (each file written out and synced).
    pub fn sync(&mut self) -> Result<()> {
        for (_, (path, w)) in self.open.drain() {
            let f = w.into_inner().map_err(|e| io(&path, e.into_error()))?;
            f.sync_all().map_err(|e| io(&path, e))?;
        }
        Ok(())
    }
}

/// Add these records (height, raw bytes) to a family's files, on disk when this returns.
/// Returns the bytes written.
pub fn append<'a>(dir: &Path, family: u8, records: impl Iterator<Item = (u32, &'a [u8])>) -> Result<u64> {
    let mut w = Writer::new(dir);
    for (h, raw) in records {
        w.add(family, h, raw)?;
    }
    w.sync()?;
    Ok(w.file_bytes)
}

/// Drop every record of a height above `height` from a family's files. Returns records dropped
/// (a file that starts above it counts as one).
pub fn truncate_after(dir: &Path, family: u8, height: u32) -> Result<u64> {
    match height.checked_add(1) {
        Some(from) => truncate_from(dir, family, from),
        None => Ok(0),
    }
}

/// Drop every record of height `from` or above from a family's files: the files that start
/// there or later go; the one `from` is in is cut at its end when the records to drop are the
/// last ones, else written again without them (beside it, then renamed over it).
pub fn truncate_from(dir: &Path, family: u8, from: u32) -> Result<u64> {
    let mut dropped = 0u64;
    let fdir = family_dir(dir, family);
    for (first, path) in files_of(dir, family)? {
        if first >= from {
            std::fs::remove_file(&path).map_err(|e| io(&path, e))?;
            forget(&path);
            dropped += 1;
            continue;
        }
        if range_first(first) as u64 + RANGE as u64 <= from as u64 {
            continue;
        }
        let mut f = OpenOptions::new().read(true).write(true).open(&path).map_err(|e| io(&path, e))?;
        let len = f.metadata().map_err(|e| io(&path, e))?.len();
        let (recs, end) = scan(&path, &mut f, first, 0, len)?;
        let Some(cut) = recs.iter().filter(|r| r.height >= from).map(|r| r.off).min() else {
            // Nothing to drop, but for a record cut short at the end.
            if end < len && end >= HEAD {
                f.set_len(end).and_then(|_| f.sync_all()).map_err(|e| io(&path, e))?;
                forget(&path);
            }
            continue;
        };
        dropped += recs.iter().filter(|r| r.height >= from).count() as u64;
        if recs.iter().all(|r| r.off < cut || r.height >= from) {
            f.set_len(cut).and_then(|_| f.sync_all()).map_err(|e| io(&path, e))?;
        } else {
            let tmp = path.with_extension("tmp");
            let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp).map_err(|e| io(&tmp, e))?);
            w.write_all(MAGIC).map_err(|e| io(&tmp, e))?;
            let mut buf = Vec::new();
            for r in recs.iter().filter(|r| r.height < from) {
                buf.resize((r.end() - r.off) as usize, 0);
                f.seek(SeekFrom::Start(r.off)).and_then(|_| f.read_exact(&mut buf)).map_err(|e| io(&path, e))?;
                w.write_all(&buf).map_err(|e| io(&tmp, e))?;
            }
            let t = w.into_inner().map_err(|e| io(&tmp, e.into_error()))?;
            t.sync_all().map_err(|e| io(&tmp, e))?;
            drop((t, f));
            std::fs::rename(&tmp, &path).map_err(|e| io(&path, e))?;
            sync_dir(&fdir);
        }
        forget(&path);
    }
    Ok(dropped)
}

/// Delete a family's files whose whole range lies in `first..=last`. Returns the bytes freed.
pub fn remove_ranges(dir: &Path, family: u8, first: u32, last: u32) -> Result<u64> {
    let mut freed = 0u64;
    for (f, path) in files_of(dir, family)? {
        if f >= first && range_first(f) as u64 + RANGE as u64 - 1 <= last as u64 {
            let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            std::fs::remove_file(&path).map_err(|e| io(&path, e))?;
            forget(&path);
            freed += len;
        }
    }
    Ok(freed)
}

/// Delete a family's files from height `from` on whose heights all lie at or below `through`: sealed into the open
/// segment (which answers for them from then on), they need no plain copy. A file's heights run to the height before
/// the next file of its range, or to the range's end for its last file, so the file still being added to stays.
/// Returns the bytes freed.
pub fn remove_sealed(dir: &Path, family: u8, from: u32, through: u32) -> Result<u64> {
    let files = files_of(dir, family)?;
    let mut freed = 0u64;
    for (i, (f, path)) in files.iter().enumerate() {
        if *f < from {
            continue;
        }
        let r = range_first(*f);
        let end = files.get(i + 1).filter(|(n, _)| range_first(*n) == r).map_or(r as u64 + RANGE as u64 - 1, |(n, _)| *n as u64 - 1);
        if end <= through as u64 {
            let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            std::fs::remove_file(path).map_err(|e| io(path, e))?;
            forget(path);
            freed += len;
        }
    }
    Ok(freed)
}

/// The size of each family's journal files under `dir`, in bytes (families with files only): what
/// waits to be sealed per family (the seal flow's limits).
pub fn family_bytes(dir: &Path) -> Vec<(u8, u64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(u8, u64)> = rd
        .flatten()
        .filter_map(|e| {
            let fam = e.file_name().to_str()?.strip_prefix('f')?.parse::<u8>().ok()?;
            let size: u64 = std::fs::read_dir(e.path())
                .ok()?
                .flatten()
                .filter(|f| f.path().extension().is_some_and(|x| x == "jrn"))
                .filter_map(|f| f.metadata().ok())
                .map(|m| m.len())
                .sum();
            Some((fam, size))
        })
        .collect();
    v.sort_unstable();
    v
}

/// The size of every journal file under `dir` (all families), in bytes.
pub fn bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .filter_map(|e| std::fs::read_dir(e.path()).ok())
        .flat_map(|d| d.flatten())
        .filter(|e| e.path().extension().is_some_and(|x| x == "jrn"))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

impl ChainDb {
    /// Where chain `c`'s journal files are.
    pub fn journal_dir(&self, c: u16) -> PathBuf {
        self.own_dir(c).join(DIR)
    }

    /// The size of chain `c`'s journal files, in bytes.
    pub fn journal_files_bytes(&self, c: u16) -> u64 {
        bytes(&self.journal_dir(c))
    }

    /// Forget everything journaled of a family on a chain: its rows, its files, and the height its journals ran
    /// from. For an index that starts over under a new name with other rows (dune.v1 to dune.v2, 2026-12-07): the
    /// old index's records would otherwise answer for every height the new one hasn't written yet, and a table
    /// row left from the old one would answer before the new one's file. Call it before the new index reads its
    /// first block. Not for a family that still has a sealed segment here (the sealed copy would answer).
    /// Returns the rows deleted.
    pub fn forget_journals(&self, c: u16, family: u8) -> Result<u64> {
        let prefix = &k_journal(c, family, 0)[..3];
        let store = self.wstore(c)?;
        let mut rows = 0u64;
        loop {
            // Keys only, a few thousand a write: a record may be megabytes.
            let n = store.write(|w| {
                let mut keys: Vec<Vec<u8>> = Vec::new();
                w.for_each_key(JOURNAL, prefix, |k, _| {
                    keys.push(k.to_vec());
                    Ok(keys.len() < 5_000)
                })?;
                for k in &keys {
                    w.del(JOURNAL, k)?;
                }
                if keys.is_empty() {
                    w.del(crate::schema::STATE, &crate::journal::from_key(c, family))?;
                }
                Ok(keys.len() as u64)
            })?;
            if n == 0 {
                break;
            }
            rows += n;
        }
        remove_ranges(&self.journal_dir(c), family, 0, u32::MAX)?;
        Ok(rows)
    }

    /// Move a family's settled journal rows from the table to its files: the rows of heights
    /// under `below`, in height order, at most `max_rows` (and 16 MB) a call. They are added to
    /// the files and synced first, then exactly those rows are deleted in one write. A stop in
    /// between leaves both copies: the table answers first, and the next move adds the record
    /// again, which changes nothing. `below` must be under what a reorg may undo
    /// ([`settled_below`]). Returns (rows moved, their bytes).
    pub fn move_settled_journals(&self, c: u16, family: u8, below: u32, max_rows: u64) -> Result<(u64, u64)> {
        let prefix = &k_journal(c, family, 0)[..3];
        let mut rows: Vec<(u32, Vec<u8>)> = Vec::new();
        // The heights whose record is kept in parts, with what their row says of them.
        let mut in_parts: HashMap<u32, Vec<u8>> = HashMap::new();
        let mut size = 0usize;
        self.store(c).read(|r| {
            r.for_each_prefix(JOURNAL, prefix, |k, v| {
                if k.len() != 7 {
                    return Ok(true);
                }
                let h = be_u32(k, 3);
                if h >= below || rows.len() as u64 >= max_rows || size >= MOVE_BYTES {
                    return Ok(false);
                }
                let rec = if crate::journal::is_in_parts(v) {
                    in_parts.insert(h, v.to_vec());
                    crate::journal::read(r, k)?.unwrap_or_default()
                } else {
                    v.to_vec()
                };
                size += rec.len();
                rows.push((h, rec));
                Ok(true)
            })
        })?;
        if rows.is_empty() {
            return Ok((0, 0));
        }
        append(&self.journal_dir(c), family, rows.iter().map(|(h, v)| (*h, v.as_slice())))?;
        self.wstore(c)?.write(|w| {
            let (mut n, mut b) = (0u64, 0u64);
            for (h, v) in &rows {
                let k = k_journal(c, family, *h);
                if w.get(JOURNAL, &k)?.as_ref() == Some(in_parts.get(h).unwrap_or(v)) {
                    crate::journal::forget(w, &k)?;
                    n += 1;
                    b += v.len() as u64;
                }
            }
            Ok((n, b))
        })
    }

    /// [`move_settled_journals`](Self::move_settled_journals) for every index on the chain
    /// that journals, each up to where its rows are settled; at most `max_rows` in all. An
    /// index being built in bulk is left alone (the build writes its files itself). Nothing
    /// when `ARCADE_JOURNAL_FILES` is off.
    pub fn move_settled_journals_all(&self, params: &ChainParams, max_rows: u64) -> Result<(u64, u64)> {
        let c = params.chain_no;
        if !on() || self.readonly {
            return Ok((0, 0));
        }
        let Some(tip) = self.tip(c)? else { return Ok((0, 0)) };
        let ixs: Vec<_> = self.indexers.read().unwrap().iter().filter(|(cc, _)| *cc == c).map(|(_, i)| i.clone()).collect();
        let (mut rows, mut size) = (0u64, 0u64);
        for ix in ixs {
            if self.index_init_active(c, ix.name()) {
                continue;
            }
            let Some(at) = self.indexed_to(c, ix.name())? else { continue };
            let below = settled_below(at.min(tip.height));
            for (family, _) in ix.journals() {
                if rows >= max_rows || below == 0 {
                    break;
                }
                let (n, b) = self.move_settled_journals(c, family, below, max_rows - rows)?;
                rows += n;
                size += b;
            }
        }
        Ok((rows, size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(h: u32) -> Vec<u8> {
        let mut v = h.to_le_bytes().repeat(1 + (h % 50) as usize);
        v.extend_from_slice(b"journal");
        v
    }

    /// A range fills file after file past the chunk size; each height reads back from its file, the sealed files go
    /// and the one still added to stays, and a cut and a write again land in the right file.
    #[test]
    fn a_range_splits_into_files_and_sealed_ones_go() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DIR);
        let rec = |h: u32| (h.to_le_bytes().repeat(64), h);
        let mut w = Writer::with_chunk(&dir, 600);
        for h in 10_000..10_040u32 {
            w.add(1, h, &rec(h).0).unwrap();
        }
        w.sync().unwrap();
        let files: Vec<u32> = files_of(&dir, 1).unwrap().into_iter().map(|(f, _)| f).collect();
        assert!(files.len() >= 3 && files[0] == 10_000, "{files:?}");
        for h in 10_000..10_040u32 {
            assert_eq!(get(&dir, 1, h).unwrap(), Some(rec(h).0), "height {h}");
        }
        // Sealed through 10_025: the files wholly at or below it go, the rest stay and read.
        let freed = remove_sealed(&dir, 1, 10_000, 10_025).unwrap();
        assert!(freed > 0);
        let left: Vec<u32> = files_of(&dir, 1).unwrap().into_iter().map(|(f, _)| f).collect();
        assert!(left.first().is_some_and(|f| *f <= 10_026) && left.len() < files.len(), "{left:?}");
        let kept_from = left[0];
        for h in 10_000..kept_from {
            assert_eq!(get(&dir, 1, h).unwrap(), None, "height {h} went with its file");
        }
        for h in kept_from..10_040 {
            assert_eq!(get(&dir, 1, h).unwrap(), Some(rec(h).0), "height {h}");
        }
        // The last file is never taken while the range is open, however far the seal reaches into it.
        remove_sealed(&dir, 1, 10_000, 10_039).unwrap();
        assert!(get(&dir, 1, 10_039).unwrap().is_some());
        // A cut after a stop, then the heights written again.
        let last = *files_of(&dir, 1).unwrap().last().map(|(f, _)| f).unwrap();
        truncate_from(&dir, 1, last + 1).unwrap();
        assert_eq!(get(&dir, 1, last + 1).unwrap(), None);
        let mut w = Writer::with_chunk(&dir, 600);
        for h in last + 1..10_045 {
            w.add(1, h, &rec(h).0).unwrap();
        }
        w.sync().unwrap();
        for h in last..10_045 {
            assert_eq!(get(&dir, 1, h).unwrap(), Some(rec(h).0), "height {h}");
        }
        // A range's close takes every file of it.
        remove_ranges(&dir, 1, 10_000, 19_999).unwrap();
        assert!(files_of(&dir, 1).unwrap().is_empty());
    }

    /// A record past 1 GiB (block 5823131's is 1.3 GB) goes in and comes back whole.
    #[test]
    fn a_record_past_a_gib_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DIR);
        let mut big = vec![0u8; (1usize << 30) + 4096];
        for (i, b) in big.iter_mut().enumerate().step_by(4093) {
            *b = (i % 251) as u8;
        }
        append(&dir, 1, [(5_823_131u32, big.as_slice())].into_iter()).unwrap();
        assert!(get(&dir, 1, 5_823_131).unwrap().is_some_and(|v| v == big));
        assert_eq!(get(&dir, 1, 5_823_130).unwrap(), None);
    }

    #[test]
    fn records_round_trip_through_the_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DIR);
        assert_eq!(get(&dir, 1, 5).unwrap(), None, "no file yet");
        assert_eq!(bytes(&dir), 0);
        // Three ranges, out of order across them, and a second family beside.
        let hs: Vec<u32> = (9_990..10_010).chain(25_000..25_003).collect();
        let recs: Vec<(u32, Vec<u8>)> = hs.iter().map(|h| (*h, rec(*h))).collect();
        assert!(append(&dir, 1, recs.iter().map(|(h, v)| (*h, v.as_slice()))).unwrap() > 0);
        append(&dir, 5, [(9_999u32, &b"names"[..])].into_iter()).unwrap();
        for h in &hs {
            assert_eq!(get(&dir, 1, *h).unwrap(), Some(rec(*h)), "height {h}");
        }
        assert_eq!(get(&dir, 1, 9_989).unwrap(), None);
        assert_eq!(get(&dir, 1, 30_000).unwrap(), None);
        assert_eq!(get(&dir, 5, 9_999).unwrap(), Some(b"names".to_vec()));
        assert_eq!(get(&dir, 5, 9_998).unwrap(), None);
        assert!(path_of(&dir, 1, 0).is_file() && path_of(&dir, 1, 10_000).is_file() && path_of(&dir, 1, 20_000).is_file());
        assert_eq!(bytes(&dir), [0, 10_000, 20_000].iter().map(|f| std::fs::metadata(path_of(&dir, 1, *f)).unwrap().len()).sum::<u64>() + std::fs::metadata(path_of(&dir, 5, 0)).unwrap().len());

        // A height written again: the last record counts (and the empty record is a record).
        append(&dir, 1, [(9_995u32, &b"again"[..]), (9_996, &crate::journal::EMPTY[..])].into_iter()).unwrap();
        assert_eq!(get(&dir, 1, 9_995).unwrap(), Some(b"again".to_vec()));
        assert_eq!(get(&dir, 1, 9_996).unwrap(), Some(crate::journal::EMPTY.to_vec()));
        assert_eq!(get(&dir, 1, 9_994).unwrap(), Some(rec(9_994)));

        // A record cut short at the end is not read, and the next append cuts it off.
        let p = path_of(&dir, 1, 20_000);
        let whole = std::fs::metadata(&p).unwrap().len();
        append(&dir, 1, [(25_003u32, rec(25_003).as_slice())].into_iter()).unwrap();
        let with = std::fs::metadata(&p).unwrap().len();
        for cut in [with - 1, whole + REC, whole + 7] {
            OpenOptions::new().write(true).open(&p).unwrap().set_len(cut).unwrap();
            assert_eq!(get(&dir, 1, 25_003).unwrap(), None, "cut at {cut}");
            assert_eq!(get(&dir, 1, 25_002).unwrap(), Some(rec(25_002)));
        }
        append(&dir, 1, [(25_004u32, rec(25_004).as_slice())].into_iter()).unwrap();
        assert_eq!(get(&dir, 1, 25_003).unwrap(), None);
        assert_eq!(get(&dir, 1, 25_004).unwrap(), Some(rec(25_004)));
        assert_eq!(get(&dir, 1, 25_002).unwrap(), Some(rec(25_002)));
        // Zeros where a record should start (bytes that never reached the disk): the same.
        let len = std::fs::metadata(&p).unwrap().len();
        OpenOptions::new().write(true).open(&p).unwrap().set_len(len + 4096).unwrap();
        assert_eq!(get(&dir, 1, 25_004).unwrap(), Some(rec(25_004)));
        append(&dir, 1, [(25_005u32, rec(25_005).as_slice())].into_iter()).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), len + REC + zstd::bulk::compress(&rec(25_005), LEVEL).unwrap().len() as u64);
        assert_eq!(get(&dir, 1, 25_005).unwrap(), Some(rec(25_005)));

        // A flipped byte in a record is an error, not a missing record.
        let p0 = path_of(&dir, 5, 0);
        let mut b = std::fs::read(&p0).unwrap();
        let last = b.len() - 1;
        b[last] ^= 0x40;
        std::fs::write(&p0, &b).unwrap();
        forget(&p0);
        assert!(get(&dir, 5, 9_999).is_err());
        b[last] ^= 0x40;
        b[HEAD as usize + 12] ^= 1;
        std::fs::write(&p0, &b).unwrap();
        forget(&p0);
        assert!(get(&dir, 5, 9_999).unwrap_err().to_string().contains("fails its hash"));

        // Truncate: the records to drop at a file's end (cut), and in its middle (written again).
        assert!(truncate_after(&dir, 1, 25_001).unwrap() >= 3);
        assert_eq!(get(&dir, 1, 25_002).unwrap(), None);
        assert_eq!(get(&dir, 1, 25_005).unwrap(), None);
        assert_eq!(get(&dir, 1, 25_001).unwrap(), Some(rec(25_001)));
        // 9_995 has a second record after 9_999's: dropping 9_997.. leaves it, by a rewrite.
        truncate_after(&dir, 1, 9_996).unwrap();
        assert!(!path_of(&dir, 1, 10_000).exists() && !path_of(&dir, 1, 20_000).exists());
        assert!(!path_of(&dir, 1, 0).with_extension("tmp").exists());
        assert_eq!(get(&dir, 1, 9_997).unwrap(), None);
        assert_eq!(get(&dir, 1, 9_995).unwrap(), Some(b"again".to_vec()));
        assert_eq!(get(&dir, 1, 9_996).unwrap(), Some(crate::journal::EMPTY.to_vec()));
        assert_eq!(get(&dir, 1, 9_990).unwrap(), Some(rec(9_990)));
        // And it is added to again afterwards.
        append(&dir, 1, [(9_997u32, rec(9_997).as_slice()), (10_000, rec(10_000).as_slice()), (20_000, rec(20_000).as_slice())].into_iter()).unwrap();
        assert_eq!(get(&dir, 1, 9_997).unwrap(), Some(rec(9_997)));
        assert_eq!(get(&dir, 1, 9_995).unwrap(), Some(b"again".to_vec()));

        // Whole ranges go; a range only partly inside stays.
        let sizes = std::fs::metadata(path_of(&dir, 1, 10_000)).unwrap().len();
        assert_eq!(remove_ranges(&dir, 1, 5_000, 25_000).unwrap(), sizes);
        assert!(path_of(&dir, 1, 0).exists() && !path_of(&dir, 1, 10_000).exists() && path_of(&dir, 1, 20_000).exists());
        assert_eq!(get(&dir, 1, 10_000).unwrap(), None);
        assert_eq!(get(&dir, 1, 20_000).unwrap(), Some(rec(20_000)));
        assert!(remove_ranges(&dir, 1, 0, 29_999).unwrap() > 0);
        assert_eq!(bytes(&dir), std::fs::metadata(&p0).unwrap().len());
        // Everything from a height on, a family at a time.
        assert_eq!(truncate_from(&dir, 5, 0).unwrap(), 1);
        assert_eq!(bytes(&dir), 0);
    }

    /// A record whose header gives a wrong unpacked length (here the format's largest, 4 GiB) is refused before a
    /// buffer of that length is asked for: the packed bytes say how long they unpack to.
    #[test]
    fn a_damaged_length_is_an_error_before_memory_is_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DIR);
        append(&dir, 2, (0..3u32).map(|h| (h, &b"abcdefgh"[..]))).unwrap();
        let p = path_of(&dir, 2, 0);
        let whole = std::fs::read(&p).unwrap();
        let second = HEAD as usize + REC as usize + zstd::bulk::compress(b"abcdefgh", LEVEL).unwrap().len();
        for wrong in [u32::MAX, 1 << 30, 9, 7] {
            let mut b = whole.clone();
            b[second + 4..second + 8].copy_from_slice(&wrong.to_le_bytes());
            std::fs::write(&p, &b).unwrap();
            forget(&p);
            assert_eq!(get(&dir, 2, 0).unwrap(), Some(b"abcdefgh".to_vec()));
            let e = get(&dir, 2, 1).unwrap_err().to_string();
            assert!(e.contains(&format!("says it unpacks to {wrong} bytes")) && e.contains("damaged"), "{e}");
            assert_eq!(get(&dir, 2, 2).unwrap(), Some(b"abcdefgh".to_vec()));
        }
        std::fs::write(&p, &whole).unwrap();
        forget(&p);
        assert_eq!(get(&dir, 2, 1).unwrap(), Some(b"abcdefgh".to_vec()));
    }

    #[test]
    fn what_is_no_record_in_the_middle_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DIR);
        append(&dir, 2, (0..5u32).map(|h| (h, &b"abcdefgh"[..]))).unwrap();
        let p = path_of(&dir, 2, 0);
        let mut b = std::fs::read(&p).unwrap();
        // The second record's height, outside the file's range.
        let second = HEAD as usize + REC as usize + zstd::bulk::compress(b"abcdefgh", LEVEL).unwrap().len();
        b[second..second + 4].copy_from_slice(&50_000u32.to_le_bytes());
        std::fs::write(&p, &b).unwrap();
        forget(&p);
        assert!(get(&dir, 2, 0).is_err());
        assert!(get(&dir, 2, 4).is_err());
        assert_eq!(settled_below(25_999), 20_000);
        assert_eq!(settled_below(20_999), 10_000);
        assert_eq!(settled_below(900), 0);
    }
}
