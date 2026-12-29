//! Index init, part 2 (docs/INDEXINIT.md §2.2): a protocol index (ord and its riders) built in
//! bulk from the stored blocks instead of walked block by block.
//!
//! The walk (`ChainDb::backfill_for`) parses every block and looks up the spent output of every
//! input of every transaction before it hands the block to the indexer. Almost none of that is
//! needed: an index like ord only reads the transactions that carry an envelope or spend a coin
//! it has rows for. So:
//!
//! - **extract** (parallel, any order): every stored block is read once and, per transaction,
//!   whether it is a candidate by its own bytes ([`Bulk::candidate`]) and a fingerprint of each
//!   coin it spends go to a **stream** (one file per reader span, blocks in height order, each
//!   block's entries zstd-compressed). For an index that says so ([`Bulk::slim`]) the entry is
//!   the transaction itself, cut down to what the index's code reads (its id, the outpoints it
//!   spends, input 0's script when it is a candidate, its outputs), so the pass never goes back
//!   to the block. When
//!   the address build reads the same blocks for its join (crate::ixinit), the stream is written
//!   by that read (the **tap**): the chain is read once for both.
//! - **the pass** (in height order, one thread): the stream's fingerprints are checked against
//!   the **live set** (the fingerprints of the coins the index has rows for, in memory). Only a
//!   transaction that is a candidate or spends a live coin (or a coin made earlier in the same
//!   block by a transaction that matters) is taken from the stream (or, without slim entries
//!   or with `ARCADE_INDEX_INIT_REREAD=1`, read from its block again), and those go
//!   through the index's own block code ([`Bulk::connect_sparse`], which shares its
//!   per-transaction code with the walk). An index that reads whole blocks with every input's
//!   spent value ([`Bulk::whole_values`], Bitcoin-kind ord) has what matters taken from that
//!   block, read once, and on a file bigger than memory its spent values joined ahead of the
//!   pass (crate::ixvalues) instead of looked up one at a time. Each block's journal records and progress row are
//!   made exactly as the walk makes them, without undo records: the pass ends at the settled
//!   height (tip less UNDO_DEPTH), where the walk carries on.
//! - **the write**: the pass's rows go to memory first (crate::undo::Overlay) and to the store
//!   in key order, in one write transaction, when the memory budget (ARCADE_INIT_INDEX_MB) is
//!   reached, every 15 minutes, on a stop and at the end. The walk commits every few hundred
//!   blocks and so rewrites a database page per row per commit (Pepecoin: ~40 KB written per
//!   inscription); written sorted, a page is written once per write however many rows it gets.
//!
//! A fingerprint is 40 bits and unkeyed. The live set counts rows per fingerprint, so two coins
//! sharing one can only make a transaction be read that then changes nothing (the index's own
//! code still looks its rows up by the full outpoint): never a missed spend, never another row.
//! 40 bits are enough for that: with about 28 million live coins (Dogecoin) an input that
//! spends none of them matches one by chance about once in 40,000 (28M / 2^40), some 33,000
//! transactions read for nothing over all of Dogecoin. In exchange a fingerprint entry of the
//! stream is 5 bytes an input, not 8, and the live set ([`Live`]) holds a coin in about 7 bytes,
//! not a hash map's 34, so four times the coins fit the same memory before the pass must hand
//! over to the walk.
//!
//! Each write holds whole blocks and the index's height, so a stop or a crash at any point
//! leaves a walked-looking index at the height of the last write; the pass (or the walk) goes
//! on from the next block. The live set is read back from the index's table at a start.

use crate::db::{ChainDb, UNDO_DEPTH};
use crate::indexer::{Indexer, SparseCtx};
use crate::schema::*;
use crate::undo::{Frozen, Logged, Overlay};
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, Tx};
use arcade_store::key::be_u32;
use arcade_store::{Result, StoreError};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// An index this far behind the settled height is built in bulk; nearer, it is walked.
pub const MIN_BEHIND: u32 = 100_000;
/// Blocks per read snapshot of the pass at most (and at least one).
const READ_BLOCKS: u32 = if cfg!(test) { 5 } else { 20_000 };
/// Rows (MB, as held in memory) one write of the pass holds at most: the chain's other writers
/// (new blocks) wait while it is written.
const FLUSH_MB: u64 = 4096;
/// The pass writes what it holds in memory at least this often (a crash loses no more).
/// Threads reading spent values ahead of the pass, and the window of blocks they read at a time.
const VALUE_THREADS: usize = 32;
const VALUE_WINDOW: u32 = if cfg!(test) { 7 } else { 5_000 };
const CHECKPOINT: Duration = Duration::from_secs(15 * 60);

/// Why a chain's bulk index build waits at its next save (set by the seal flow when the journal data waiting to be
/// sealed is at its limit, or the drive is nearly full). None: it doesn't.
static INDEX_HOLD: std::sync::Mutex<Vec<(u16, String)>> = std::sync::Mutex::new(Vec::new());

/// Set (or clear, with None) why chain `c`'s bulk index build waits at its next save.
pub fn set_index_hold(c: u16, why: Option<String>) {
    let mut h = INDEX_HOLD.lock().unwrap();
    h.retain(|x| x.0 != c);
    if let Some(w) = why {
        h.push((c, w));
    }
}

/// Why chain `c`'s bulk index build waits now.
pub fn index_hold(c: u16) -> Option<String> {
    INDEX_HOLD.lock().unwrap().iter().find(|x| x.0 == c).map(|x| x.1.clone())
}
/// Threads reading ahead the pages a write of the overlay touches (ARCADE_INDEX_INIT_PREFETCH):
/// about a spinning disk's command queue (NCQ, 32).
const PREFETCH_THREADS: usize = 32;
/// Bytes of memory one live coin costs: a 6-byte slot of [`Live`] at its fullest (85 %) is 7.1,
/// and its growth is capped at the size the most coins allowed need, so it is no more than that
/// when it counts (for a moment more while it grows: the old slots beside the new). A hash map
/// took 34, so the same memory share now holds about four times the coins before the pass
/// hands over to the walk.
const LIVE_BYTES: u64 = 8;
/// The bits of a fingerprint.
const FP_MASK: u64 = (1 << 40) - 1;

fn err(s: impl Into<String>) -> StoreError {
    StoreError::Other(s.into())
}

fn io(e: std::io::Error) -> StoreError {
    StoreError::Other(e.to_string())
}

/// A pass's resume files, in its stream's folder (gone with it): the live set and the key
/// filters as of its last write, so a start after a stop reads neither from the store again.
const LIVE_FILE: &str = "resume.live";
/// The resume files as of a write still running: put in place of the two once it has landed.
const LIVE_NEXT: &str = "resume.live.next";
const FILTERS_NEXT: &str = "resume.filters.next";
const FILTERS_FILE: &str = "resume.filters";
/// Version 2: 40-bit fingerprints, 9 bytes a coin. A version 1 file (64-bit, a hash map's) is
/// not read: the start then reads the live set from the index's table, as before there were files.
const LIVE_MAGIC: &[u8; 8] = b"ARCLV\x00\x02\x00";

/// What a resume file must say it is: the index and the first height its write left unwritten.
fn resume_tag(name: &str, next: u32) -> Vec<u8> {
    format!("{name}@{next}").into_bytes()
}

/// The live set to `path` (through a file beside it, renamed over it once whole and on disk).
fn save_live(path: &Path, tag: &[u8], live: &Live) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&tmp)?);
    w.write_all(LIVE_MAGIC)?;
    w.write_all(&(tag.len() as u64).to_le_bytes())?;
    w.write_all(tag)?;
    w.write_all(&(live.len() as u64).to_le_bytes())?;
    let mut sum = 0u64;
    for (f, n) in live.iter() {
        w.write_all(&f.to_le_bytes()[..5])?;
        w.write_all(&n.to_le_bytes())?;
        sum = sum.wrapping_add(f.wrapping_mul(n as u64 | 1));
    }
    w.write_all(&sum.to_le_bytes())?;
    let f = w.into_inner().map_err(|e| e.into_error())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// The live set [`save_live`] wrote with this `tag` (None: no file, another tag, an older
/// version's, or not whole). `limit`: see [`Live::with_capacity`].
fn load_live(path: &Path, tag: &[u8], limit: u64) -> Option<Live> {
    use std::io::Read;
    let mut r = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(path).ok()?);
    let mut b8 = [0u8; 8];
    let mut u64r = |r: &mut std::io::BufReader<std::fs::File>| -> Option<u64> {
        r.read_exact(&mut b8).ok()?;
        Some(u64::from_le_bytes(b8))
    };
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic).ok()?;
    if magic != *LIVE_MAGIC {
        return None;
    }
    let n = u64r(&mut r)? as usize;
    if n != tag.len() {
        return None;
    }
    let mut t = vec![0u8; n];
    r.read_exact(&mut t).ok()?;
    if t != tag {
        return None;
    }
    let len = u64r(&mut r)? as usize;
    // No more room at once than the file itself can hold coins for (a damaged count).
    let fits = std::fs::metadata(path).ok()?.len() / 9;
    if len as u64 > fits {
        return None;
    }
    let mut live = Live::with_capacity(len, limit);
    let mut sum = 0u64;
    let mut rec = [0u8; 9];
    for _ in 0..len {
        r.read_exact(&mut rec).ok()?;
        let f = fp5(&rec[..5]);
        let c = u32::from_le_bytes(rec[5..].try_into().unwrap());
        sum = sum.wrapping_add(f.wrapping_mul(c as u64 | 1));
        live.add(f, c);
    }
    (u64r(&mut r)? == sum && live.len() == len).then_some(live)
}

/// A write of an overlay's rows ([`Overlay::freeze`]) the bulk pass has set going.
struct WriteJob {
    rows: std::sync::Arc<Frozen>,
    /// The direct build's record, stored in the same write.
    dstate: Option<Vec<u8>>,
    /// Its blocks: `was`..`next`.
    was: u32,
    next: u32,
    /// Time taken setting it going (journals, index-file runs, resume files).
    prep_secs: f64,
    /// Its resume files were written (beside the ones in use).
    saved: bool,
}

/// A write's outcome: rows, seconds, read-ahead seconds and its figures line.
struct WriteOut {
    rows: u64,
    secs: f64,
    ahead_secs: f64,
    line: Option<String>,
}

/// How the bulk pass's loop ended.
enum Exit {
    Done,
    Stopped,
    /// The live set outgrew its memory: the walk goes on from here.
    GaveUp,
}

/// This thread's major page faults so far (pages its reads had to fetch from disk); 0 where
/// Linux's per-thread figures can't be read.
fn thread_majflt() -> u64 {
    std::fs::read_to_string("/proc/thread-self/stat")
        .ok()
        .and_then(|s| s.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(9).and_then(|v| v.parse().ok())))
        .unwrap_or(0)
}

/// The fingerprint of a coin: 40 bits (see the module notes on why 40 unkeyed bits are enough).
pub fn fp(txid: &[u8], vout: u32) -> u64 {
    let a = u64::from_le_bytes(txid[..8].try_into().unwrap());
    let b = u64::from_le_bytes(txid[8..16].try_into().unwrap());
    (a ^ b.rotate_left(29)).wrapping_add((vout as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)) & FP_MASK
}

/// A fingerprint from its 5 bytes (a stream entry's, a resume file's, a slot's).
fn fp5(b: &[u8]) -> u64 {
    b[0] as u64 | (b[1] as u64) << 8 | (b[2] as u64) << 16 | (b[3] as u64) << 24 | (b[4] as u64) << 32
}

/// The live set: how many rows the index has per fingerprint, in 6 bytes a slot (5 of
/// fingerprint, 1 of count) of one flat allocation, open addressing with linear probing.
///
/// A count byte of 0 is an empty slot (so any fingerprint, 0 too, is a key like another),
/// 1..=254 is the count, and 255 says the count is in `big` (the few coins with 255 rows or
/// more). A coin whose count reaches 0 is taken out by moving the slots after it back
/// (no tombstones: lookups of coins not in the set, nearly all of them, stay short). The slots
/// double at 85 % full (but not past what `limit` coins need; beyond those, by an eighth) and
/// never shrink.
pub(crate) struct Live {
    slots: Vec<u8>,
    cap: usize,
    len: usize,
    /// Slots that hold the most coins the pass allows (0: no cap on growth).
    limit_slots: usize,
    big: HashMap<u64, u32>,
}

const SLOT: usize = 6;
const LIVE_MIN_SLOTS: usize = 16;
const LIVE_BIG: u8 = 255;

impl Live {
    /// An empty set. `limit`: the most coins its user lets it hold (0: any number); growth
    /// stops doubling at the slots those need, so the set is not twice the size it has to be
    /// just as it gets there.
    pub(crate) fn new(limit: u64) -> Live {
        Live::with_capacity(0, limit)
    }

    /// An empty set with room for `n` coins.
    pub(crate) fn with_capacity(n: usize, limit: u64) -> Live {
        let limit_slots = if limit == 0 { 0 } else { Live::slots_for(limit as usize) };
        let mut cap = Live::slots_for(n);
        if limit_slots > 0 && n as u64 <= limit {
            cap = cap.min(limit_slots);
        }
        Live { slots: vec![0u8; cap * SLOT], cap, len: 0, limit_slots, big: HashMap::new() }
    }

    /// Slots that hold `n` coins below 85 % full.
    fn slots_for(n: usize) -> usize {
        (n + n / 5 + LIVE_MIN_SLOTS).max(LIVE_MIN_SLOTS)
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Bytes of memory it holds.
    pub(crate) fn bytes(&self) -> usize {
        self.slots.len() + self.big.capacity() * 34 + std::mem::size_of::<Live>()
    }

    /// Where a fingerprint's probing starts (its bits spread over the slots, in order).
    fn home(&self, f: u64) -> usize {
        ((f.wrapping_mul(0x9E37_79B9_7F4A_7C15) as u128 * self.cap as u128) >> 64) as usize
    }

    fn count_byte(&self, i: usize) -> u8 {
        self.slots[i * SLOT + 5]
    }

    fn key(&self, i: usize) -> u64 {
        fp5(&self.slots[i * SLOT..i * SLOT + 5])
    }

    /// The slot holding `f` (Ok), or the empty one its probing ends at (Err).
    fn find(&self, f: u64) -> std::result::Result<usize, usize> {
        let mut i = self.home(f);
        loop {
            if self.count_byte(i) == 0 {
                return Err(i);
            }
            if self.key(i) == f {
                return Ok(i);
            }
            i += 1;
            if i == self.cap {
                i = 0;
            }
        }
    }

    pub(crate) fn contains(&self, f: u64) -> bool {
        self.find(f & FP_MASK).is_ok()
    }

    /// The rows counted for `f` (0: not in the set).
    #[cfg(test)]
    pub(crate) fn get(&self, f: u64) -> u32 {
        let f = f & FP_MASK;
        match self.find(f) {
            Ok(i) => match self.count_byte(i) {
                LIVE_BIG => self.big.get(&f).copied().unwrap_or(LIVE_BIG as u32),
                c => c as u32,
            },
            Err(_) => 0,
        }
    }

    fn put(&mut self, i: usize, f: u64, c: u8) {
        self.slots[i * SLOT..i * SLOT + 5].copy_from_slice(&f.to_le_bytes()[..5]);
        self.slots[i * SLOT + 5] = c;
    }

    fn grow(&mut self) {
        let mut cap = self.cap * 2;
        if self.cap < self.limit_slots {
            cap = cap.min(self.limit_slots);
        } else if self.limit_slots > 0 {
            // Past the most its user allows (who is about to stop): an eighth more, not double.
            cap = self.cap + self.cap / 8;
        }
        let old = std::mem::replace(&mut self.slots, vec![0u8; cap * SLOT]);
        self.cap = cap;
        for s in old.chunks_exact(SLOT) {
            if s[5] != 0 {
                let f = fp5(&s[..5]);
                let i = self.find(f).unwrap_or_else(|i| i);
                self.put(i, f, s[5]);
            }
        }
    }

    /// One row more for `f`.
    pub(crate) fn inc(&mut self, f: u64) {
        self.add(f, 1)
    }

    /// `n` rows more for `f`.
    pub(crate) fn add(&mut self, f: u64, n: u32) {
        if n == 0 {
            return;
        }
        let f = f & FP_MASK;
        if (self.len + 1) * 100 > self.cap * 85 {
            self.grow();
        }
        let (i, was) = match self.find(f) {
            Ok(i) => (i, self.count_byte(i)),
            Err(i) => {
                self.len += 1;
                (i, 0)
            }
        };
        let total = if was == LIVE_BIG { self.big.get(&f).copied().unwrap_or(LIVE_BIG as u32) } else { was as u32 }.saturating_add(n);
        if total >= LIVE_BIG as u32 {
            self.big.insert(f, total);
            self.put(i, f, LIVE_BIG);
        } else {
            self.put(i, f, total as u8);
        }
    }

    /// One row fewer for `f` (out of the set at none; nothing for a coin not in it).
    pub(crate) fn dec(&mut self, f: u64) {
        let f = f & FP_MASK;
        let Ok(i) = self.find(f) else { return };
        match self.count_byte(i) {
            LIVE_BIG => {
                let n = self.big.get(&f).copied().unwrap_or(LIVE_BIG as u32) - 1;
                if n >= LIVE_BIG as u32 {
                    self.big.insert(f, n);
                } else {
                    self.big.remove(&f);
                    self.slots[i * SLOT + 5] = n as u8;
                }
            }
            1 => self.take_out(i),
            c => self.slots[i * SLOT + 5] = c - 1,
        }
    }

    /// Empty slot `i`, moving back the slots after it whose probing passes over it.
    fn take_out(&mut self, mut i: usize) {
        let cap = self.cap;
        let mut j = i;
        loop {
            j += 1;
            if j == cap {
                j = 0;
            }
            if self.count_byte(j) == 0 {
                break;
            }
            let k = self.home(self.key(j));
            // `j`'s coin may move to `i` when `i` lies between its home and `j` (around the end).
            if (j + cap - k) % cap >= (j + cap - i) % cap {
                self.slots.copy_within(j * SLOT..(j + 1) * SLOT, i * SLOT);
                i = j;
            }
        }
        self.slots[i * SLOT + 5] = 0;
        self.len -= 1;
    }

    /// Every fingerprint with its count.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        self.slots.chunks_exact(SLOT).filter(|s| s[5] != 0).map(|s| {
            let f = fp5(&s[..5]);
            (f, if s[5] == LIVE_BIG { self.big.get(&f).copied().unwrap_or(LIVE_BIG as u32) } else { s[5] as u32 })
        })
    }
}

/// One phase's progress for the chain status.
#[derive(Clone, Debug, Default)]
pub struct PhaseProgress {
    /// 0 waiting, 1 running, 2 done.
    pub state: u8,
    pub at: u64,
    pub of: u64,
    pub unit: &'static str,
    pub note: String,
}

/// A bulk build's progress: the extract (reading the stored blocks) and the pass.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub index: String,
    pub extract: PhaseProgress,
    pub pass: PhaseProgress,
}

/// What the bulk builds of one ChainDb share.
#[derive(Default)]
pub(crate) struct Shared {
    /// Chain -> where its streams go (unset: no bulk builds on the chain).
    dirs: Mutex<HashMap<u16, PathBuf>>,
    /// MIN_BEHIND, when set otherwise (tests, an operator's choice).
    min_behind: AtomicU32,
    min_set: AtomicBool,
    /// Indexes a pass is writing: their walk waits.
    active: Mutex<HashSet<(u16, String)>>,
    /// Chains whose stream the address build's read is writing now.
    tapping: Mutex<HashSet<u16>>,
    /// Chains whose stream a build's own read is writing now.
    extracting: Mutex<HashSet<u16>>,
    /// Indexes whose bulk build gave way to the walk until the next start (the live set did
    /// not fit, blocks held by other arcades).
    gave_up: Mutex<HashSet<(u16, String)>>,
    progress: Mutex<HashMap<u16, Progress>>,
    /// Counts for tests and timing lines: transactions run through the index, values looked up.
    pub(crate) ran: AtomicU64,
    pub(crate) values: AtomicU64,
    /// Transactions the passes read from their block again (not taken from the stream).
    pub(crate) reread_txs: AtomicU64,
    /// Store reads of the passes that found nothing (the key filters' false hits, mostly).
    pub(crate) store_misses: AtomicU64,
    /// The pass reads what matters from its block again (the path before the slim stream):
    /// 0 by ARCADE_INDEX_INIT_REREAD, 1 no, 2 yes.
    pub(crate) reread: std::sync::atomic::AtomicU8,
    /// Spent values joined ahead of the pass for an index that reads whole blocks
    /// (crate::ixvalues): 0 by ARCADE_INDEX_INIT_VALUES (unset: when the chain's file is bigger
    /// than the free memory), 1 no, 2 yes.
    pub(crate) values_join: std::sync::atomic::AtomicU8,
    /// Spent values of whole blocks the passes took from the joined file, and looked up one by one.
    pub(crate) joined_values: AtomicU64,
    pub(crate) looked_values: AtomicU64,
    /// Tests: stop the pass after this many stretches of blocks (0: never).
    pub(crate) stop_after_writes: AtomicU32,
    /// Tests: a stop leaves without writing what is in memory, as a crash would.
    pub(crate) crash_on_stop: AtomicBool,
    /// The pass's memory in MB + 1 when set otherwise than by ARCADE_INIT_INDEX_MB (0: not set).
    pub(crate) mem_mb: AtomicU64,
    /// Index files written during the builds (crate::ixdirect): on with these options.
    pub(crate) direct: Mutex<Option<crate::ixconv::Options>>,
    /// The direct write's progress: (chain, "addresses" | "ord") -> rows.
    pub(crate) direct_progress: Mutex<HashMap<(u16, &'static str), PhaseProgress>>,
    /// The address build's step 1 keeps checkpoints to go on from after a restart
    /// (crate::ixinit, docs/INDEXINIT.md §5): 0 by ARCADE_IX_RESUME, 1 no, 2 yes.
    pub(crate) ix_resume: std::sync::atomic::AtomicU8,
    /// Heights between those checkpoints when set otherwise (tests; 0: the default).
    pub(crate) ix_checkpoint: AtomicU32,
    /// Tests: after this many checkpoint records, read this many heights more and leave as a
    /// crash would (records << 32 | heights; 0: never).
    pub(crate) ix_cut: AtomicU64,
    /// The init build's one pass also writes the address build's extract (crate::ixinit::OnePass):
    /// 0 by ARCADE_IX_ONE_PASS, 1 no, 2 yes.
    pub(crate) one_pass_on: std::sync::atomic::AtomicU8,
    /// Chains whose address build will take the join, with the folder of its run files (the node
    /// sets it before an init build).
    pub(crate) one_pass_tmp: Mutex<HashMap<u16, PathBuf>>,
}

impl Shared {
    pub(crate) fn one_pass(&self) -> bool {
        match self.one_pass_on.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => std::env::var("ARCADE_IX_ONE_PASS").map(|v| v != "0").unwrap_or(true),
        }
    }

    pub(crate) fn ix_resume(&self) -> bool {
        match self.ix_resume.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => std::env::var("ARCADE_IX_RESUME").map(|v| v != "0").unwrap_or(true),
        }
    }

    pub(crate) fn reread(&self) -> bool {
        match self.reread.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => std::env::var("ARCADE_INDEX_INIT_REREAD").is_ok_and(|v| v == "1"),
        }
    }
    pub(crate) fn values_join(&self, big: impl FnOnce() -> bool) -> bool {
        match self.values_join.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => match std::env::var("ARCADE_INDEX_INIT_VALUES").as_deref() {
                Ok("0") => false,
                Ok("1") => true,
                _ => big(),
            },
        }
    }

    pub(crate) fn is_active(&self, c: u16, name: &str) -> bool {
        self.active.lock().unwrap().contains(&(c, name.to_string()))
    }
}

/// Removes its mark from a set when dropped.
pub(crate) struct Mark<'a, T: std::hash::Hash + Eq + Clone>(&'a Mutex<HashSet<T>>, T);

impl<'a, T: std::hash::Hash + Eq + Clone> Mark<'a, T> {
    fn set(m: &'a Mutex<HashSet<T>>, v: T) -> Option<Self> {
        m.lock().unwrap().insert(v.clone()).then_some(Mark(m, v))
    }
}

impl<T: std::hash::Hash + Eq + Clone> Drop for Mark<'_, T> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

// ---------------- the stream ----------------

const META: &str = "meta";

/// A complete stream's record: which index it is for and the heights it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Meta {
    c: u16,
    name: String,
    from: u32,
    to: u32,
}

fn read_meta(dir: &Path) -> Option<Meta> {
    let t = std::fs::read_to_string(dir.join(META)).ok()?;
    let f: Vec<&str> = t.split_whitespace().collect();
    // ixstream3 has 5-byte fingerprint entries (flagged one by one, so a stream of ixstream2,
    // with 8-byte ones, is read as well as it was).
    if f.len() != 5 || (f[0] != "ixstream2" && f[0] != "ixstream3") {
        return None;
    }
    Some(Meta { c: f[1].parse().ok()?, name: f[2].to_string(), from: f[3].parse().ok()?, to: f[4].parse().ok()? })
}

fn span_file(dir: &Path, first: u32) -> PathBuf {
    dir.join(format!("o-{first:010}.span"))
}

/// The span files in a stream's folder, by first height.
fn span_files(dir: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(io)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(first) = name.strip_prefix("o-").and_then(|n| n.strip_suffix(".span")).and_then(|n| n.parse::<u32>().ok()) {
            out.push((first, e.path()));
        }
    }
    out.sort();
    Ok(out)
}

/// Writes a stream from block readers (several threads, each with its own [`TapState`]).
pub(crate) struct Tap<'p> {
    dir: PathBuf,
    ix: Arc<dyn Indexer>,
    params: &'p ChainParams,
    name: String,
    /// Entries carry the transaction cut down to what the index reads (see [`Bulk::slim`]).
    slim: bool,
    /// The index reads coinbases too ([`Bulk::coinbase`]): one that is a candidate gets an entry. Not part of what
    /// a checkpoint records of the stream: it is the index's own answer, the same at every start.
    coinbase: bool,
    pub(crate) from: u32,
    pub(crate) to: u32,
}

/// zstd level of a stream block (the quickest: the stream is written once and read once).
const STREAM_LEVEL: i32 = 1;
/// Entry flags: a candidate; a slim transaction follows (else only its inputs' fingerprints).
const E_CAND: u8 = 1;
const E_SLIM: u8 = 2;
/// A fingerprint entry's fingerprints are 5 bytes each (ixstream3). Without it they are the 8
/// bytes of ixstream2, whose low 40 bits are the fingerprint.
const E_FP5: u8 = 4;

/// One reader's part: the span file it is writing and the block it is in.
#[derive(Default)]
pub(crate) struct TapState {
    file: Option<BufWriter<std::fs::File>>,
    last: u32,
    /// The block being read: height, block number, its entries (count, bytes).
    block: Option<(u32, u32, u32, Vec<u8>)>,
}

impl<'p> Tap<'p> {
    fn new(dir: &Path, ix: Arc<dyn Indexer>, params: &'p ChainParams, from: u32, to: u32, reread: bool) -> Result<Tap<'p>> {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(io)?;
        let slim = !reread && ix.bulk().is_some_and(|b| b.slim(params));
        let coinbase = ix.bulk().is_some_and(|b| b.coinbase(params));
        Ok(Tap { dir: dir.to_path_buf(), name: ix.name().to_string(), ix, params, slim, coinbase, from, to })
    }

    /// A stream begun before a restart (docs/INDEXINIT.md §5): its span files of heights up to
    /// `h` are kept, any later ones (a read cut short) go.
    fn reopen(dir: &Path, ix: Arc<dyn Indexer>, params: &'p ChainParams, from: u32, to: u32, slim: bool, h: u32) -> Result<Tap<'p>> {
        std::fs::create_dir_all(dir).map_err(io)?;
        for (first, p) in span_files(dir)? {
            if first > h {
                std::fs::remove_file(p).map_err(io)?;
            }
        }
        let _ = std::fs::remove_file(dir.join("meta.tmp"));
        let coinbase = ix.bulk().is_some_and(|b| b.coinbase(params));
        Ok(Tap { dir: dir.to_path_buf(), name: ix.name().to_string(), ix, params, slim, coinbase, from, to })
    }

    /// Whether the read should hand this stream each block's coinbase ([`Bulk::coinbase`]).
    pub(crate) fn wants_coinbase(&self) -> bool {
        self.coinbase
    }

    /// (index name, from, to, slim): what a checkpoint records of the stream.
    pub(crate) fn rec(&self) -> (&str, u32, u32, bool) {
        (&self.name, self.from, self.to, self.slim)
    }

    /// The span files of heights up to `h` (all closed at a checkpoint at `h`).
    pub(crate) fn span_files_upto(&self, h: u32) -> Result<Vec<PathBuf>> {
        Ok(span_files(&self.dir)?.into_iter().filter(|(first, _)| *first <= h).map(|(_, p)| p).collect())
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    fn flush_block(&self, st: &mut TapState) -> Result<()> {
        let Some((h, b, n, bytes)) = st.block.take() else { return Ok(()) };
        if st.file.is_none() || st.last + 1 != h {
            if let Some(mut f) = st.file.take() {
                f.flush().map_err(io)?;
            }
            st.file = Some(BufWriter::with_capacity(1 << 20, std::fs::File::create(span_file(&self.dir, h)).map_err(io)?));
        }
        let f = st.file.as_mut().unwrap();
        f.write_all(&h.to_le_bytes()).map_err(io)?;
        f.write_all(&b.to_le_bytes()).map_err(io)?;
        f.write_all(&n.to_le_bytes()).map_err(io)?;
        let packed = zstd::bulk::compress(&bytes, STREAM_LEVEL).map_err(io)?;
        f.write_all(&(bytes.len() as u32).to_le_bytes()).map_err(io)?;
        f.write_all(&(packed.len() as u32).to_le_bytes()).map_err(io)?;
        f.write_all(&packed).map_err(io)?;
        st.last = h;
        Ok(())
    }

    /// A reader starts block `h` (block number `b`). Heights come in order within a span.
    pub(crate) fn begin(&self, st: &mut TapState, h: u32, b: u32) -> Result<()> {
        self.flush_block(st)?;
        if h >= self.from && h <= self.to {
            st.block = Some((h, b, 0, Vec::new()));
        }
        Ok(())
    }

    /// One transaction of the block begun, at position `pos`.
    pub(crate) fn tx(&self, st: &mut TapState, pos: u32, tx: &Tx) {
        let Some((_, _, n, bytes)) = st.block.as_mut() else { return };
        // A coinbase spends no coin, so it matters only as a candidate, and only to an index that reads
        // coinbases ([`Bulk::coinbase`]). For every other index (ord) it has no entry and is never asked about:
        // such a stream is byte for byte what it was before coinbases could be carried.
        if tx.is_coinbase() && !self.coinbase {
            return;
        }
        let cand = self.ix.bulk().is_some_and(|b| b.candidate(self.params, tx));
        if tx.is_coinbase() && !cand {
            return;
        }
        let u32le = |b: &mut Vec<u8>, v: usize| b.extend_from_slice(&(v as u32).to_le_bytes());
        bytes.extend_from_slice(&pos.to_le_bytes());
        bytes.push(if cand { E_CAND } else { 0 } | if self.slim { E_SLIM } else { E_FP5 });
        // The entry's length, filled in below.
        let at = bytes.len();
        u32le(bytes, 0);
        u32le(bytes, tx.inputs.len());
        if self.slim {
            for i in &tx.inputs {
                bytes.extend_from_slice(&i.prevout.txid.0);
                bytes.extend_from_slice(&i.prevout.vout.to_le_bytes());
            }
            bytes.extend_from_slice(&tx.txid.0);
            if cand {
                let sig = tx.inputs.first().map(|i| i.script_sig.as_slice()).unwrap_or(&[]);
                u32le(bytes, sig.len());
                bytes.extend_from_slice(sig);
            }
            u32le(bytes, tx.outputs.len());
            for o in &tx.outputs {
                bytes.extend_from_slice(&o.value.to_le_bytes());
                u32le(bytes, o.script_pubkey.len());
                bytes.extend_from_slice(&o.script_pubkey);
            }
        } else {
            for i in &tx.inputs {
                bytes.extend_from_slice(&fp(&i.prevout.txid.0, i.prevout.vout).to_le_bytes()[..5]);
            }
        }
        let len = (bytes.len() - at - 4) as u32;
        bytes[at..at + 4].copy_from_slice(&len.to_le_bytes());
        *n += 1;
    }

    /// A reader is done.
    pub(crate) fn done(&self, st: &mut TapState) -> Result<()> {
        self.flush_block(st)?;
        if let Some(mut f) = st.file.take() {
            f.flush().map_err(io)?;
        }
        Ok(())
    }

    /// Every block was read: the stream is complete.
    pub(crate) fn finish(&self) -> Result<()> {
        let tmp = self.dir.join("meta.tmp");
        std::fs::write(&tmp, format!("ixstream3 {} {} {} {}\n", self.params.chain_no, self.name, self.from, self.to)).map_err(io)?;
        std::fs::rename(&tmp, self.dir.join(META)).map_err(io)
    }

    /// The read was cut short: nothing is kept.
    pub(crate) fn discard(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One transaction of a stream block: its position, whether it is a candidate, and either its
/// inputs' fingerprints or the transaction cut down (the rest of the entry after the inputs).
struct StreamTx<'a> {
    pos: u32,
    cand: bool,
    slim: bool,
    /// The inputs: `width` bytes each: 5 (a fingerprint; 8 in an ixstream2 stream), slim 36
    /// (the outpoint).
    ins: &'a [u8],
    width: usize,
    rest: &'a [u8],
}

fn short() -> StoreError {
    err("the index build's stream is cut short")
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    if b.len() < n {
        return Err(short());
    }
    let (x, y) = b.split_at(n);
    *b = y;
    Ok(x)
}

fn take_u32(b: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(b, 4)?.try_into().unwrap()))
}

impl<'a> StreamTx<'a> {
    /// The next entry of a block's bytes.
    fn next(b: &mut &'a [u8]) -> Result<StreamTx<'a>> {
        let pos = take_u32(b)?;
        let flags = take(b, 1)?[0];
        let len = take_u32(b)? as usize;
        let mut e = take(b, len)?;
        let slim = flags & E_SLIM != 0;
        let nin = take_u32(&mut e)? as usize;
        let width = if slim {
            36
        } else if flags & E_FP5 != 0 {
            5
        } else {
            8
        };
        let ins = take(&mut e, nin.checked_mul(width).ok_or_else(short)?)?;
        Ok(StreamTx { pos, cand: flags & E_CAND != 0, slim, ins, width, rest: e })
    }

    /// The fingerprints of the coins it spends.
    fn fps(&self) -> impl Iterator<Item = u64> + '_ {
        let width = self.width;
        self.ins.chunks_exact(width).map(move |x| match width {
            36 => fp(&x[..32], u32::from_le_bytes(x[32..36].try_into().unwrap())),
            5 => fp5(x),
            // An ixstream2 entry: the 64 bits the fingerprint is the low 40 of.
            _ => u64::from_le_bytes(x.try_into().unwrap()) & FP_MASK,
        })
    }

    /// A slim entry as a transaction: its id, the outpoints it spends, input 0's script when it
    /// is a candidate, its outputs. Nothing else of it is set (see [`Bulk::slim`]).
    fn tx(&self) -> Result<Tx> {
        let mut e = self.rest;
        let txid = Hash256(take(&mut e, 32)?.try_into().unwrap());
        let mut inputs: Vec<arcade_chain::TxIn> = self
            .ins
            .chunks_exact(36)
            .map(|x| arcade_chain::TxIn {
                prevout: arcade_chain::OutPoint { txid: Hash256(x[..32].try_into().unwrap()), vout: u32::from_le_bytes(x[32..36].try_into().unwrap()) },
                script_sig: Vec::new(),
                sequence: 0,
                witness: Vec::new(),
            })
            .collect();
        if self.cand {
            let n = take_u32(&mut e)? as usize;
            let sig = take(&mut e, n)?;
            if let Some(i) = inputs.first_mut() {
                i.script_sig = sig.to_vec();
            }
        }
        let nout = take_u32(&mut e)? as usize;
        let mut outputs = Vec::with_capacity(nout.min(1 << 16));
        for _ in 0..nout {
            let value = u64::from_le_bytes(take(&mut e, 8)?.try_into().unwrap());
            let n = take_u32(&mut e)? as usize;
            outputs.push(arcade_chain::TxOut { value, script_pubkey: take(&mut e, n)?.to_vec() });
        }
        Ok(Tx { version: 0, time: None, inputs, outputs, lock_time: 0, txid, raw: Vec::new(), hogex: false })
    }
}

/// The order a read shared with another build (the address build's, the init build's) offers a chain's bulk
/// indexes its one stream in: ord first, the rest as they were added. Only one index gets that read's stream, and
/// the others read the stored blocks again from their own first height. Ord's is every block from its start, so it
/// must not be the one left out because another index (dunes, which starts at block 5,084,000 on Dogecoin) was
/// added before it.
fn tap_order(mut names: Vec<&'static str>) -> Vec<&'static str> {
    names.sort_by_key(|n| *n != crate::ixord::INDEXER);
    names
}

/// Reads a stream in height order.
struct Stream {
    files: BTreeMap<u32, PathBuf>,
    cur: Option<BufReader<std::fs::File>>,
    /// The height the next record of `cur` holds.
    next: u32,
}

impl Stream {
    fn open(dir: &Path) -> Result<Stream> {
        let mut files = BTreeMap::new();
        for e in std::fs::read_dir(dir).map_err(io)?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(h) = name.strip_prefix("o-").and_then(|n| n.strip_suffix(".span")).and_then(|n| n.parse::<u32>().ok()) {
                files.insert(h, e.path());
            }
        }
        Ok(Stream { files, cur: None, next: 0 })
    }

    /// The next record: its height, block number, entries and their bytes (not unpacked for a
    /// height below `want`: a pass going on after a stop skips those).
    fn record(f: &mut BufReader<std::fs::File>, want: u32) -> Result<Option<(u32, u32, u32, Vec<u8>)>> {
        let mut head = [0u8; 20];
        match f.read_exact(&mut head[..1]) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(io(e)),
        }
        f.read_exact(&mut head[1..]).map_err(io)?;
        let le = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
        let (h, b, n, len, packed) = (le(0), le(4), le(8), le(12) as usize, le(16) as usize);
        if h < want {
            f.seek_relative(packed as i64).map_err(io)?;
            return Ok(Some((h, b, n, Vec::new())));
        }
        let mut raw = vec![0u8; packed];
        f.read_exact(&mut raw).map_err(io)?;
        let bytes = zstd::bulk::decompress(&raw, len).map_err(io)?;
        if bytes.len() != len {
            return Err(short());
        }
        Ok(Some((h, b, n, bytes)))
    }

    /// Height `h`'s record: its block number, how many entries it has and their bytes. Heights
    /// are asked in order.
    fn block(&mut self, h: u32) -> Result<(u32, u32, Vec<u8>)> {
        let gone = || err(format!("the index build's stream has no block {h}"));
        if self.cur.is_none() || self.next != h {
            let (_, path) = self.files.range(..=h).next_back().ok_or_else(gone)?;
            self.cur = Some(BufReader::with_capacity(1 << 20, std::fs::File::open(path).map_err(io)?));
        }
        loop {
            let Some((rh, b, n, bytes)) = Self::record(self.cur.as_mut().unwrap(), h)? else {
                // The span ended: the next one starts at this height.
                // Kept in `files` once read into: a later ask that jumps ahead inside this span (the
                // read-ahead does, once the pass has gone past it) opens it again by its first height.
                let path = self.files.get(&h).ok_or_else(gone)?;
                self.cur = Some(BufReader::with_capacity(1 << 20, std::fs::File::open(path).map_err(io)?));
                continue;
            };
            if rh == h {
                self.next = h + 1;
                return Ok((b, n, bytes));
            }
            if rh > h {
                return Err(gone());
            }
        }
    }
}

// ---------------- plan ----------------

/// An index that can be built in bulk now: the indexer, its scratch folder, the next height it
/// needs and the settled height.
type Span = (Arc<dyn Indexer>, PathBuf, u32, u32);

/// What a bulk build of an index would do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Nothing: the index is walked (and why).
    Walk(String),
    /// Not yet (and what it waits on), for these heights. `tap`: the address build's read is
    /// to write the stream.
    Wait { why: String, tap: bool, from: u32, to: u32 },
    /// Read the stored blocks of these heights into a stream.
    Extract { from: u32, to: u32 },
    /// Run the pass over these heights (their stream is complete).
    Pass { from: u32, to: u32 },
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ran {
    /// The index is at the settled height (or as far as its stream went): the walk carries on.
    Done { blocks: u64 },
    /// Stopped by the caller; what was written stays, the next run goes on.
    Stopped,
    /// Nothing to do, or not now (the plan says why).
    Not(Plan),
}

impl ChainDb {
    /// Where chain `c`'s bulk index builds keep their stream (None: no bulk builds on it).
    pub fn set_index_init_dir(&self, c: u16, dir: Option<PathBuf>) {
        let mut d = self.ixbulk.dirs.lock().unwrap();
        match dir {
            Some(p) => d.insert(c, p),
            None => d.remove(&c),
        };
    }

    /// How far behind the settled height an index must be to be built in bulk (default MIN_BEHIND).
    pub fn set_index_init_min(&self, blocks: u32) {
        self.ixbulk.min_behind.store(blocks, Ordering::Relaxed);
        self.ixbulk.min_set.store(true, Ordering::Relaxed);
    }

    fn index_init_min(&self) -> u32 {
        if self.ixbulk.min_set.load(Ordering::Relaxed) { self.ixbulk.min_behind.load(Ordering::Relaxed) } else { MIN_BEHIND }
    }

    /// A bulk build's progress on a chain, while one runs or waits.
    pub fn index_init_progress(&self, c: u16) -> Option<Progress> {
        self.ixbulk.progress.lock().unwrap().get(&c).cloned()
    }

    /// Whether a bulk build's pass is writing this index now (its walk waits).
    pub fn index_init_active(&self, c: u16, name: &str) -> bool {
        self.ixbulk.is_active(c, name)
    }

    /// Transactions the passes ran through their index's code, and spent values they looked up.
    pub fn index_init_counts(&self) -> (u64, u64) {
        (self.ixbulk.ran.load(Ordering::Relaxed), self.ixbulk.values.load(Ordering::Relaxed))
    }

    /// Tests: a pass stops after this many stretches of blocks (0: never), as a stop cutting
    /// it short would; with `crash`, without writing what it holds in memory (as a crash).
    #[doc(hidden)]
    pub fn index_init_stop_after(&self, stretches: u32, crash: bool) {
        self.ixbulk.stop_after_writes.store(stretches, Ordering::Relaxed);
        self.ixbulk.crash_on_stop.store(crash, Ordering::Relaxed);
    }

    /// The memory a pass may use for its rows not yet written and its live set, in MB
    /// (default: ARCADE_INIT_INDEX_MB, else a quarter of the machine's memory).
    pub fn set_index_init_mem_mb(&self, mb: u64) {
        self.ixbulk.mem_mb.store(mb + 1, Ordering::Relaxed);
    }

    /// Whether the pass reads the transactions that matter from their blocks again (the path
    /// before the slim stream, kept to compare against): None = by `ARCADE_INDEX_INIT_REREAD=1`.
    pub fn set_index_init_reread(&self, on: Option<bool>) {
        self.ixbulk.reread.store(match on { None => 0, Some(false) => 1, Some(true) => 2 }, Ordering::Relaxed);
    }

    /// Whether the address build's step 1 keeps checkpoints to go on from after a restart:
    /// None = on unless `ARCADE_IX_RESUME=0`.
    pub fn set_ix_resume(&self, on: Option<bool>) {
        self.ixbulk.ix_resume.store(match on { None => 0, Some(false) => 1, Some(true) => 2 }, Ordering::Relaxed);
    }

    /// The init build's one pass over the blocks also writes the address build's extract (when
    /// that build will take the join: `set_ix_one_pass`). None = on unless `ARCADE_IX_ONE_PASS=0`.
    pub fn set_ix_one_pass_on(&self, on: Option<bool>) {
        self.ixbulk.one_pass_on.store(match on { None => 0, Some(false) => 1, Some(true) => 2 }, Ordering::Relaxed);
    }

    /// The address build of chain `c` will take the join, with its run files in `tmp` (None: it
    /// will not, or not known): the init build's one pass writes its extract only then.
    pub fn set_ix_one_pass(&self, c: u16, tmp: Option<PathBuf>) {
        let mut m = self.ixbulk.one_pass_tmp.lock().unwrap();
        match tmp {
            Some(t) => m.insert(c, t),
            None => m.remove(&c),
        };
    }

    /// Tests: heights between the step-1 checkpoints (0: the default).
    #[doc(hidden)]
    pub fn set_ix_checkpoint(&self, heights: u32) {
        self.ixbulk.ix_checkpoint.store(heights, Ordering::Relaxed);
    }

    /// Tests: after `records` checkpoint records, read `heights` more and leave as a crash
    /// would (nothing cleaned up); 0 records: never.
    #[doc(hidden)]
    pub fn ix_cut_after(&self, records: u32, heights: u32) {
        self.ixbulk.ix_cut.store(((records as u64) << 32) | heights as u64, Ordering::Relaxed);
    }

    /// Whether a pass of an index that reads whole blocks joins their spent values ahead
    /// (crate::ixvalues) instead of looking each up: None = by `ARCADE_INDEX_INIT_VALUES` (unset:
    /// when the chain's file is bigger than the free memory, where each lookup is a read at random).
    pub fn set_index_init_values(&self, on: Option<bool>) {
        self.ixbulk.values_join.store(on.map_or(0, |o| if o { 2 } else { 1 }), Ordering::Relaxed);
    }

    /// Spent values of whole blocks the passes took from the joined file, and looked up one by one.
    pub fn index_init_value_counts(&self) -> (u64, u64) {
        (self.ixbulk.joined_values.load(Ordering::Relaxed), self.ixbulk.looked_values.load(Ordering::Relaxed))
    }

    /// Transactions the passes read from their blocks again.
    pub fn index_init_reread_count(&self) -> u64 {
        self.ixbulk.reread_txs.load(Ordering::Relaxed)
    }

    /// Store reads of the passes that found nothing: a row looked for in the store that is not
    /// there (a false hit of the key filters, or a row deleted since it was stored).
    pub fn index_init_store_misses(&self) -> u64 {
        self.ixbulk.store_misses.load(Ordering::Relaxed)
    }

    fn bulk_indexer(&self, c: u16, name: &str) -> Option<Arc<dyn Indexer>> {
        self.indexers.read().unwrap().iter().find(|(ch, i)| *ch == c && i.name() == name).map(|(_, i)| i.clone()).filter(|i| i.bulk().is_some())
    }

    fn set_progress(&self, c: u16, f: impl FnOnce(&mut Progress)) {
        f(self.ixbulk.progress.lock().unwrap().entry(c).or_default());
    }

    /// The next height an index needs and the settled height, when the index can be built in
    /// bulk at all; else why not.
    fn bulk_span(&self, params: &ChainParams, name: &str) -> Result<std::result::Result<Span, String>> {
        let c = params.chain_no;
        let Some(ix) = self.bulk_indexer(c, name) else { return Ok(Err("this index is only walked".into())) };
        let Some(dir) = self.ixbulk.dirs.lock().unwrap().get(&c).cloned() else { return Ok(Err("bulk builds are off".into())) };
        if self.ixbulk.gave_up.lock().unwrap().contains(&(c, name.to_string())) {
            return Ok(Err("the bulk build gave way to the walk".into()));
        }
        let Some(tip) = self.tip(c)? else { return Ok(Err("no blocks yet".into())) };
        if self.index_redo(c, name)? {
            return Ok(Err("its rows are cleared first".into()));
        }
        let next = match self.indexed_to(c, name)? {
            Some(h) => h + 1,
            None => ix.start_height(params),
        };
        let settled = tip.height.saturating_sub(UNDO_DEPTH);
        if tip.height < UNDO_DEPTH || next > settled {
            return Ok(Err("within the last blocks: walked".into()));
        }
        Ok(Ok((ix, dir, next, settled)))
    }

    /// What a bulk build of index `name` would do now. `force`: also when the index is near the
    /// tip (a build asked for by hand). `alone`: never wait for the address build's read.
    pub fn index_init_plan(&self, params: &ChainParams, name: &str, force: bool, alone: bool) -> Result<Plan> {
        let c = params.chain_no;
        let (_, dir, next, settled) = match self.bulk_span(params, name)? {
            Ok(x) => x,
            Err(why) => {
                // A direct build's rows still wait in its run files (a stop or a crash before its
                // files were written): that is finished first, by a pass over no blocks.
                if self.ixbulk.dirs.lock().unwrap().contains_key(&c) && self.ord_direct_pending(c, name)? {
                    let next = self.indexed_to(c, name)?.map(|h| h + 1).unwrap_or(1).max(1);
                    return Ok(Plan::Pass { from: next, to: next - 1 });
                }
                // Nothing left for a stream to do.
                if let Some(dir) = self.ixbulk.dirs.lock().unwrap().get(&c) {
                    if read_meta(dir).is_some_and(|m| m.c == c && m.name == name) && !self.ixbulk.tapping.lock().unwrap().contains(&c) {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                }
                return Ok(Plan::Walk(why));
            }
        };
        if self.ixbulk.tapping.lock().unwrap().contains(&c) {
            return Ok(Plan::Wait { why: "its transactions are being read together with the address build's (one read of the stored blocks for both)".into(), tap: true, from: next, to: settled });
        }
        if let Some(m) = read_meta(&dir).filter(|m| m.c == c && m.name == name) {
            if m.from <= next && next <= m.to {
                return Ok(Plan::Pass { from: next, to: m.to.min(settled) });
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
        if !force && settled - next + 1 < self.index_init_min() {
            if self.ord_direct_pending(c, name)? {
                return Ok(Plan::Pass { from: next, to: next - 1 });
            }
            return Ok(Plan::Walk("near the tip: walked".into()));
        }
        if self.store(c).read(|r| r.get(STATE, &k_state(c, crate::addrbuild::TXS_PENDING)))?.is_some() {
            return Ok(Plan::Wait { why: "the transaction index is being written".into(), tap: false, from: next, to: settled });
        }
        if !alone && self.join_read_ahead(c)?.is_some_and(|bf| bf >= next) {
            return Ok(Plan::Wait { why: "the address build reads the stored blocks first, for both".into(), tap: true, from: next, to: settled });
        }
        Ok(Plan::Extract { from: next, to: settled })
    }

    /// For the address build's read of heights 1..=upto: the stream it should write on the way,
    /// when an index of the chain waits for a bulk build over those heights.
    pub(crate) fn index_init_tap<'p>(&self, params: &'p ChainParams, upto: u32) -> Option<(Tap<'p>, Mark<'_, u16>)> {
        let c = params.chain_no;
        if self.ixbulk.extracting.lock().unwrap().contains(&c) {
            return None;
        }
        let names = tap_order(self.indexers.read().unwrap().iter().filter(|(ch, i)| *ch == c && i.bulk().is_some()).map(|(_, i)| i.name()).collect());
        for name in names {
            if self.ixbulk.is_active(c, name) {
                continue;
            }
            let Ok(Ok((ix, dir, next, settled))) = self.bulk_span(params, name) else { continue };
            if read_meta(&dir).is_some_and(|m| m.c == c && m.name == name && m.from <= next && next <= m.to) {
                continue;
            }
            let to = settled.min(upto);
            if to < next || to - next + 1 < self.index_init_min() {
                continue;
            }
            let mark = Mark::set(&self.ixbulk.tapping, c)?;
            let tap = Tap::new(&dir, ix, params, next, to, self.ixbulk.reread()).ok()?;
            self.set_progress(c, |p| {
                p.index = name.to_string();
                p.extract = PhaseProgress { state: 1, at: 0, of: upto as u64, unit: "blocks", note: "read together with the address build (one read for both)".into() };
                p.pass = PhaseProgress { state: 0, at: 0, of: (to - next + 1) as u64, unit: "blocks", note: String::new() };
            });
            return Some((tap, mark));
        }
        None
    }

    /// For the init build's one pass over heights 1..=upto (docs/INDEXINIT.md §5, one pass): the
    /// stream it should write on the way, for an index waiting for a bulk build once the tip is at
    /// `upto` (the tip has not moved there yet: the span is reckoned from `upto`).
    pub(crate) fn index_init_tap_at<'p>(&self, params: &'p ChainParams, upto: u32) -> Option<(Tap<'p>, Mark<'_, u16>)> {
        let c = params.chain_no;
        if self.ixbulk.extracting.lock().unwrap().contains(&c) || upto < UNDO_DEPTH {
            return None;
        }
        let dir = self.ixbulk.dirs.lock().unwrap().get(&c).cloned()?;
        let names = tap_order(self.indexers.read().unwrap().iter().filter(|(ch, i)| *ch == c && i.bulk().is_some()).map(|(_, i)| i.name()).collect());
        for name in names {
            if self.ixbulk.is_active(c, name) || self.ixbulk.gave_up.lock().unwrap().contains(&(c, name.to_string())) {
                continue;
            }
            if self.index_redo(c, name).unwrap_or(true) {
                continue;
            }
            let Some(ix) = self.bulk_indexer(c, name) else { continue };
            let next = match self.indexed_to(c, name).ok()? {
                Some(h) => h + 1,
                None => ix.start_height(params),
            };
            let to = upto - UNDO_DEPTH;
            if to < next || to - next + 1 < self.index_init_min() {
                continue;
            }
            let mark = Mark::set(&self.ixbulk.tapping, c)?;
            let tap = Tap::new(&dir, ix, params, next, to, self.ixbulk.reread()).ok()?;
            self.set_progress(c, |p| {
                p.index = name.to_string();
                p.extract = PhaseProgress { state: 1, at: 0, of: upto as u64, unit: "blocks", note: "read together with the init build (one read for all)".into() };
                p.pass = PhaseProgress { state: 0, at: 0, of: (to - next + 1) as u64, unit: "blocks", note: String::new() };
            });
            return Some((tap, mark));
        }
        None
    }

    /// The stream a cut-short step 1 was writing (recorded at its checkpoint `h`), opened again
    /// to go on from `h + 1`: only while the index still waits at the same height and no other
    /// read writes its stream. None: the stream's folder goes, the index builds its own later.
    pub(crate) fn index_init_tap_resume<'p>(&self, params: &'p ChainParams, name: &str, from: u32, to: u32, slim: bool, h: u32, upto: u32) -> Option<(Tap<'p>, Mark<'_, u16>)> {
        let c = params.chain_no;
        let drop_dir = || {
            if let Some(dir) = self.ixbulk.dirs.lock().unwrap().get(&c) {
                if read_meta(dir).is_none() && !self.ixbulk.tapping.lock().unwrap().contains(&c) && !self.ixbulk.extracting.lock().unwrap().contains(&c) {
                    let _ = std::fs::remove_dir_all(dir);
                }
            }
        };
        if self.ixbulk.extracting.lock().unwrap().contains(&c) || self.ixbulk.is_active(c, name) {
            return None;
        }
        let Ok(Ok((ix, dir, next, _))) = self.bulk_span(params, name) else {
            drop_dir();
            return None;
        };
        if next != from || read_meta(&dir).is_some() {
            drop_dir();
            return None;
        }
        let mark = Mark::set(&self.ixbulk.tapping, c)?;
        let tap = match Tap::reopen(&dir, ix, params, from, to, slim, h) {
            Ok(t) => t,
            Err(_) => {
                drop(mark);
                drop_dir();
                return None;
            }
        };
        self.set_progress(c, |p| {
            p.index = name.to_string();
            p.extract = PhaseProgress { state: 1, at: h as u64, of: upto as u64, unit: "blocks", note: "read together with the address build (one read for both)".into() };
            p.pass = PhaseProgress { state: 0, at: 0, of: (to - from + 1) as u64, unit: "blocks", note: String::new() };
        });
        Some((tap, mark))
    }

    /// The tap's read moved on (the address build's step 1), or ended.
    pub(crate) fn index_init_tap_progress(&self, c: u16, done: u64, finished: Option<bool>) {
        let mut m = self.ixbulk.progress.lock().unwrap();
        match finished {
            None => {
                if let Some(p) = m.get_mut(&c) {
                    p.extract.at = done.min(p.extract.of);
                }
            }
            Some(true) => {
                if let Some(p) = m.get_mut(&c) {
                    p.extract.at = p.extract.of;
                    p.extract.state = 2;
                }
            }
            Some(false) => {
                m.remove(&c);
            }
        }
    }

    /// [`ChainDb::ix_values_build`] with its notes handed on from the calling thread (and as the pass's progress).
    #[allow(clippy::too_many_arguments)]
    fn values_build_noted(&self, params: &ChainParams, name: &str, dir: &Path, from: u32, to: u32, mem_mb: u64, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Option<crate::ixvalues::Made>> {
        let c = params.chain_no;
        let notes = Mutex::new(Vec::<String>::new());
        let push = |s: String| notes.lock().unwrap().push(s);
        let r = std::thread::scope(|sc| {
            let h = sc.spawn(|| self.ix_values_build(params, dir, from, to, mem_mb, stop, &push));
            loop {
                let fin = h.is_finished();
                for n in notes.lock().unwrap().drain(..) {
                    self.set_progress(c, |p| p.pass.note = n.clone());
                    note(format!("index init · {name}: {n}"));
                }
                if fin {
                    break;
                }
                std::thread::sleep(Duration::from_millis(if cfg!(test) { 1 } else { 500 }));
            }
            h.join().unwrap_or_else(|_| Err(err("the spent values' join panicked")))
        });
        if let Ok(Some(m)) = &r {
            let line = format!("index init · {name}: spent values of blocks {from}..={to} joined: {} spends, {} given their value", m.spends, m.joined);
            eprintln!("{} {line}", params.name);
            let _ = self.init_add_timing(c, &line);
        }
        r
    }

    /// The build's own read of the stored blocks `from..=to` into a stream. False when stopped.
    #[allow(clippy::too_many_arguments)]
    fn index_init_extract(&self, params: &ChainParams, ix: Arc<dyn Indexer>, dir: &Path, from: u32, to: u32, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<bool> {
        let c = params.chain_no;
        let Some(_mark) = Mark::set(&self.ixbulk.extracting, c) else { return Err(err("another read for this chain's index build is running")) };
        let t0 = Instant::now();
        let name = ix.name();
        let tap = Tap::new(dir, ix, params, from, to, self.ixbulk.reread())?;
        let span = (to - from + 1) as u64;
        self.set_progress(c, |p| {
            p.index = name.to_string();
            p.extract = PhaseProgress { state: 1, at: 0, of: span, unit: "blocks", note: String::new() };
            p.pass = PhaseProgress { state: 0, at: 0, of: span, unit: "blocks", note: String::new() };
        });
        let notes = Mutex::new(Vec::<String>::new());
        let progress = |done: u64, now: &[u32]| {
            self.set_progress(c, |p| p.extract.at = done.min(span));
            let now: Vec<String> = now.iter().map(|h| h.to_string()).collect();
            notes.lock().unwrap().push(format!("index init · extract: reading the stored blocks ({} of {span}; threads at {})", done.min(span), now.join(", ")));
        };
        let each = |st: &mut TapState, h: u32, b: u32, txs: &[(u32, Vec<u8>)]| -> Result<()> {
            tap.begin(st, h, b)?;
            for (p, raw) in txs {
                // The coinbase (always a block's first transaction) is not even parsed, unless the index reads
                // coinbases ([`Bulk::coinbase`]).
                if *p == 0 && !tap.wants_coinbase() {
                    continue;
                }
                let tx = Tx::parse_with(raw, &params.format).map_err(|e| err(e.to_string()))?;
                tap.tx(st, *p, &tx);
            }
            Ok(())
        };
        let done = |mut st: TapState| tap.done(&mut st);
        let read = std::thread::scope(|sc| {
            let h = sc.spawn(|| crate::ixinit::read_blocks(self, params, from, to, stop, &progress, TapState::default, &each, &done));
            loop {
                let fin = h.is_finished();
                for n in notes.lock().unwrap().drain(..) {
                    note(n);
                }
                if fin {
                    break;
                }
                std::thread::sleep(Duration::from_millis(if cfg!(test) { 1 } else { 500 }));
            }
            h.join().unwrap()
        });
        match read {
            Ok(true) => {
                tap.finish()?;
                self.set_progress(c, |p| {
                    p.extract.at = span;
                    p.extract.state = 2;
                });
                let line = format!("index init · extract ({name}): {span} blocks in {:.1}s", t0.elapsed().as_secs_f64());
                eprintln!("{} {line}", params.name);
                let _ = self.init_add_timing(c, &line);
                Ok(true)
            }
            Ok(false) => {
                tap.discard();
                self.ixbulk.progress.lock().unwrap().remove(&c);
                Ok(false)
            }
            Err(e) => {
                tap.discard();
                self.ixbulk.progress.lock().unwrap().remove(&c);
                Err(e)
            }
        }
    }

    /// The live set: per fingerprint, how many rows the index's live table has for coins of it.
    fn live_set(&self, c: u16, table: &str, limit: u64, stop: &AtomicBool) -> Result<Option<Live>> {
        let mut live = Live::new(limit);
        let pre = c.to_be_bytes();
        let mut stopped = false;
        self.store(c).read(|r| {
            let mut n = 0u64;
            r.for_each_prefix(table, &pre, |k, _| {
                if k.len() >= 38 {
                    live.inc(fp(&k[2..34], be_u32(k, 34)));
                }
                n += 1;
                if n.is_multiple_of(1 << 16) && stop.load(Ordering::Relaxed) {
                    stopped = true;
                    return Ok(false);
                }
                Ok(true)
            })
        })?;
        Ok((!stopped).then_some(live))
    }

    /// Build index `name` of a chain in bulk as far as it can be now: the read of the stored
    /// blocks when no stream waits, then the pass to the settled height. Returns when that is
    /// done, when stopped, or at once when there is nothing to do or something to wait for.
    /// `budget`: how long the pass reads under one snapshot of the store before it takes a new
    /// one (its writes come when its memory is full, every 15 minutes, on a stop and at the end).
    #[allow(clippy::too_many_arguments)]
    pub fn index_init_run(&self, params: &ChainParams, name: &str, force: bool, alone: bool, budget: Duration, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Ran> {
        let c = params.chain_no;
        let (from, to) = match self.index_init_plan(params, name, force, alone)? {
            // Only a direct build's files are left to write.
            Plan::Pass { from, to } if from > to => {
                let Some(_mark) = Mark::set(&self.ixbulk.active, (c, name.to_string())) else { return Err(err("this index's bulk build is already running")) };
                let r = self.ord_direct_finish(params, name, stop, note);
                if !matches!(r, Ok(false)) {
                    self.ixbulk.progress.lock().unwrap().remove(&c);
                    self.set_direct_progress(c, "ord", None);
                }
                return r.map(|done| if done { Ran::Done { blocks: 0 } } else { Ran::Stopped });
            }
            Plan::Pass { from, to } => (from, to),
            Plan::Extract { from, to } => {
                let (ix, dir, ..) = self.bulk_span(params, name)?.map_err(err)?;
                if !self.index_init_extract(params, ix, &dir, from, to, stop, note)? {
                    return Ok(Ran::Stopped);
                }
                (from, to)
            }
            other => {
                if matches!(other, Plan::Walk(_)) && !self.ixbulk.tapping.lock().unwrap().contains(&c) {
                    self.ixbulk.progress.lock().unwrap().remove(&c);
                }
                return Ok(Ran::Not(other));
            }
        };
        let r = self.index_init_pass(params, name, from, to, budget, stop, note);
        if !matches!(r, Ok(Ran::Stopped)) {
            self.ixbulk.progress.lock().unwrap().remove(&c);
            self.set_direct_progress(c, "ord", None);
        }
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn index_init_pass(&self, params: &ChainParams, name: &str, from: u32, to: u32, budget: Duration, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Ran> {
        let c = params.chain_no;
        let (ix, dir, ..) = self.bulk_span(params, name)?.map_err(err)?;
        let bulk = ix.bulk().ok_or_else(|| err("not a bulk index"))?;
        let Some(_mark) = Mark::set(&self.ixbulk.active, (c, name.to_string())) else { return Err(err("this index's bulk build is already running")) };
        // What a restart goes on from: the heights already done count as done.
        let first = read_meta(&dir).map(|m| m.from).unwrap_or(from).min(from);
        let whole = (to - first + 1) as u64;
        self.set_progress(c, |p| {
            p.index = name.to_string();
            if p.extract.state != 2 {
                p.extract = PhaseProgress { state: 2, at: whole, of: whole, unit: "blocks", note: String::new() };
            }
            p.pass = PhaseProgress { state: 1, at: (from.max(first) - first) as u64, of: whole, unit: "blocks", note: "reading the coins that carry rows".into() };
        });
        let t0 = Instant::now();
        let key = k_state(c, &format!("ix:{name}"));
        let next = || -> Result<u32> { Ok(self.indexed_to(c, name)?.map(|a| a + 1).unwrap_or(ix.start_height(params))) };
        // Memory: half for the rows not yet written (the overlay), half for the live set.
        let budget_mb: u64 = self.ixbulk.mem_mb.load(Ordering::Relaxed).checked_sub(1).unwrap_or_else(|| {
            std::env::var("ARCADE_INIT_INDEX_MB").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| mem_total_mb() / 4)
        });
        let live_max = ((budget_mb << 19) / LIVE_BYTES).max(1 << 20);
        // The live set as of the index's height. The walk stands back from here on (the mark
        // above), but a batch of it begun before may still land: read again until nothing moved.
        note(format!("index init · {name}: reading the coins that carry rows"));
        let (from, mut live) = loop {
            let at = next()?;
            // As the last write left it, when it saved the set (a start after a stop), else read whole.
            let live = match load_live(&dir.join(LIVE_FILE), &resume_tag(name, at), live_max) {
                Some(l) => {
                    note(format!("index init · {name}: the coins that carry rows, as its last write saved them"));
                    l
                }
                None => match self.live_set(c, bulk.live_table(), live_max, stop)? {
                    Some(l) => l,
                    None => return Ok(Ran::Stopped),
                },
            };
            if next()? == at {
                break (at, live);
            }
        };
        if from > to {
            let _ = std::fs::remove_dir_all(&dir);
            if !self.ord_direct_finish(params, name, stop, note)? {
                return Ok(Ran::Stopped);
            }
            return Ok(Ran::Done { blocks: 0 });
        }
        // An index that reads whole blocks with every input's spent value (Bitcoin-kind ord): on a
        // file bigger than memory those are joined ahead from sorted runs (crate::ixvalues), the
        // blocks read in order, instead of one or two reads at random per input in the pass.
        let whole_values = bulk.whole_values(params);
        let mut values = None;
        // A values file already joined is used whatever the memory check says now (another reader's Streaming
        // guard makes the file read ahead, and the check would say "fits").
        if whole_values {
            values = crate::ixvalues::Values::open(&dir, from, to);
        }
        if whole_values && values.is_none() && self.ixbulk.values_join(|| self.store(c).reads_at_random()) {
            {
                let line = format!("index init · {name}: joining the spent values of blocks {from}..={to} ahead of the pass (the blocks read in order, not each value at random)");
                eprintln!("{} {line}", params.name);
                note(line);
                match self.values_build_noted(params, name, &dir, from, to, budget_mb, stop, note) {
                    Ok(Some(_)) => values = crate::ixvalues::Values::open(&dir, from, to),
                    Ok(None) => return Ok(Ran::Stopped),
                    Err(e) => {
                        let line = format!("index init · {name}: the spent values could not be joined ({e}): each is looked up in the pass");
                        eprintln!("{} {line}", params.name);
                        let _ = self.init_add_timing(c, &line);
                    }
                }
            }
        }
        // With the values joined, the pass's reads are whole blocks in height order: the file
        // reads ahead while it runs (arcade_store::Streaming).
        let _streaming = if values.is_some() { self.streaming(c) } else { None };
        // Index files written directly (crate::ixdirect): the settled tables' rows go to sorted
        // run files at each write, and are read from there by the index's own code.
        let direct = self.ord_direct_open(params, name, self.indexed_to(c, name)?.is_none())?;
        let dkey = k_state(c, &crate::ixdirect::direct_state_name(name));
        if direct.is_some() {
            self.set_direct_progress(c, "ord", Some(PhaseProgress { state: 0, at: 0, of: (to - first + 1) as u64, unit: "blocks", note: String::new() }));
        }
        let span = (to - from + 1) as u64;
        // One write holds the chain's writer for as long as it takes: at most FLUSH_MB of rows a write
        // (ARCADE_INDEX_INIT_FLUSH_MB), whatever the memory allows.
        let flush_mb: u64 = std::env::var("ARCADE_INDEX_INIT_FLUSH_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(FLUSH_MB);
        // With a write behind the pass two overlays are held at once (the one written, the one
        // filling): each gets half the room one had.
        let write_behind = std::env::var("ARCADE_INDEX_INIT_WRITE_BEHIND").map(|v| v != "0").unwrap_or(true);
        let over_max = ((if write_behind { budget_mb << 18 } else { budget_mb << 19 }).min(flush_mb << 20)) as usize;
        let mut stream = Stream::open(&dir)?;
        let journals = ix.journals();
        // Journal files (crate::jfiles): what they hold from this height on was written by a
        // build that stopped before its save, and goes; the build writes those heights again.
        let jdir = self.journal_dir(c);
        for (family, _) in &journals {
            let n = crate::jfiles::truncate_from(&jdir, *family, from)?;
            if n > 0 {
                eprintln!("{} index init · {name}: dropped {n} journal records (family {family}) written after the last save", params.name);
            }
        }
        // The journal records go to those files instead of `core.v1.journal`: taken out of the
        // overlay after each stretch of blocks, on disk (synced) at each save before its MDBX
        // write, so the index's height never covers a record that is not on disk.
        let jfiles_on = crate::jfiles::on();
        let jwriter = std::cell::RefCell::new(crate::jfiles::Writer::new(&jdir));
        let drain_journals = |over: &Overlay| -> Result<()> {
            if !jfiles_on {
                return Ok(());
            }
            let mut jw = jwriter.borrow_mut();
            for (k, v) in over.take_table(JOURNAL) {
                let v = v.ok_or_else(|| err("a journal record deleted in a bulk build"))?;
                if k.len() != 7 || k[..2] != c.to_be_bytes() {
                    return Err(err("a journal row of another shape"));
                }
                jw.add(k[2], be_u32(&k, 3), &v)?;
            }
            Ok(())
        };
        // Rows go to memory first and to the store in key order, many blocks at a time. What the
        // store already holds of the index's tables is tracked by a filter of its keys (nothing,
        // in a build from the index's first block), so a row that is not there is not looked for
        // there (but for the filter's false hits): without it every new row costs a read of the
        // store, at random. The filters get a quarter of the memory; past it they fill up and
        // their false hits grow (undo::KeyFilter).
        let over = Overlay::new();
        over.set_track_room((budget_mb << 18) as usize);
        let have = self.tables_in(c)?;
        let live_table = bulk.live_table();
        // A start after a write that saved the filters takes them back (they know every key the
        // store had then); else every stored key is read once.
        let loaded = over.load_filters(&dir.join(FILTERS_FILE), &resume_tag(name, from));
        note(format!("index init · {name}: {}", if loaded { "the key filters, as its last write saved them" } else { "reading the keys the index already has" }));
        // Each filter is sized from its table's rows (all chains'), scaled down when they would
        // take more than the room together (3 bytes a key); a filter grows when it fills.
        let mut counts = Vec::new();
        for t in ix.tables().into_iter().filter(|_| !loaded) {
            counts.push(if have.contains(t.name) { self.store(c).count(t.name)? } else { 0 });
        }
        let keys: u64 = ix.tables().iter().zip(&counts).map(|(t, n)| if t.name == live_table { 2 * n } else { *n }).sum();
        let scale = ((budget_mb << 18) as f64 / (keys.max(1) * 3) as f64).min(1.0);
        for (t, n) in ix.tables().iter().zip(counts) {
            let expect = (n as f64 * scale) as u64;
            over.track(t.name, expect);
            if t.name == live_table {
                over.track_prefix(t.name, 38, expect);
            }
            let mut stopped = false;
            if have.contains(t.name) {
                let mut seen = 0u64;
                self.store(c).read(|r| {
                    r.for_each_prefix(t.name, &c.to_be_bytes(), |k, _| {
                        over.add_stored(t.name, k);
                        seen += 1;
                        if seen.is_multiple_of(1 << 16) && stop.load(Ordering::Relaxed) {
                            stopped = true;
                            return Ok(false);
                        }
                        Ok(true)
                    })
                })?;
            }
            if stopped {
                return Ok(Ran::Stopped);
            }
        }
        let mut filled = false;
        let (ran0, values0) = self.index_init_counts();
        let mut h = from;
        // The first height the store's rows don't hold yet (the overlay holds it and those after).
        let mut stored = from;
        let mut batches = 0u32;
        let mut matter_txs = 0u64;
        let reread = self.ixbulk.reread();
        let reread0 = self.index_init_reread_count();
        let (joined0, looked0) = self.index_init_value_counts();
        let misses0 = self.index_init_store_misses();
        let runs0 = crate::ixdirect::RUN_READS.load(Ordering::Relaxed);
        let (flushes, flushed_rows) = (std::cell::Cell::new(0u32), std::cell::Cell::new(0u64));
        // Time writing (and of it, cutting the index files' runs); cells: the note reads them between writes.
        // The last write's figures (its line), for the note.
        let last_write = std::cell::RefCell::new(String::new());
        let (flush_secs, cut_secs, pre_secs) = (std::cell::Cell::new(0f64), std::cell::Cell::new(0f64), std::cell::Cell::new(0f64));
        // Time the pass stood waiting for a write behind it to land.
        let behind_wait = std::cell::Cell::new(0f64);
        // Since the last write: microseconds looking up spent values, and reading the stream (the per-table line).
        let (value_us, stream_us) = (std::cell::Cell::new(0u64), std::cell::Cell::new(0u64));
        // Spent values the pass found read ahead (below), since the last write.
        let ahead_used = std::cell::Cell::new(0u64);
        // Live-table rows (and the rows they lead to) read ahead of the pass, since the last write.
        let warmed = std::sync::atomic::AtomicU64::new(0);
        // Threads reading ahead the pages a write touches (crate::undo::prefetch); 0 or 1: none.
        let prefetch_threads: usize = std::env::var("ARCADE_INDEX_INIT_PREFETCH").ok().and_then(|v| v.parse().ok()).unwrap_or(PREFETCH_THREADS);
        let mut last_flush = Instant::now();
        // How often a write is made whatever the memory holds (ARCADE_INDEX_INIT_CHECKPOINT_MIN, default 15): on a
        // hard drive each write costs about one random page per row until a batch holds as many rows as the
        // tables have pages, so fewer, larger writes cost far less a row.
        let checkpoint = std::env::var("ARCADE_INDEX_INIT_CHECKPOINT_MIN").ok().and_then(|v| v.parse::<u64>().ok()).map(|m| Duration::from_secs(m.max(1) * 60)).unwrap_or(CHECKPOINT);
        // What the pass's time and reads go to (its note, so a running pass can be measured).
        let (mut waited, mut gets, mut scans) = (0f64, 0u64, 0u64);
        let ws = self.wstore(c)?;
        let start_h = ix.start_height(params);
        // The first height the last write begun leaves unwritten (`stored` once it has landed).
        let mut queued = from;
        // Set a write going: the overlay's rows (blocks `queued`..`next`) taken out of it in
        // key order (the settled tables' to the index files first), and the resume files as of
        // `next` written beside the ones in use, put in their place once the write has landed.
        let begin = |over: &Overlay, next: u32, note: &mut dyn FnMut(String), live: &Live, queued: &mut u32| -> Result<Option<WriteJob>> {
            if next == *queued {
                return Ok(None);
            }
            let t = Instant::now();
            drain_journals(over)?;
            jwriter.borrow_mut().sync()?;
            let was = *queued;
            let ahead = if prefetch_threads > 1 { format!(", its pages read ahead by {prefetch_threads} threads") } else { String::new() };
            note(format!("index init · {name}: writing blocks {was}..={} to the tables in key order (about {} MB of rows){ahead}", next - 1, over.bytes() >> 20));
            let tc = Instant::now();
            let dstate = match &direct {
                Some(d) => Some(d.cut(over)?),
                None => None,
            };
            cut_secs.set(cut_secs.get() + tc.elapsed().as_secs_f64());
            let rows = over.freeze();
            let tag = resume_tag(name, next);
            let saved = save_live(&dir.join(LIVE_NEXT), &tag, live).and_then(|_| over.save_filters(&dir.join(FILTERS_NEXT), &tag));
            if let Err(e) = &saved {
                eprintln!("{} index init · {name}: the resume files were not written: {e}", params.name);
            }
            *queued = next;
            Ok(Some(WriteJob { rows, dstate, was, next, prep_secs: t.elapsed().as_secs_f64(), saved: saved.is_ok() }))
        };
        // The write itself: one write transaction, every table in key order, with the index's
        // height. Runs here or in a thread of its own (it touches nothing of the pass's).
        let run_write = |rows: &Frozen, dstate: Option<&[u8]>, was: u32, next: u32| -> Result<WriteOut> {
            // The pages the write touches are read ahead from many threads while it runs (the
            // write follows them in key order, the read-ahead runs ahead of it from 32 points at
            // once); they only read the store as it was, and stop when the write is done.
            let keys = if prefetch_threads > 1 { crate::undo::frozen_keys(rows) } else { Vec::new() };
            let (ops0, faults0) = (ws.page_ops(), thread_majflt());
            let tw = Instant::now();
            let ahead_done = std::sync::atomic::AtomicBool::new(false);
            let (n, ahead_secs) = std::thread::scope(|sc| {
                let ahead = (prefetch_threads > 1).then(|| {
                    let (ws, keys, done) = (&ws, &keys, &ahead_done);
                    sc.spawn(move || {
                        let tp = Instant::now();
                        crate::undo::prefetch(ws, keys, prefetch_threads, Some(done));
                        tp.elapsed().as_secs_f64()
                    })
                });
                let n = ws.write(|w| {
                    if let Some(s) = dstate {
                        w.put(STATE, &dkey, s)?;
                    }
                    // The index is where this pass left it (nothing else may write it meanwhile).
                    let at = w.get(STATE, &key)?.map(|v| be_u32(&v, 0));
                    if at.map(|a| a + 1).unwrap_or(start_h) != was {
                        return Err(err(format!("the {name} index moved while its bulk build ran (at {at:?}, expected to write block {was} next)")));
                    }
                    crate::undo::write_frozen(rows, w)
                });
                ahead_done.store(true, Ordering::Relaxed);
                (n, ahead.map(|h| h.join().unwrap_or(0.0)).unwrap_or(0.0))
            });
            let n = n?;
            let secs = tw.elapsed().as_secs_f64();
            let line = match (ops0, ws.page_ops()) {
                (Some(a), Some(b)) => {
                    let d = b.since(&a);
                    Some(format!(
                        "index init · {name}: write of blocks {was}..={}: {n} rows in {secs:.0}s; pages: {} new, {} copied, {} split, {} spilled, {} read back in, {} prefaulted; {} page faults read from disk",
                        next - 1,
                        d.newly,
                        d.cow,
                        d.split,
                        d.spill,
                        d.unspill,
                        d.prefault,
                        thread_majflt().saturating_sub(faults0)
                    ))
                }
                _ => None,
            };
            Ok(WriteOut { rows: n, secs, ahead_secs, line })
        };
        // A write has landed: the store has its rows, and a later start takes back its resume files.
        let finish = |over: &Overlay, job: WriteJob, out: WriteOut, stored: &mut u32| {
            over.thaw();
            pre_secs.set(pre_secs.get() + out.ahead_secs);
            if let Some(line) = out.line {
                eprintln!("{} {line}", params.name);
                let reads: Vec<String> = over
                    .take_table_reads()
                    .iter()
                    .map(|(t, n)| format!("{t} {}/{} gets {:.0}s, {}/{} scans {:.0}s, {} below {:.0}s", n[1], n[0], n[4] as f64 / 1e6, n[3], n[2], n[5] as f64 / 1e6, n[6], n[7] as f64 / 1e6))
                    .collect();
                eprintln!(
                    "{} index init · {name}: since the last write: spent values looked up in {:.0}s ({} read ahead, {} rows warmed), the stream read in {:.0}s; store reads per table (found nothing/all): {}",
                    params.name,
                    value_us.replace(0) as f64 / 1e6,
                    ahead_used.replace(0),
                    warmed.swap(0, Ordering::Relaxed),
                    stream_us.replace(0) as f64 / 1e6,
                    reads.join("; ")
                );
                *last_write.borrow_mut() = line;
            }
            *stored = job.next;
            if job.saved {
                if let Err(e) = std::fs::rename(dir.join(LIVE_NEXT), dir.join(LIVE_FILE)).and_then(|_| std::fs::rename(dir.join(FILTERS_NEXT), dir.join(FILTERS_FILE))) {
                    eprintln!("{} index init · {name}: the resume files were not put in place: {e}", params.name);
                }
            }
            flushes.set(flushes.get() + 1);
            flushed_rows.set(flushed_rows.get() + out.rows);
            flush_secs.set(flush_secs.get() + job.prep_secs + out.secs);
        };
        // A write runs behind the pass (ARCADE_INDEX_INIT_WRITE_BEHIND, on unless "0"): the pass
        // reads on into the emptied overlay while the rows before go to the store from a thread
        // of their own, read from there until they land; the next write waits for it. On a hard
        // drive the write is most of the time, and the pass beside it reads little.
        let behind = write_behind;
        // Spent values read ahead (ARCADE_INDEX_INIT_VALUE_THREADS, default 32; 0 or 1: none): a second reader of the
        // stream runs a window of blocks ahead of the pass and looks up, from many threads at once, the values of the
        // coins the transactions that matter there spend (as the pass's live set has it when the window is read).
        // On a hard drive each is two reads at random (the transaction's place, its body): one at a time they are most
        // of the pass's time, many at once the drive serves several times as fast. A value not read ahead is looked
        // up as before.
        let value_threads: usize = std::env::var("ARCADE_INDEX_INIT_VALUE_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(VALUE_THREADS);
        let mut ahead_stream = if value_threads > 1 { Some(Stream::open(&dir)?) } else { None };
        let vals: std::cell::RefCell<HashMap<arcade_chain::OutPoint, u64>> = Default::default();
        // The heights read ahead so far (up to and with `ahead_to`); the window being read now starts at `ahead_from`.
        let (mut ahead_to, mut ahead_from) = (from.saturating_sub(1), 0u32);
        let exit = std::thread::scope(|sc| -> Result<Exit> {
            let mut pending: Option<(WriteJob, std::thread::ScopedJoinHandle<'_, Result<WriteOut>>)> = None;
            let mut reading: Option<std::thread::ScopedJoinHandle<'_, Vec<(arcade_chain::OutPoint, u64)>>> = None;
            // Take in the write behind the pass: waiting for it, or only once it has landed.
            macro_rules! land {
                ($wait:expr) => {
                    if pending.as_ref().is_some_and(|(_, j)| $wait || j.is_finished()) {
                        let (job, j) = pending.take().unwrap();
                        let tw = Instant::now();
                        let out = j.join().map_err(|_| err("the index write behind the pass panicked"))??;
                        behind_wait.set(behind_wait.get() + tw.elapsed().as_secs_f64());
                        finish(&over, job, out, &mut stored);
                    }
                };
            }
            // Write everything up to `next`, here and now.
            macro_rules! write_now {
                ($next:expr) => {
                    land!(true);
                    if let Some(job) = begin(&over, $next, note, &live, &mut queued)? {
                        let out = run_write(&job.rows, job.dstate.as_deref(), job.was, job.next)?;
                        finish(&over, job, out, &mut stored);
                    }
                };
            }
            while h <= to {
                if stop.load(Ordering::Relaxed) {
                    if !self.ixbulk.crash_on_stop.load(Ordering::Relaxed) {
                        write_now!(h);
                    }
                    return Ok(Exit::Stopped);
                }
                // The window read ahead: taken in once read (waited for once the pass reaches it), the next one begun.
                if reading.as_ref().is_some_and(|j| j.is_finished() || h >= ahead_from) {
                    let tw = Instant::now();
                    let got = reading.take().unwrap().join().unwrap_or_default();
                    waited += tw.elapsed().as_secs_f64();
                    let mut v = vals.borrow_mut();
                    if v.len() > 4_000_000 {
                        v.clear();
                    }
                    v.extend(got);
                }
                if let Some(ahead) = ahead_stream.as_mut().filter(|_| reading.is_none() && ahead_to < to && ahead_to < h + VALUE_WINDOW / 2) {
                    let (a, b) = ((ahead_to + 1).max(h), to.min(h.max(ahead_to + 1) + VALUE_WINDOW - 1));
                    let mut ops: Vec<arcade_chain::OutPoint> = Vec::new();
                    // The live-table prefixes of the coins spent there that the live set holds: the pass scans
                    // them in the store (and reads the rows a find leads to); read here first, the pass finds
                    // their pages in memory.
                    let mut warm: Vec<Vec<u8>> = Vec::new();
                    for height in a..=b {
                        let (_, sn, bytes) = ahead.block(height)?;
                        let mut e = bytes.as_slice();
                        for _ in 0..sn {
                            let st = StreamTx::next(&mut e)?;
                            if st.slim && (st.cand || st.fps().any(|f| live.contains(f))) {
                                for (x, f) in st.ins.chunks_exact(36).zip(st.fps()) {
                                    let op = arcade_chain::OutPoint { txid: Hash256(x[..32].try_into().unwrap()), vout: u32::from_le_bytes(x[32..36].try_into().unwrap()) };
                                    if live.contains(f) {
                                        let mut k = c.to_be_bytes().to_vec();
                                        k.extend_from_slice(&op.txid.0);
                                        k.extend_from_slice(&op.vout.to_be_bytes());
                                        warm.push(k);
                                    }
                                    ops.push(op);
                                }
                            }
                        }
                    }
                    (ahead_from, ahead_to) = (a, b);
                    let per = ops.len().div_ceil(value_threads).max(1);
                    let wper = warm.len().div_ceil(value_threads).max(1);
                    let (warmed, live_table) = (&warmed, bulk.live_table());
                    reading = Some(sc.spawn(move || {
                        std::thread::scope(|s2| {
                            let mut wparts = warm.chunks(wper);
                            let parts: Vec<_> = ops
                                .chunks(per)
                                .map(|part| {
                                    let wpart = wparts.next().unwrap_or(&[]);
                                    s2.spawn(move || {
                                        let mut out = Vec::with_capacity(part.len());
                                        let _ = self.store(c).read(|r| {
                                            let mut n = 0u64;
                                            for prefix in wpart {
                                                for (key, _) in r.scan_prefix(live_table, prefix).unwrap_or_default() {
                                                    for (t, k) in bulk.warm_keys(c, &key) {
                                                        let _ = r.get(t, &k);
                                                        n += 1;
                                                    }
                                                    n += 1;
                                                }
                                            }
                                            warmed.fetch_add(n, Ordering::Relaxed);
                                            for op in part {
                                                if let Ok(v) = self.walk_value(r, params, op) {
                                                    out.push((*op, v));
                                                }
                                            }
                                            Ok(())
                                        });
                                        out
                                    })
                                })
                                .collect();
                            parts.into_iter().flat_map(|p| p.join().unwrap_or_default()).collect()
                        })
                    }));
                }
                let tw = Instant::now();
                crate::cpushare::pace();
                crate::pace::wait(c);
                waited += tw.elapsed().as_secs_f64();
                let t = Instant::now();
                // A stretch of blocks under one read snapshot (kept short: a long-lived snapshot
                // holds back the store's reuse of pages while the chain writes).
                let n = self.store(c).read(|r| {
                    let sealed = std::cell::RefCell::new(HashMap::new());
                    let mut n = 0u32;
                    while h + n <= to && n < READ_BLOCKS && (n == 0 || t.elapsed() < budget) && (n == 0 || over.bytes() < over_max) {
                        let height = h + n;
                        let hv = r.get(HEIGHT, &k_height(c, height))?.ok_or(StoreError::Corrupt { table: HEIGHT, why: "gap" })?;
                        let b = be_u32(&hv, 32);
                        let ts = Instant::now();
                        let (sb, sn, sbytes) = stream.block(height)?;
                        stream_us.set(stream_us.get() + ts.elapsed().as_micros() as u64);
                        if sb != b {
                            return Err(err(format!("block {height} is not the block the index build read (the chain changed below the settled height)")));
                        }
                        let mut txs: Vec<(u32, Tx)> = Vec::new();
                        // An index that reads whole blocks: the block, read once (when anything matters), and its
                        // record of joined values (read for every height, in order).
                        let body: std::cell::RefCell<Option<arcade_chain::Block>> = Default::default();
                        let load_body = || -> Result<()> {
                            if body.borrow().is_none() {
                                *body.borrow_mut() = Some(self.walk_block_body(r, params, &hv)?);
                            }
                            Ok(())
                        };
                        let vrec = values.as_mut().and_then(|v| v.block(height));
                        // Coins made by this block's own mattering transactions: one of them may get
                        // rows the live set only learns of after the block (inscribed and sent on in
                        // the same block), so a spend of any of them matters too.
                        let mut made: HashSet<u64> = HashSet::new();
                        let mut entries = sbytes.as_slice();
                        for _ in 0..sn {
                            let st = StreamTx::next(&mut entries)?;
                            if !(st.cand || st.fps().any(|f| live.contains(f) || made.contains(&f))) {
                                continue;
                            }
                            // From the whole block the index reads anyway (when it is the one the stream
                            // was read from: the same coins spent); from the stream, cut down to what
                            // the index reads, while that is enough for it; else from its block.
                            let from_body = if whole_values {
                                load_body()?;
                                body.borrow().as_ref().and_then(|blk| blk.txs.get(st.pos as usize)).filter(|t| t.inputs.len() * st.width == st.ins.len() && t.inputs.iter().zip(st.fps()).all(|(i, f)| fp(&i.prevout.txid.0, i.prevout.vout) == f)).cloned()
                            } else {
                                None
                            };
                            let tx = if let Some(t) = from_body {
                                t
                            } else if st.slim && !reread && bulk.whole_from(params).is_none_or(|f| height < f) {
                                st.tx()?
                            } else {
                                let raw = r.get(BLOCK_TX, &k_block_tx(c, b, st.pos))?.ok_or_else(|| err(format!("block {height}: a transaction the index build read is gone")))?;
                                // A pruned block's from its sealed copy, or fetched and checked against our header.
                                let raw = self.tx_body(params, b, st.pos, raw)?;
                                self.ixbulk.reread_txs.fetch_add(1, Ordering::Relaxed);
                                Tx::parse_with(&raw, &params.format).map_err(|e| err(e.to_string()))?
                            };
                            made.extend((0..tx.outputs.len() as u32).map(|v| fp(&tx.txid.0, v)));
                            txs.push((st.pos, tx));
                        }
                        matter_txs += txs.len() as u64;
                        self.ixbulk.ran.fetch_add(txs.len() as u64, Ordering::Relaxed);
                        let l = Logged::over(r, &over).with_below(direct.as_ref().map(|d| d as &dyn crate::undo::Below));
                        let value = |op: &arcade_chain::OutPoint| {
                            self.ixbulk.values.fetch_add(1, Ordering::Relaxed);
                            if let Some(v) = vals.borrow_mut().remove(op) {
                                ahead_used.set(ahead_used.get() + 1);
                                return Ok(v);
                            }
                            let tv = Instant::now();
                            let v = self.walk_value(r, params, op);
                            value_us.set(value_us.get() + tv.elapsed().as_micros() as u64);
                            v
                        };
                        let whole_block = || self.walk_block(r, params, &hv, &mut sealed.borrow_mut());
                        let block_values = || -> Result<(arcade_chain::Block, Vec<Vec<u64>>)> {
                            load_body()?;
                            let blk = body.borrow_mut().take().ok_or_else(|| err("the block was not read"))?;
                            if let Some(v) = vrec.as_ref().and_then(|rec| crate::ixvalues::fit(&blk, rec)) {
                                self.ixbulk.joined_values.fetch_add(v.iter().map(|x| x.len() as u64).sum(), Ordering::Relaxed);
                                return Ok((blk, v));
                            }
                            let tv = Instant::now();
                            let pv = self.walk_prevouts(r, params, &blk, &mut sealed.borrow_mut())?;
                            value_us.set(value_us.get() + tv.elapsed().as_micros() as u64);
                            self.ixbulk.looked_values.fetch_add(pv.iter().map(|x| x.len() as u64).sum(), Ordering::Relaxed);
                            Ok((blk, pv.into_iter().map(|x| x.into_iter().map(|p| p.value).collect()).collect()))
                        };
                        bulk.connect_sparse(&SparseCtx { l: &l, params, height, hash: Hash256(hv[..32].try_into().unwrap()), txs: &txs, value: &value, whole: &whole_block, values: &block_values })?;
                        for (family, tables) in &journals {
                            crate::journal::write(&l, c, *family, tables, height, 0)?;
                        }
                        l.put(STATE, &key, &height.to_be_bytes())?;
                        // The live set follows the rows this block added and took away.
                        let table = bulk.live_table();
                        l.each_come_or_gone(|t, k, was| {
                            if t == table && k.len() >= 38 {
                                let f = fp(&k[2..34], be_u32(k, 34));
                                if was {
                                    live.dec(f);
                                } else {
                                    live.inc(f);
                                }
                            }
                        });
                        n += 1;
                    }
                    Ok(n)
                })?;
                h += n;
                batches += 1;
                drain_journals(&over)?;
                land!(false);
                self.ixbulk.store_misses.fetch_add(over.take_misses(), Ordering::Relaxed);
                let (g, sc2) = over.take_reads();
                gets += g;
                scans += sc2;
                self.set_progress(c, |p| {
                    p.pass.at = (h - first) as u64;
                    p.pass.note = format!(
                        "{} coins carry rows · {} blocks written, {} MB of rows in memory · {} run-file reads",
                        live.len(),
                        stored - from,
                        over.bytes() >> 20,
                        crate::ixdirect::RUN_READS.load(Ordering::Relaxed) - runs0
                    );
                });
                note(format!(
                    "index init · {name}: block {} of {to} ({} coins carry rows, {} MB of rows in memory{}) · since its start: {} store gets ({} found nothing), {} store scans, {} spent values looked up, {} run-file reads, {} read from their blocks again, {}; {:.0}s waiting for the drive or CPU, {:.0}s writing ({:.0}s of it cutting index-file runs; pages read ahead for {:.0}s beside it; the pass waited {:.0}s for writes behind it){}",
                    h - 1,
                    live.len(),
                    over.bytes() >> 20,
                    if pending.is_some() { format!(", blocks {stored}..={} being written behind it", queued - 1) } else { String::new() },
                    gets,
                    self.index_init_store_misses() - misses0,
                    scans,
                    self.index_init_counts().1 - values0,
                    crate::ixdirect::RUN_READS.load(Ordering::Relaxed) - runs0,
                    self.index_init_reread_count() - reread0,
                    {
                        let (j, k) = self.index_init_value_counts();
                        format!("whole blocks' spent values: {} from the joined file, {} looked up one by one", j - joined0, k - looked0)
                    },
                    waited,
                    flush_secs.get(),
                    cut_secs.get(),
                    pre_secs.get(),
                    behind_wait.get(),
                    last_write.borrow().split_once(": write of").map(|(_, w)| format!(" · last write of{w}")).unwrap_or_default()
                ));
                if h > to || over.bytes() >= over_max || last_flush.elapsed() >= checkpoint {
                    if behind && h <= to {
                        land!(true);
                        if let Some(job) = begin(&over, h, note, &live, &mut queued)? {
                            let (rows, d, was, next) = (job.rows.clone(), job.dstate.clone(), job.was, job.next);
                            let rw = &run_write;
                            pending = Some((job, sc.spawn(move || rw(&rows, d.as_deref(), was, next))));
                        }
                    } else {
                        write_now!(h);
                    }
                    last_flush = Instant::now();
                    // Data waiting to be sealed is at its limit (the seal flow): wait here,
                    // right after a save (landed first), until sealing has brought it down. Nothing in memory is lost.
                    if h <= to && index_hold(c).is_some() {
                        land!(true);
                        let mut held = false;
                        while !stop.load(Ordering::Relaxed) {
                            let Some(why) = index_hold(c) else { break };
                            if !held {
                                note(format!("index init · {name}: waiting at block {}: {why}", h - 1));
                                eprintln!("{} index init · {name}: waiting at block {}: {why}", params.name, h - 1);
                                held = true;
                            }
                            std::thread::sleep(Duration::from_secs(5));
                        }
                        last_flush = Instant::now();
                    }
                    if !filled && over.tracking_full() {
                        filled = true;
                        let line = format!(
                            "index init · {name}: from block {h} the key filters are full ({} MB, a quarter of ARCADE_INIT_INDEX_MB, {budget_mb}): their false hits, a store read each, grow from here",
                            over.tracking_bytes() >> 20
                        );
                        eprintln!("{} {line}", params.name);
                        let _ = self.init_add_timing(c, &line);
                    }
                }
                if live.len() as u64 > live_max && h <= to {
                    // The set no longer fits its memory: the walk takes over from here (it needs none).
                    write_now!(h);
                    return Ok(Exit::GaveUp);
                }
                let sa = self.ixbulk.stop_after_writes.load(Ordering::Relaxed);
                if sa > 0 && batches >= sa && h <= to {
                    if !self.ixbulk.crash_on_stop.load(Ordering::Relaxed) {
                        write_now!(h);
                    }
                    return Ok(Exit::Stopped);
                }
            }
            land!(true);
            Ok(Exit::Done)
        })?;
        match exit {
            Exit::Stopped => return Ok(Ran::Stopped),
            Exit::GaveUp => {
                self.ixbulk.gave_up.lock().unwrap().insert((c, name.to_string()));
                let line = format!("index init · {name}: stopped at block {} of {to}: {} coins carry rows ({} MB), more than ARCADE_INIT_INDEX_MB ({budget_mb}) holds; the walk goes on from there", h - 1, live.len(), live.bytes() >> 20);
                eprintln!("{} {line}", params.name);
                let _ = self.init_add_timing(c, &line);
                let _ = std::fs::remove_dir_all(&dir);
                drop(direct);
                if !self.ord_direct_finish(params, name, stop, note)? {
                    return Ok(Ran::Stopped);
                }
                return Ok(Ran::Done { blocks: (h - from) as u64 });
            }
            Exit::Done => {}
        }
        let _ = std::fs::remove_dir_all(&dir);
        drop(direct);
        self.set_progress(c, |p| {
            p.pass.at = p.pass.of;
            p.pass.state = 2;
        });
        if !self.ord_direct_finish(params, name, stop, note)? {
            return Ok(Ran::Stopped);
        }
        let (ran1, values1) = self.index_init_counts();
        let secs = t0.elapsed().as_secs_f64();
        let line = format!(
            "index init · {name} pass: blocks {from}..={to} ({span}) in {secs:.1}s ({:.0} blocks/s), {} transactions through the index ({matter_txs} that matter, {} read from their blocks again), {} spent values looked up, whole blocks' spent values: {} from the joined file, {} looked up one by one; {} coins carry rows; {} rows written in {} sorted write{} ({:.1}s); {} store reads found nothing (key filters: {} MB); {} run-file reads",
            span as f64 / secs.max(0.001), ran1 - ran0, self.index_init_reread_count() - reread0, values1 - values0, self.index_init_value_counts().0 - joined0, self.index_init_value_counts().1 - looked0, live.len(), flushed_rows.get(), flushes.get(), if flushes.get() == 1 { "" } else { "s" }, flush_secs.get(),
            self.index_init_store_misses() - misses0, over.tracking_bytes() >> 20, crate::ixdirect::RUN_READS.load(Ordering::Relaxed) - runs0
        );
        eprintln!("{} {line}", params.name);
        let _ = self.init_add_timing(c, &line);
        Ok(Ran::Done { blocks: span })
    }
}

/// This machine's memory in MB (4 GB when it can't be read).
fn mem_total_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|t| t.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok())))
        .map(|kb| kb / 1024)
        .unwrap_or(4096)
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    /// The live set a write saves comes back whole for its own tag only, and not at all when the
    /// file is cut short or changed.
    #[test]
    fn live_set_save_and_load() {
        let dir = std::env::temp_dir().join(format!("arcade-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LIVE_FILE);
        let model: HashMap<u64, u32> = (0..50_000u64).map(|i| (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) & FP_MASK, (i % 3) as u32 + 1 + if i % 9_000 == 0 { 300 } else { 0 })).collect();
        let mut live = Live::new(0);
        for (f, n) in &model {
            live.add(*f, *n);
        }
        save_live(&path, &resume_tag("ord.v1", 42), &live).unwrap();
        let back = load_live(&path, &resume_tag("ord.v1", 42), 0).expect("its own file");
        assert_eq!(back.iter().collect::<HashMap<u64, u32>>(), model);
        assert!(load_live(&path, &resume_tag("ord.v1", 43), 0).is_none());
        // A version 1 file (64-bit fingerprints) is not read.
        let mut v1 = std::fs::read(&path).unwrap();
        v1[6] = 1;
        let old = dir.join("resume.v1");
        std::fs::write(&old, &v1).unwrap();
        assert!(load_live(&old, &resume_tag("ord.v1", 42), 0).is_none());
        let mut bytes = std::fs::read(&path).unwrap();
        let n = bytes.len();
        bytes[n - 20] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(load_live(&path, &resume_tag("ord.v1", 42), 0).is_none());
        std::fs::write(&path, &bytes[..n - 30]).unwrap();
        assert!(load_live(&path, &resume_tag("ord.v1", 42), 0).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    fn rng(x: &mut u64) -> u64 {
        *x ^= *x << 13;
        *x ^= *x >> 7;
        *x ^= *x << 17;
        *x
    }

    fn same(live: &Live, model: &HashMap<u64, u32>) {
        assert_eq!(live.len(), model.len());
        assert_eq!(live.iter().collect::<HashMap<u64, u32>>(), *model);
        for (f, n) in model {
            assert_eq!(live.get(*f), *n);
        }
    }

    /// Random rows added and taken away, against a hash map: counts past a byte, growth, coins
    /// taken out (fingerprint 0 among them), and back to empty.
    #[test]
    fn live_matches_a_hash_map() {
        for limit in [0u64, 3_000, 100] {
            let mut live = Live::new(limit);
            let mut model: HashMap<u64, u32> = HashMap::new();
            let mut x = 0x1234_5678_9ABC_DEF1u64 ^ limit;
            // Few enough keys that they are met again, close enough that their probing overlaps.
            let key = |r: u64| match r % 4_000 {
                0 => 0,
                1 => FP_MASK,
                k if k < 40 => k,
                k => k.wrapping_mul(0x9E37_79B9_7F4A_7C15) & FP_MASK,
            };
            for op in 0..100_000u32 {
                let r = rng(&mut x);
                let f = key(r >> 8);
                // The first 40 keys get many rows (past 254 and back); more adds than takes at
                // first, more takes later.
                let add = if f < 40 { r % 100 < 70 } else { (r % 100) < if op < 60_000 { 60 } else { 35 } };
                if add {
                    live.inc(f);
                    *model.entry(f).or_insert(0) += 1;
                } else {
                    live.dec(f);
                    if let Some(n) = model.get_mut(&f) {
                        *n -= 1;
                        if *n == 0 {
                            model.remove(&f);
                        }
                    }
                }
                assert_eq!(live.contains(f), model.contains_key(&f));
                if op % 5_000 == 0 {
                    same(&live, &model);
                }
            }
            same(&live, &model);
            // One coin far past a byte, and back through it.
            for _ in 0..1_000 {
                live.inc(7);
                *model.entry(7).or_insert(0) += 1;
            }
            assert!(model[&7] > 254);
            same(&live, &model);
            // Everything out again.
            for (f, n) in model.clone() {
                for left in (0..n).rev() {
                    live.dec(f);
                    assert_eq!(live.get(f), left);
                }
                model.remove(&f);
                assert!(!live.contains(f));
            }
            same(&live, &model);
            assert_eq!(live.len(), 0);
            assert!(live.big.is_empty());
            live.dec(5);
            live.inc(0);
            assert!(live.contains(0) && live.len() == 1);
        }
    }

    /// A million coins take well under a hash map's memory: 6 bytes a slot, and with the most
    /// coins allowed known, no more than [`LIVE_BYTES`] each when that many are held.
    #[test]
    fn live_is_small() {
        let n = 1_000_000u64;
        let mut live = Live::new(n);
        let mut free = Live::new(0);
        let mut map: HashMap<u64, u32> = HashMap::new();
        for i in 0..n {
            let f = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) & FP_MASK;
            live.inc(f);
            free.inc(f);
            *map.entry(f).or_insert(0) += 1;
        }
        assert_eq!(live.len(), map.len());
        let per_coin = live.bytes() as f64 / live.len() as f64;
        assert!(per_coin <= LIVE_BYTES as f64, "{per_coin} bytes a coin");
        // The map: 12 bytes of entry padded to 16, and a control byte, per slot it holds.
        let map_bytes = map.capacity() * 17;
        assert!(live.bytes() * 3 < map_bytes, "{} against {map_bytes}", live.bytes());
        assert!(free.bytes() * 2 < map_bytes, "{} against {map_bytes}", free.bytes());
    }

    /// A stream entry of 8-byte fingerprints (ixstream2) and one of 5 (ixstream3) read as the
    /// same 40-bit fingerprints [`fp`] gives.
    #[test]
    fn old_and_new_fingerprint_entries_read_alike() {
        let coins: Vec<([u8; 32], u32)> = (0..50u8).map(|i| (std::array::from_fn(|j| (j as u8).wrapping_mul(31).wrapping_add(i.wrapping_mul(97)) ^ 0xA5), i as u32 * 3)).collect();
        // What ixstream2 wrote: all 64 bits of the mix.
        let fp64 = |t: &[u8; 32], v: u32| {
            let a = u64::from_le_bytes(t[..8].try_into().unwrap());
            let b = u64::from_le_bytes(t[8..16].try_into().unwrap());
            (a ^ b.rotate_left(29)).wrapping_add((v as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        };
        let entry = |flags: u8, width: usize| {
            let mut ins = Vec::new();
            for (t, v) in &coins {
                ins.extend_from_slice(&fp64(t, *v).to_le_bytes()[..width]);
            }
            let mut b = Vec::new();
            b.extend_from_slice(&9u32.to_le_bytes());
            b.push(flags);
            b.extend_from_slice(&(4 + ins.len() as u32).to_le_bytes());
            b.extend_from_slice(&(coins.len() as u32).to_le_bytes());
            b.extend_from_slice(&ins);
            b
        };
        let want: Vec<u64> = coins.iter().map(|(t, v)| fp(t, *v)).collect();
        assert!(want.iter().all(|f| *f <= FP_MASK));
        assert!(coins.iter().any(|(t, v)| fp64(t, *v) > FP_MASK));
        for (flags, width) in [(E_CAND, 8), (0, 8), (E_FP5, 5), (E_FP5 | E_CAND, 5)] {
            let bytes = entry(flags, width);
            let mut b = bytes.as_slice();
            let st = StreamTx::next(&mut b).unwrap();
            assert!(b.is_empty() && st.pos == 9 && !st.slim && st.cand == (flags & E_CAND != 0));
            assert_eq!(st.fps().collect::<Vec<u64>>(), want);
        }
    }

    /// A bulk index that reads coinbases or not ([`crate::indexer::Bulk::coinbase`]); a candidate is a transaction
    /// whose first output is an OP_RETURN.
    struct Reads(bool, bool);
    impl Indexer for Reads {
        fn name(&self) -> &'static str {
            "addon.reads"
        }
        fn tables(&self) -> Vec<arcade_store::TableDef> {
            Vec::new()
        }
        fn start_height(&self, _: &ChainParams) -> u32 {
            1
        }
        fn connect(&self, _: &crate::indexer::BlockCtx) -> Result<()> {
            Ok(())
        }
        fn bulk(&self) -> Option<&dyn crate::indexer::Bulk> {
            Some(self)
        }
    }
    impl crate::indexer::Bulk for Reads {
        fn candidate(&self, _: &ChainParams, tx: &Tx) -> bool {
            tx.outputs.first().is_some_and(|o| o.script_pubkey.first() == Some(&0x6a))
        }
        fn coinbase(&self, _: &ChainParams) -> bool {
            self.0
        }
        fn live_table(&self) -> &'static str {
            "addon.reads.out"
        }
        fn slim(&self, _: &ChainParams) -> bool {
            self.1
        }
        fn connect_sparse(&self, _: &SparseCtx) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_shared_read_writes_ords_stream_whichever_index_was_added_first() {
        assert_eq!(tap_order(vec!["dune.v2", "ord.v1"]), ["ord.v1", "dune.v2"]);
        assert_eq!(tap_order(vec!["ord.v1", "dune.v2"]), ["ord.v1", "dune.v2"]);
        assert_eq!(tap_order(vec!["dune.v2", "addon.b", "ord.v1", "addon.a"]), ["ord.v1", "dune.v2", "addon.b", "addon.a"]);
        assert_eq!(tap_order(vec!["dune.v2"]), ["dune.v2"]);
        assert!(tap_order(Vec::new()).is_empty());
    }

    /// The coinbase gets a stream entry only for an index that reads coinbases, and then only when it is a
    /// candidate; for every other index (ord) the stream is what it was before coinbases could be carried
    /// (2026-12-07: a dunestone in a coinbase was read by the walk and never by a bulk build).
    #[test]
    fn a_coinbase_is_in_the_stream_only_for_an_index_that_reads_coinbases() {
        use arcade_chain::{OutPoint, TxIn, TxOut};
        let tx = |prev: OutPoint, script: Vec<u8>, id: u8| Tx {
            version: 1,
            time: None,
            inputs: vec![TxIn { prevout: prev, script_sig: vec![3, 1, 2, 3], sequence: u32::MAX, witness: Vec::new() }],
            outputs: vec![TxOut { value: 0, script_pubkey: script }, TxOut { value: 5, script_pubkey: vec![0x51] }],
            lock_time: 0,
            txid: Hash256([id; 32]),
            raw: Vec::new(),
            hogex: false,
        };
        let null = OutPoint { txid: Hash256::ZERO, vout: u32::MAX };
        let coin = OutPoint { txid: Hash256([9; 32]), vout: 1 };
        let (cb_cand, cb_plain) = (tx(null, vec![0x6a, 1, b'D'], 1), tx(null, vec![0x51], 2));
        let (spend_cand, spend_plain) = (tx(coin, vec![0x6a, 1, b'D'], 3), tx(coin, vec![0x51], 4));
        assert!(cb_cand.is_coinbase() && cb_plain.is_coinbase() && !spend_cand.is_coinbase());
        let params = &arcade_chain::params::PEPECOIN_TEST;
        // One block's entries: (count, bytes).
        let entries = |reads: bool, slim: bool, txs: &[(u32, &Tx)]| {
            let dir = tempfile::tempdir().unwrap();
            let tap = Tap::new(&dir.path().join("s"), Arc::new(Reads(reads, slim)), params, 1, 10, false).unwrap();
            assert_eq!(tap.wants_coinbase(), reads);
            let mut st = TapState::default();
            tap.begin(&mut st, 5, 77).unwrap();
            for (pos, t) in txs {
                tap.tx(&mut st, *pos, t);
            }
            let (_, _, n, bytes) = st.block.take().unwrap();
            (n, bytes)
        };
        for slim in [false, true] {
            // An index that doesn't read coinbases: no entry for either coinbase, candidate or not.
            let without = entries(false, slim, &[(1, &spend_cand), (2, &spend_plain)]);
            assert_eq!(without.0, 2);
            assert_eq!(entries(false, slim, &[(0, &cb_cand), (1, &spend_cand), (2, &spend_plain)]), without);
            assert_eq!(entries(false, slim, &[(0, &cb_plain), (1, &spend_cand), (2, &spend_plain)]), without);
            // One that does: a coinbase that isn't a candidate still has none.
            assert_eq!(entries(true, slim, &[(0, &cb_plain), (1, &spend_cand), (2, &spend_plain)]), without);
            // A candidate coinbase is the block's first entry, at position 0, and the rest follow unchanged.
            let (n, bytes) = entries(true, slim, &[(0, &cb_cand), (1, &spend_cand), (2, &spend_plain)]);
            assert_eq!(n, 3);
            assert!(bytes.ends_with(&without.1));
            let mut b = bytes.as_slice();
            let st = StreamTx::next(&mut b).unwrap();
            assert!(st.pos == 0 && st.cand && st.slim == slim);
            assert_eq!(b, without.1.as_slice());
            if slim {
                let got = st.tx().unwrap();
                assert!(got.is_coinbase() && got.txid == cb_cand.txid && got.outputs == cb_cand.outputs);
            }
        }
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    /// Writes spans of `per` heights each from `from` to `to`, a record per height (block number
    /// = height + 7, one entry, the height's bytes), as the extract lays them out.
    fn spans(dir: &Path, from: u32, to: u32, per: u32) {
        let mut first = from;
        while first <= to {
            let mut f = std::fs::File::create(span_file(dir, first)).unwrap();
            for h in first..=to.min(first + per - 1) {
                let bytes = h.to_le_bytes().to_vec();
                let packed = zstd::bulk::compress(&bytes, STREAM_LEVEL).unwrap();
                for v in [h, h + 7, 1, bytes.len() as u32, packed.len() as u32] {
                    f.write_all(&v.to_le_bytes()).unwrap();
                }
                f.write_all(&packed).unwrap();
            }
            first += per;
        }
    }

    /// A reader that has gone on into a span and is then asked for a height further on inside
    /// that same span finds it (2026-12-08: the read-ahead jumped like this once the pass had gone
    /// past it, and both doge bulk builds stopped with "the index build's stream has no block").
    #[test]
    fn a_jump_inside_a_span_already_read_into_is_found() {
        let dir = std::env::temp_dir().join(format!("arcade-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        spans(&dir, 100, 399, 100);
        let mut s = Stream::open(&dir).unwrap();
        for h in 100..=210 {
            let (b, n, bytes) = s.block(h).unwrap();
            assert_eq!((b, n, bytes), (h + 7, 1, h.to_le_bytes().to_vec()));
        }
        // On inside the span begun at 200 (already read into), then into one not read yet.
        for h in [250, 251, 260, 330, 331, 399] {
            assert_eq!(s.block(h).unwrap().0, h + 7, "height {h}");
        }
        // A height past the last span is still not there.
        assert!(s.block(400).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
