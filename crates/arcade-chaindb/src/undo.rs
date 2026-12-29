//! Undo logging: every index change a block makes is recorded so the block can be
//! disconnected exactly, in one transaction, on a reorg. Tables are recorded by name, so
//! add-on indexes (tags, profiles, ord, ...) are undone the same way as core tables.
//!
//! What is kept of a row is its value before the block, once, however often the block changed it;
//! a row that ends as it began leaves nothing. A block of ordinary size has its record in one row
//! of `core.v1.undo` (C|B), in the form every version writes. One past the part size ([`PART`]) is
//! kept in parts: C|B says how many, C|B|i holds the i-th, each in that same form; they are undone
//! from the last to the first, so more can be added at the end (an index caught up later). While
//! such a block is read, the rows it changed go to a scratch table (`core.v1.touched`, empty again
//! before the write ends) each time they pass the part size, so memory stays bounded.

use crate::db::Rd;
use crate::schema::{k_block, TOUCHED, UNDO};
use arcade_store::{ReadTxn, Result, StoreError, WriteTxn, MAX_KEY};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoOp {
    /// Plain table key: restore `old` (None = the key did not exist).
    Restore { table: String, key: Vec<u8>, old: Option<Vec<u8>> },
    /// Dup table: this value was added; undo removes it.
    DupAdded { table: String, key: Vec<u8>, val: Vec<u8> },
}

/// Rows held in memory over the store: what a bulk build (crate::ixbulk) has changed since it
/// last wrote, per table in key order (None: the row is gone). A [`Logged`] over an overlay
/// reads through it to the store and writes only to it; [`Overlay::flush`] then writes
/// everything in key order in one write transaction. Writing an index's rows this way, many
/// blocks at a time, dirties each database page once instead of once per block.
#[derive(Default)]
pub struct Overlay {
    tables: RefCell<Frozen>,
    /// Per tracked table, a filter of every key the store has (or had since tracking began): a
    /// key the filter has not is not in the store, so it is never read there and deleting it
    /// needs no mark. Keys are only ever added, so a false hit costs a read, never a wrong answer.
    present: RefCell<HashMap<String, KeyFilter>>,
    /// The same for scans by a prefix of a fixed length: table -> (length, filter of the
    /// stored keys' prefixes).
    prefixes: RefCell<HashMap<String, (usize, KeyFilter)>>,
    /// Memory the filters may still take (bytes).
    room: Cell<usize>,
    /// Store reads through the overlay that found nothing (filter false hits, rows deleted since).
    misses: Cell<u64>,
    /// Store reads through the overlay: gets and prefix scans (for the bulk pass's figures).
    gets: Cell<u64>,
    scans: Cell<u64>,
    bytes: Cell<usize>,
    /// Per table: store gets, of them found nothing, store scans, of them found nothing (the bulk pass's
    /// per-table figures, since the last take).
    by_table: RefCell<HashMap<String, [u64; 8]>>,
    /// Rows handed to a write running behind the pass ([`freeze`](Self::freeze)): read as the
    /// overlay's own (under them) until that write has landed ([`thaw`](Self::thaw)).
    frozen: RefCell<Option<std::sync::Arc<Frozen>>>,
}

/// An overlay's rows, per table in key order (None: the row is gone), as [`Overlay::freeze`]
/// hands them to a write of their own.
pub type Frozen = HashMap<String, BTreeMap<Vec<u8>, Option<Vec<u8>>>>;

/// The keys a table holds, as split-block bloom filters (8 bits in one 32-byte block per key, 16
/// bits of filter a key: about 0.13 % false hits when full). Never a false "absent"; a false
/// "present" costs one store read. When the newest filter is full a new one twice its size is
/// added while the memory allows (or the largest that fits); past that the largest takes every
/// further key and its false hits grow with them, about 3 % at twice its size, 33 % at four
/// times (no cliff to a store read for every row).
pub struct KeyFilter {
    parts: Vec<FilterPart>,
    /// The memory ran out: every further key goes to the largest filter (`parts[big]`).
    full: bool,
    big: usize,
}

struct FilterPart {
    blocks: Vec<[u32; 8]>,
    cap: u64,
    n: u64,
}

/// The smallest filter: 65,536 keys, 128 KB.
const PART_MIN: u64 = 1 << 16;
const SALT: [u32; 8] = [0x47b6137b, 0x44974d91, 0x8824ad5b, 0xa2b7289d, 0x705495c7, 0x2df1424b, 0x9efc4947, 0x5c6bfb31];

impl FilterPart {
    /// Memory for `cap` keys at 16 bits a key.
    fn bytes(cap: u64) -> usize {
        cap.div_ceil(16).max(1) as usize * 32
    }
    fn new(cap: u64) -> FilterPart {
        FilterPart { blocks: vec![[0u32; 8]; Self::bytes(cap) / 32], cap, n: 0 }
    }
    /// The block (from the hash's high half) and the bit of each of its words (low half).
    fn at(&self, h: u64) -> (usize, [u32; 8]) {
        let b = (((h >> 32) * self.blocks.len() as u64) >> 32) as usize;
        let k = h as u32;
        (b, SALT.map(|s| 1u32 << (k.wrapping_mul(s) >> 27)))
    }
    fn contains(&self, h: u64) -> bool {
        let (b, m) = self.at(h);
        self.blocks[b].iter().zip(m).all(|(w, m)| w & m != 0)
    }
    fn insert(&mut self, h: u64) {
        let (b, m) = self.at(h);
        for (w, m) in self.blocks[b].iter_mut().zip(m) {
            *w |= m;
        }
        self.n += 1;
    }
}

impl KeyFilter {
    /// A filter for about `expect` keys (and half as many more), 3 bytes a key, its memory
    /// taken from `room` (the smallest filter whatever the room).
    pub fn new(expect: u64, room: &Cell<usize>) -> KeyFilter {
        let mut cap = expect.saturating_add(expect / 2).max(PART_MIN);
        while cap > PART_MIN && FilterPart::bytes(cap) > room.get() {
            cap /= 2;
        }
        let cap = cap.max(PART_MIN);
        room.set(room.get().saturating_sub(FilterPart::bytes(cap)));
        KeyFilter { parts: vec![FilterPart::new(cap)], full: false, big: 0 }
    }

    pub fn contains(&self, h: u64) -> bool {
        self.parts.iter().rev().any(|p| p.contains(h))
    }

    /// Whether no key was ever added.
    pub fn is_empty(&self) -> bool {
        self.parts.iter().all(|p| p.n == 0)
    }

    /// Whether the memory ran out (the largest filter takes keys past its size).
    pub fn is_full(&self) -> bool {
        self.full
    }

    /// Memory held (bytes).
    pub fn bytes(&self) -> usize {
        self.parts.iter().map(|p| p.blocks.len() * 32).sum()
    }

    /// The filter as bytes (for [`Overlay::save_filters`]).
    fn write_to(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        w.write_all(&[self.full as u8])?;
        w.write_all(&(self.big as u64).to_le_bytes())?;
        w.write_all(&(self.parts.len() as u64).to_le_bytes())?;
        for p in &self.parts {
            for v in [p.cap, p.n, p.blocks.len() as u64] {
                w.write_all(&v.to_le_bytes())?;
            }
            let mut buf = Vec::with_capacity(p.blocks.len() * 32);
            for b in &p.blocks {
                for x in b {
                    buf.extend_from_slice(&x.to_le_bytes());
                }
            }
            w.write_all(&buf)?;
        }
        Ok(())
    }

    /// A filter written by [`write_to`](Self::write_to).
    fn read_from(r: &mut impl std::io::Read) -> std::io::Result<KeyFilter> {
        let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "bad key filter");
        let full = read_u8(r)? != 0;
        let big = read_u64(r)? as usize;
        let n = read_u64(r)?;
        if n == 0 || n > 64 {
            return Err(bad());
        }
        let mut parts = Vec::new();
        for _ in 0..n {
            let (cap, keys, len) = (read_u64(r)?, read_u64(r)?, read_u64(r)?);
            if len as usize != FilterPart::bytes(cap) / 32 {
                return Err(bad());
            }
            let mut buf = vec![0u8; len as usize * 32];
            r.read_exact(&mut buf)?;
            let blocks = buf.chunks_exact(32).map(|c| std::array::from_fn(|i| u32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap()))).collect();
            parts.push(FilterPart { blocks, cap, n: keys });
        }
        if big >= parts.len() {
            return Err(bad());
        }
        Ok(KeyFilter { parts, full, big })
    }

    pub fn insert(&mut self, h: u64, room: &Cell<usize>) {
        if self.contains(h) {
            return;
        }
        let last = self.parts.last().unwrap();
        if last.n >= last.cap && !self.full {
            let mut cap = last.cap * 2;
            while cap > PART_MIN && FilterPart::bytes(cap) > room.get() {
                cap /= 2;
            }
            if FilterPart::bytes(cap) <= room.get() {
                room.set(room.get() - FilterPart::bytes(cap));
                self.parts.push(FilterPart::new(cap));
            } else {
                self.full = true;
                self.big = (0..self.parts.len()).max_by_key(|&i| (self.parts[i].cap, usize::MAX - i)).unwrap();
            }
        }
        let i = if self.full { self.big } else { self.parts.len() - 1 };
        self.parts[i].insert(h);
    }
}

/// What a row costs in memory beside its key and value (map node, two allocations).
const ROW_OVERHEAD: usize = 112;

impl Overlay {
    pub fn new() -> Overlay {
        Overlay::default()
    }

    /// The hash the tracking filters hold for a key (or a key's prefix).
    pub fn key_hash(key: &[u8]) -> u64 {
        use std::hash::Hasher;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        h.write(key);
        h.finish()
    }

    /// The memory the tracking filters may take, all tables together (bytes; set before
    /// tracking). Each filter takes its smallest size whatever is left.
    pub fn set_track_room(&self, bytes: usize) {
        self.room.set(bytes);
    }

    /// Track `table`, which holds about `expect` keys this overlay's user could read; the
    /// store's keys are then added with [`Overlay::add_stored`] (none: the store has none).
    pub fn track(&self, table: &str, expect: u64) {
        self.present.borrow_mut().insert(table.to_string(), KeyFilter::new(expect, &self.room));
    }

    /// Track scans of `table` by prefixes of `len` bytes (about `expect` of them).
    pub fn track_prefix(&self, table: &str, len: usize, expect: u64) {
        self.prefixes.borrow_mut().insert(table.to_string(), (len, KeyFilter::new(expect, &self.room)));
    }

    /// The store holds `key` in `table`: its tracking filters (if any) learn it.
    pub fn add_stored(&self, table: &str, key: &[u8]) {
        if let Some(s) = self.present.borrow_mut().get_mut(table) {
            s.insert(Self::key_hash(key), &self.room);
        }
        if let Some((len, s)) = self.prefixes.borrow_mut().get_mut(table) {
            if key.len() >= *len {
                s.insert(Self::key_hash(&key[..*len]), &self.room);
            }
        }
    }

    /// Whether a tracking filter ran out of memory (its false hits grow from here).
    pub fn tracking_full(&self) -> bool {
        self.present.borrow().values().any(|s| s.is_full()) || self.prefixes.borrow().values().any(|s| s.1.is_full())
    }

    /// Memory the tracking filters hold (bytes).
    pub fn tracking_bytes(&self) -> usize {
        self.present.borrow().values().map(|s| s.bytes()).sum::<usize>() + self.prefixes.borrow().values().map(|s| s.1.bytes()).sum::<usize>()
    }

    /// Store reads through the overlay that found nothing, since the last call.
    pub fn take_misses(&self) -> u64 {
        self.misses.replace(0)
    }

    fn missed(&self) {
        self.misses.set(self.misses.get() + 1);
    }

    /// Write the tracking filters to `path` (through a file beside it, renamed over it once
    /// whole and on disk), tagged with `tag`: what [`load_filters`](Self::load_filters) takes
    /// back on a later start instead of reading every stored key again.
    pub fn save_filters(&self, path: &std::path::Path, tag: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        let tmp = path.with_extension("tmp");
        let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&tmp)?);
        w.write_all(FILTERS_MAGIC)?;
        w.write_all(&Self::key_hash(FILTERS_MAGIC).to_le_bytes())?;
        w.write_all(&(tag.len() as u64).to_le_bytes())?;
        w.write_all(tag)?;
        let present = self.present.borrow();
        let mut names: Vec<&String> = present.keys().collect();
        names.sort();
        w.write_all(&(names.len() as u64).to_le_bytes())?;
        for n in names {
            write_str(&mut w, n)?;
            present[n].write_to(&mut w)?;
        }
        let prefixes = self.prefixes.borrow();
        let mut names: Vec<&String> = prefixes.keys().collect();
        names.sort();
        w.write_all(&(names.len() as u64).to_le_bytes())?;
        for n in names {
            write_str(&mut w, n)?;
            w.write_all(&(prefixes[n].0 as u64).to_le_bytes())?;
            prefixes[n].1.write_to(&mut w)?;
        }
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    }

    /// The tracking filters [`save_filters`](Self::save_filters) wrote with this `tag`, in place
    /// of any set up so far (their memory taken from the room). False when there is no such file,
    /// it was written with another tag, or by a build whose key hash differs: then nothing changed.
    pub fn load_filters(&self, path: &std::path::Path, tag: &[u8]) -> bool {
        let read = || -> std::io::Result<Option<(HashMap<String, KeyFilter>, HashMap<String, (usize, KeyFilter)>)>> {
            let mut r = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
            let mut magic = [0u8; 8];
            std::io::Read::read_exact(&mut r, &mut magic)?;
            if magic != *FILTERS_MAGIC || read_u64(&mut r)? != Self::key_hash(FILTERS_MAGIC) {
                return Ok(None);
            }
            let n = read_u64(&mut r)? as usize;
            if n > 1024 {
                return Ok(None);
            }
            let mut t = vec![0u8; n];
            std::io::Read::read_exact(&mut r, &mut t)?;
            if t != tag {
                return Ok(None);
            }
            let mut present = HashMap::new();
            for _ in 0..read_u64(&mut r)? {
                let name = read_str(&mut r)?;
                present.insert(name, KeyFilter::read_from(&mut r)?);
            }
            let mut prefixes = HashMap::new();
            for _ in 0..read_u64(&mut r)? {
                let name = read_str(&mut r)?;
                let len = read_u64(&mut r)? as usize;
                prefixes.insert(name, (len, KeyFilter::read_from(&mut r)?));
            }
            Ok(Some((present, prefixes)))
        };
        let Ok(Some((present, prefixes))) = read() else { return false };
        let had = self.tracking_bytes();
        let got = present.values().map(|f| f.bytes()).sum::<usize>() + prefixes.values().map(|f| f.1.bytes()).sum::<usize>();
        *self.present.borrow_mut() = present;
        *self.prefixes.borrow_mut() = prefixes;
        self.room.set((self.room.get() + had).saturating_sub(got));
        true
    }

    /// Every key a [`flush`](Self::flush) would write or delete now, per table in key order: what
    /// [`prefetch`] reads ahead of the write.
    pub fn keys(&self) -> Vec<(String, Vec<Vec<u8>>)> {
        frozen_keys(&self.tables.borrow())
    }

    /// Take every row out for a write of its own that runs while the pass goes on (the overlay
    /// is empty after, its memory back to 0). Their keys count as stored from here (the write
    /// puts them), and the rows are read under the overlay's own until [`thaw`](Self::thaw),
    /// called once that write has landed. One at a time: the last must be thawed first.
    pub fn freeze(&self) -> std::sync::Arc<Frozen> {
        assert!(self.frozen.borrow().is_none(), "a frozen overlay's write has not landed");
        let all = std::mem::take(&mut *self.tables.borrow_mut());
        let (mut present, mut prefixes) = (self.present.borrow_mut(), self.prefixes.borrow_mut());
        for (name, rows) in &all {
            let (mut keys, mut pre) = (present.get_mut(name), prefixes.get_mut(name));
            for (k, _) in rows.iter().filter(|(_, v)| v.is_some()) {
                if let Some(s) = keys.as_mut() {
                    s.insert(Self::key_hash(k), &self.room);
                }
                if let Some((len, s)) = pre.as_mut() {
                    if k.len() >= *len {
                        s.insert(Self::key_hash(&k[..*len]), &self.room);
                    }
                }
            }
        }
        self.bytes.set(0);
        let all = std::sync::Arc::new(all);
        *self.frozen.borrow_mut() = Some(all.clone());
        all
    }

    /// The frozen rows' write has landed: the store has them, they are no longer read here.
    pub fn thaw(&self) {
        self.frozen.borrow_mut().take();
    }

    /// Store gets and prefix scans through the overlay, since the last call.
    /// Per-table store reads since the last call: (table, [gets, gets that found nothing, scans, scans that
    /// found nothing, microseconds in gets, in scans, reads below (index files), microseconds in them]), most time first.
    pub fn take_table_reads(&self) -> Vec<(String, [u64; 8])> {
        let mut v: Vec<(String, [u64; 8])> = self.by_table.borrow_mut().drain().collect();
        v.sort_by_key(|(_, n)| std::cmp::Reverse(n[4] + n[5] + n[7]));
        v
    }

    fn count_read(&self, table: &str, slot: usize) {
        self.add_read(table, slot, 1);
    }

    fn add_read(&self, table: &str, slot: usize, n: u64) {
        let mut m = self.by_table.borrow_mut();
        if let Some(x) = m.get_mut(table) {
            x[slot] += n;
        } else {
            let mut x = [0u64; 8];
            x[slot] = n;
            m.insert(table.to_string(), x);
        }
    }

    pub fn take_reads(&self) -> (u64, u64) {
        (self.gets.replace(0), self.scans.replace(0))
    }

    /// Whether the store may have `key` (false: it certainly has not).
    fn in_store(&self, table: &str, key: &[u8]) -> bool {
        self.present.borrow().get(table).is_none_or(|s| s.contains(Self::key_hash(key)))
    }

    /// Whether the store may have keys under `prefix`.
    fn scan_store(&self, table: &str, prefix: &[u8]) -> bool {
        if self.present.borrow().get(table).is_some_and(|s| s.is_empty()) {
            return false;
        }
        match self.prefixes.borrow().get(table) {
            Some((len, set)) if prefix.len() == *len => set.contains(Self::key_hash(prefix)),
            _ => true,
        }
    }

    /// Memory held, roughly.
    pub fn bytes(&self) -> usize {
        self.bytes.get()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.borrow().values().all(|t| t.is_empty())
    }

    /// The row as the overlay has it: Some(None) when it is gone, None when the store decides.
    fn get(&self, table: &str, key: &[u8]) -> Option<Option<Vec<u8>>> {
        if let Some(v) = self.tables.borrow().get(table).and_then(|t| t.get(key)) {
            return Some(v.clone());
        }
        self.frozen.borrow().as_ref().and_then(|f| f.get(table)).and_then(|t| t.get(key).cloned())
    }

    fn set(&self, table: &str, key: &[u8], val: Option<&[u8]>) {
        let mut all = self.tables.borrow_mut();
        if !all.contains_key(table) {
            all.insert(table.to_string(), BTreeMap::new());
        }
        let t = all.get_mut(table).unwrap();
        let cost = |v: &Option<Vec<u8>>| key.len() + v.as_ref().map_or(0, |v| v.len()) + ROW_OVERHEAD;
        let mut bytes = self.bytes.get();
        if val.is_none() && !self.in_store(table, key) {
            if let Some(old) = t.remove(key) {
                bytes = bytes.saturating_sub(cost(&old));
            }
        } else {
            let new = val.map(|v| v.to_vec());
            bytes += cost(&new);
            if let Some(old) = t.insert(key.to_vec(), new) {
                bytes = bytes.saturating_sub(cost(&old));
            }
        }
        self.bytes.set(bytes);
    }

    /// The overlay's rows under `prefix`, in key order.
    /// The overlay's rows under `prefix` after `after` (all of them from the prefix when None), at most `limit`, in
    /// key order (frozen rows under its own). The first `limit` keys of a union are each among the first `limit` of
    /// its side, so each side is cut at `limit` before they are merged.
    fn range_page(&self, table: &str, prefix: &[u8], after: Option<&[u8]>, limit: usize) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let lo = match after {
            Some(a) => Excluded(a.to_vec()),
            None => Included(prefix.to_vec()),
        };
        let under = |t: &BTreeMap<Vec<u8>, Option<Vec<u8>>>| -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
            t.range((lo.clone(), Unbounded)).take_while(|(k, _)| k.starts_with(prefix)).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let own = self.tables.borrow().get(table).map(under).unwrap_or_default();
        let frozen = self.frozen.borrow().as_ref().and_then(|f| f.get(table)).map(under).unwrap_or_default();
        if frozen.is_empty() {
            return own;
        }
        let mut m: BTreeMap<Vec<u8>, Option<Vec<u8>>> = frozen.into_iter().collect();
        m.extend(own);
        m.into_iter().take(limit).collect()
    }

    /// The overlay's last row of `table` before `upto`: its key, and whether it is there (or deleted).
    fn last_before(&self, table: &str, upto: &[u8]) -> Option<(Vec<u8>, bool)> {
        use std::ops::Bound::{Excluded, Unbounded};
        let last = |t: &BTreeMap<Vec<u8>, Option<Vec<u8>>>| t.range::<[u8], _>((Unbounded, Excluded(upto))).next_back().map(|(k, v)| (k.clone(), v.is_some()));
        let own = self.tables.borrow().get(table).and_then(last);
        let frozen = self.frozen.borrow().as_ref().and_then(|f| f.get(table)).and_then(last);
        // The overlay's own rows are newer than the frozen ones.
        match (own, frozen) {
            (Some(o), Some(f)) => Some(if f.0 > o.0 { f } else { o }),
            (o, f) => o.or(f),
        }
    }

    fn range(&self, table: &str, prefix: &[u8]) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        let under = |t: &BTreeMap<Vec<u8>, Option<Vec<u8>>>| -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
            t.range(prefix.to_vec()..).take_while(|(k, _)| k.starts_with(prefix)).map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let own = self.tables.borrow().get(table).map(under).unwrap_or_default();
        let frozen = self.frozen.borrow().as_ref().and_then(|f| f.get(table)).map(under).unwrap_or_default();
        if frozen.is_empty() {
            return own;
        }
        // The overlay's own rows are newer than the frozen ones.
        let mut m: BTreeMap<Vec<u8>, Option<Vec<u8>>> = frozen.into_iter().collect();
        m.extend(own);
        m.into_iter().collect()
    }

    /// Take `table`'s rows out, in key order (a direct build writes them to its own files
    /// instead of the store: crate::ixdirect). Their keys count as stored from here on.
    pub fn take_table(&self, table: &str) -> BTreeMap<Vec<u8>, Option<Vec<u8>>> {
        let rows = self.tables.borrow_mut().remove(table).unwrap_or_default();
        if let Some(s) = self.present.borrow_mut().get_mut(table) {
            for (k, _) in rows.iter().filter(|(_, v)| v.is_some()) {
                s.insert(Self::key_hash(k), &self.room);
            }
        }
        let cost: usize = rows.iter().map(|(k, v)| k.len() + v.as_ref().map_or(0, |v| v.len()) + ROW_OVERHEAD).sum();
        self.bytes.set(self.bytes.get().saturating_sub(cost));
        rows
    }

    /// Write every row to the store, each table in key order, and forget them. Returns rows written.
    pub fn flush(&self, w: &WriteTxn) -> Result<u64> {
        let mut all = self.tables.borrow_mut();
        let mut names: Vec<String> = all.keys().cloned().collect();
        names.sort_unstable();
        let mut n = 0u64;
        let (mut present, mut prefixes) = (self.present.borrow_mut(), self.prefixes.borrow_mut());
        for name in names {
            let (mut keys, mut pre) = (present.get_mut(&name), prefixes.get_mut(&name));
            for (k, v) in std::mem::take(all.get_mut(&name).unwrap()) {
                match v {
                    Some(v) => {
                        w.put(&name, &k, &v)?;
                        if let Some(s) = keys.as_mut() {
                            s.insert(Self::key_hash(&k), &self.room);
                        }
                        if let Some((len, s)) = pre.as_mut() {
                            if k.len() >= *len {
                                s.insert(Self::key_hash(&k[..*len]), &self.room);
                            }
                        }
                    }
                    None => {
                        w.del(&name, &k)?;
                    }
                }
                n += 1;
            }
        }
        all.clear();
        self.bytes.set(0);
        Ok(n)
    }
}

/// Every key of `rows`, per table in key order (tables sorted): what [`prefetch`] reads ahead of
/// their write.
pub fn frozen_keys(rows: &Frozen) -> Vec<(String, Vec<Vec<u8>>)> {
    let mut v: Vec<(String, Vec<Vec<u8>>)> = rows.iter().filter(|(_, t)| !t.is_empty()).map(|(n, t)| (n.clone(), t.keys().cloned().collect())).collect();
    v.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    v
}

/// Write [`Overlay::freeze`]'s rows to the store, each table in key order. Returns rows written.
pub fn write_frozen(rows: &Frozen, w: &WriteTxn) -> Result<u64> {
    let mut names: Vec<&String> = rows.keys().collect();
    names.sort_unstable();
    let mut n = 0u64;
    for name in names {
        for (k, v) in &rows[name] {
            match v {
                Some(v) => w.put(name, k, v)?,
                None => {
                    w.del(name, k)?;
                }
            }
            n += 1;
        }
    }
    Ok(n)
}

const FILTERS_MAGIC: &[u8; 8] = b"ARCKF\x00\x01\x00";

fn read_u8(r: &mut impl std::io::Read) -> std::io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u64(r: &mut impl std::io::Read) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn write_str(w: &mut impl std::io::Write, s: &str) -> std::io::Result<()> {
    w.write_all(&(s.len() as u64).to_le_bytes())?;
    w.write_all(s.as_bytes())
}

fn read_str(r: &mut impl std::io::Read) -> std::io::Result<String> {
    let n = read_u64(r)? as usize;
    if n > 4096 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad name"));
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)?;
    String::from_utf8(b).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad name"))
}

/// Read the database pages that writing `keys` (per table, in key order) will touch, from
/// `threads` threads at once, each over its own run of the keys. A write of rows spread over a
/// large table reads a page per row it puts (one at a time, from the one writing thread); on a
/// spinning disk that is a seek each, at a queue depth of one. Read ahead from many threads, the
/// disk serves the same pages several times faster (it orders the waiting reads by where they
/// lie), and the write finds them in memory. Nothing is changed; an error only ends a thread's
/// reading early, and so does `done` once set (the write it ran beside has finished).
pub fn prefetch(store: &arcade_store::Store, keys: &[(String, Vec<Vec<u8>>)], threads: usize, done: Option<&std::sync::atomic::AtomicBool>) {
    let all: Vec<(&str, &[u8])> = keys.iter().flat_map(|(t, ks)| ks.iter().map(move |k| (t.as_str(), k.as_slice()))).collect();
    if all.is_empty() || threads == 0 {
        return;
    }
    let per = all.len().div_ceil(threads);
    std::thread::scope(|sc| {
        for part in all.chunks(per) {
            sc.spawn(move || {
                let _ = store.read(|r| {
                    for (i, (t, k)) in part.iter().enumerate() {
                        if i % 64 == 0 && done.is_some_and(|d| d.load(std::sync::atomic::Ordering::Relaxed)) {
                            break;
                        }
                        r.get(t, k)?;
                    }
                    Ok(())
                });
            });
        }
    });
}

/// Rows an index's settled history holds outside its tables: in index files (crate::ixset, the
/// tables trimmed of them), or in a direct build's run files (crate::ixdirect). A [`Logged`]
/// with one asks it when the table (and the overlay) has no row, so an indexer reads a settled
/// row wherever it lives. It answers None for a table it holds nothing of.
pub trait Below {
    fn get(&self, table: &str, key: &[u8]) -> Result<Option<Vec<u8>>>;
}

enum Under<'a, 'db> {
    Store(&'a WriteTxn<'db>),
    Over(&'a ReadTxn<'db>, &'a Overlay),
}

/// The memory a block's changed rows may take before they go to the scratch table, and about the
/// size of an undo record's (and a journal record's, crate::journal) parts.
pub const PART: usize = 32 << 20;
/// What a changed row takes in memory beside its key and old value, about.
const ROW_COST: usize = 128;
/// Rows of the scratch table read at a time.
const PAGE: usize = 1_024;

/// A row the block changed.
struct Row {
    /// Its value before the block (kept only for an undo record).
    old: Option<Vec<u8>>,
    /// Whether it was there before the block, and is now.
    was: bool,
    now: bool,
    /// It is again what it was before the block (known only with an undo record).
    same: bool,
    /// The number of the last change to it.
    last: u64,
}

impl Row {
    /// Its row in the scratch table: the last change's number, whether it was there, its value then.
    fn encode(&self) -> Vec<u8> {
        let old = self.old.as_deref().unwrap_or(&[]);
        let mut v = Vec::with_capacity(9 + old.len());
        v.extend_from_slice(&self.last.to_be_bytes());
        v.push(self.was as u8);
        v.extend_from_slice(old);
        v
    }
}

/// What a block changed so far.
#[derive(Default)]
struct Log {
    /// By table (its place here is its number in the scratch table), in key order.
    tables: Vec<(String, BTreeMap<Box<[u8]>, Row>)>,
    /// Values added to dup tables: (table, key, value).
    added: Vec<(String, Vec<u8>, Vec<u8>)>,
    /// Changes so far.
    steps: u64,
    /// Memory the rows take, about, since they last went to the scratch table.
    bytes: usize,
    /// Rows went to the scratch table: it holds them with their first old value.
    spilled: bool,
}

impl Log {
    fn id(&mut self, table: &str) -> usize {
        match self.tables.iter().position(|(n, _)| n == table) {
            Some(i) => i,
            None => {
                self.tables.push((table.to_string(), BTreeMap::new()));
                self.tables.len() - 1
            }
        }
    }
}

/// A write transaction view that records the inverse of every change. Over an [`Overlay`]
/// (a bulk build) the changes go to the overlay instead and the store is only read.
pub struct Logged<'a, 'db> {
    under: Under<'a, 'db>,
    log: RefCell<Log>,
    /// Whether changes are noted at all (for journals and the undo record).
    noted: bool,
    /// The block (chain, number) whose undo record the changes go to.
    undo: Option<(u16, u32)>,
    part: usize,
    below: Option<&'a dyn Below>,
}

impl<'a, 'db> Logged<'a, 'db> {
    /// A view that writes and notes nothing: no undo record and no journal can come of it.
    pub fn new(w: &'a WriteTxn<'db>) -> Self {
        Logged { under: Under::Store(w), log: RefCell::default(), noted: false, undo: None, part: PART, below: None }
    }

    /// A view for one block's changes: its indexes' journals can be written from them, and with `undo` (chain,
    /// block number) they are added to that block's undo record by [`finish`](Self::finish), which must be called
    /// once the block is read, with or without a record. `part`: see [`PART`].
    pub fn block(w: &'a WriteTxn<'db>, undo: Option<(u16, u32)>, part: usize) -> Self {
        Logged { under: Under::Store(w), log: RefCell::default(), noted: true, undo, part: part.max(1), below: None }
    }

    /// A view that reads `r` through `over` and writes to `over` only.
    pub fn over(r: &'a ReadTxn<'db>, over: &'a Overlay) -> Self {
        Logged { under: Under::Over(r, over), log: RefCell::default(), noted: true, undo: None, part: usize::MAX, below: None }
    }

    /// The size from which a journal record is written in parts (None over an overlay: whole).
    pub(crate) fn part(&self) -> Option<usize> {
        matches!(self.under, Under::Store(_)).then_some(self.part)
    }

    /// Rows the tables no longer (or do not yet) hold are read from `below`.
    pub fn with_below(mut self, below: Option<&'a dyn Below>) -> Self {
        self.below = below;
        self
    }

    /// The write transaction itself. Only for code that never runs in a bulk build (over an
    /// overlay there is none).
    pub fn w(&self) -> &'a WriteTxn<'db> {
        match self.under {
            Under::Store(w) => w,
            Under::Over(..) => panic!("no write transaction under a bulk build's overlay"),
        }
    }

    pub fn get(&self, table: &str, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if key.len() > MAX_KEY {
            return Ok(None);
        }
        let v = match self.under {
            Under::Store(w) => w.get(table, key)?,
            Under::Over(r, o) => match o.get(table, key) {
                Some(v) => return Ok(v),
                None if !o.in_store(table, key) => None,
                None => {
                    o.gets.set(o.gets.get() + 1);
                    o.count_read(table, 0);
                    let t = std::time::Instant::now();
                    let v = r.get(table, key)?;
                    o.add_read(table, 4, t.elapsed().as_micros() as u64);
                    if v.is_none() {
                        o.missed();
                        o.count_read(table, 1);
                    }
                    v
                }
            },
        };
        match (v, self.below) {
            (None, Some(b)) => {
                let t = std::time::Instant::now();
                let v = b.get(table, key);
                if let Under::Over(_, o) = self.under {
                    o.add_read(table, 6, 1);
                    o.add_read(table, 7, t.elapsed().as_micros() as u64);
                }
                v
            }
            (v, _) => Ok(v),
        }
    }

    pub fn scan(&self, table: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        match self.under {
            Under::Store(w) => w.scan_prefix(table, prefix),
            Under::Over(r, o) => {
                let over = o.range(table, prefix);
                let look = o.scan_store(table, prefix);
                if look {
                    o.scans.set(o.scans.get() + 1);
                    o.count_read(table, 2);
                }
                let t = std::time::Instant::now();
                let stored = if look { r.scan_prefix(table, prefix)? } else { Vec::new() };
                if look {
                    o.add_read(table, 5, t.elapsed().as_micros() as u64);
                }
                if look && stored.is_empty() {
                    o.missed();
                    o.count_read(table, 3);
                }
                if stored.is_empty() {
                    return Ok(over.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect());
                }
                let mut m: BTreeMap<Vec<u8>, Vec<u8>> = stored.into_iter().collect();
                for (k, v) in over {
                    match v {
                        Some(v) => m.insert(k, v),
                        None => m.remove(&k),
                    };
                }
                Ok(m.into_iter().collect())
            }
        }
    }

    /// One page of the rows under `prefix` after the key `after` (from the prefix's first when None), in key order:
    /// at most about `limit` rows, and the key to go on after (None once the prefix is read to its end). For a
    /// prefix too big to read at once (a pack's members, crate::ordpack in arcade-ledger). A page may hold fewer
    /// rows than `limit` (rows the overlay deleted) and still not be the last.
    pub fn scan_page(&self, table: &str, prefix: &[u8], after: Option<&[u8]>, limit: usize) -> Result<(Vec<(Vec<u8>, Vec<u8>)>, Option<Vec<u8>>)> {
        let limit = limit.max(1);
        match self.under {
            Under::Store(w) => {
                let rows = w.scan_after(table, prefix, after, limit)?;
                let next = if rows.len() == limit { rows.last().map(|r| r.0.clone()) } else { None };
                Ok((rows, next))
            }
            Under::Over(r, o) => {
                let over = o.range_page(table, prefix, after, limit);
                let look = o.scan_store(table, prefix);
                let stored = if look {
                    o.scans.set(o.scans.get() + 1);
                    o.count_read(table, 2);
                    r.scan_after(table, prefix, after, limit)?
                } else {
                    Vec::new()
                };
                let mut m: BTreeMap<Vec<u8>, Option<Vec<u8>>> = stored.into_iter().map(|(k, v)| (k, Some(v))).collect();
                m.extend(over);
                let keys: Vec<(Vec<u8>, Option<Vec<u8>>)> = m.into_iter().take(limit).collect();
                let next = if keys.len() == limit { keys.last().map(|r| r.0.clone()) } else { None };
                Ok((keys.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect(), next))
            }
        }
    }

    /// The last key of `table` before `upto`, if any.
    pub fn last_before(&self, table: &str, upto: &[u8]) -> Result<Option<Vec<u8>>> {
        match self.under {
            Under::Store(w) => w.last_before(table, upto),
            Under::Over(r, o) => {
                let mut upto = upto.to_vec();
                loop {
                    let stored = r.last_before(table, &upto)?;
                    let over = o.last_before(table, &upto);
                    match (stored, over) {
                        (s, None) => return Ok(s),
                        // The overlay's row decides, also about the stored one of the same key.
                        (s, Some((k, there))) if s.as_ref().is_none_or(|s| *s <= k) => {
                            if there {
                                return Ok(Some(k));
                            }
                            upto = k;
                        }
                        (s, _) => return Ok(s),
                    }
                }
            }
        }
    }

    /// Write a row. One whose key no table takes ([`MAX_KEY`]: a key made of text from the chain can be longer) is
    /// left out, the same on every arcade: the index's rules never decide on it, and the block it came in is kept
    /// (before, the store refused the whole block, again at every try).
    pub fn put(&self, table: &str, key: &[u8], val: &[u8]) -> Result<()> {
        if too_long(table, key) {
            return Ok(());
        }
        let old = self.get(table, key)?;
        if old.as_deref() == Some(val) {
            return Ok(());
        }
        match self.under {
            Under::Store(w) => w.put(table, key, val)?,
            Under::Over(_, o) => o.set(table, key, Some(val)),
        }
        self.note(table, key, old, Some(val))
    }

    /// Write a row that says something of this arcade only, in the block's own write: it is neither taken back with the
    /// block nor in its journal record (crate::journal), so arcades with and without it have the same records.
    pub fn put_unlogged(&self, table: &str, key: &[u8], val: &[u8]) -> Result<()> {
        match self.under {
            Under::Store(w) => w.put(table, key, val),
            Under::Over(_, o) => {
                o.set(table, key, Some(val));
                Ok(())
            }
        }
    }

    pub fn del(&self, table: &str, key: &[u8]) -> Result<()> {
        if let Some(old) = self.get(table, key)? {
            match self.under {
                Under::Store(w) => {
                    w.del(table, key)?;
                }
                Under::Over(_, o) => o.set(table, key, None),
            }
            self.note(table, key, Some(old), None)?;
        }
        Ok(())
    }

    /// Add a value to a dup table. The caller guarantees it was not already present.
    pub fn dup_add(&self, table: &str, key: &[u8], val: &[u8]) -> Result<()> {
        if too_long(table, key) {
            return Ok(());
        }
        self.w().put(table, key, val)?;
        if self.undo.is_some() {
            self.log.borrow_mut().added.push((table.into(), key.to_vec(), val.to_vec()));
        }
        Ok(())
    }

    /// Note that a row went from `old` to `val`.
    fn note(&self, table: &str, key: &[u8], old: Option<Vec<u8>>, val: Option<&[u8]>) -> Result<()> {
        if !self.noted {
            return Ok(());
        }
        let full = {
            let mut g = self.log.borrow_mut();
            let log = &mut *g;
            let last = log.steps;
            log.steps += 1;
            let id = log.id(table);
            let rows = &mut log.tables[id].1;
            if let Some(row) = rows.get_mut(key) {
                row.now = val.is_some();
                row.same = self.undo.is_some() && row.old.as_deref() == val;
                row.last = last;
            } else {
                let was = old.is_some();
                let old = old.filter(|_| self.undo.is_some());
                log.bytes += ROW_COST + key.len() + old.as_ref().map_or(0, |v| v.len());
                rows.insert(key.into(), Row { old, was, now: val.is_some(), same: false, last });
            }
            log.bytes >= self.part
        };
        if full {
            self.spill()?;
        }
        Ok(())
    }

    /// The rows noted in memory go to the scratch table, each with the old value it was first noted with. (One
    /// whose key leaves no room for the table's number stays: such a key is a couple of KB, and the block paid
    /// for it.) Nothing over an overlay, which holds its rows in memory anyway.
    fn spill(&self) -> Result<()> {
        let Under::Store(w) = self.under else { return Ok(()) };
        let mut g = self.log.borrow_mut();
        let log = &mut *g;
        if !log.spilled {
            w.clear(TOUCHED)?;
            log.spilled = true;
        }
        for (id, (_, rows)) in log.tables.iter_mut().enumerate() {
            let id = u8::try_from(id).map_err(|_| StoreError::Other("a block changed rows of more than 256 tables".into()))?;
            for (key, row) in std::mem::take(rows) {
                if key.len() >= MAX_KEY {
                    rows.insert(key, row);
                    continue;
                }
                let k = [&[id], &key[..]].concat();
                let v = match w.get(TOUCHED, &k)? {
                    Some(mut v) => {
                        v[..8].copy_from_slice(&row.last.to_be_bytes());
                        v
                    }
                    None => row.encode(),
                };
                w.put(TOUCHED, &k, &v)?;
            }
        }
        log.bytes = 0;
        Ok(())
    }

    /// Changes recorded so far.
    pub fn len(&self) -> usize {
        self.log.borrow().steps as usize
    }

    /// The rows of `tables` changed since `from` (a [`Logged::len`]), each once, by table name and key. `f` may
    /// write other rows.
    pub fn touched_since(&self, tables: &[&str], from: usize, f: &mut dyn FnMut(&str, &[u8]) -> Result<()>) -> Result<()> {
        if !self.noted {
            return Err(StoreError::Other("a journal asked of a view that notes no changes".into()));
        }
        let mut names: Vec<&str> = tables.to_vec();
        names.sort_unstable();
        names.dedup();
        for name in names {
            let (id, spilled, held) = {
                let g = self.log.borrow();
                let Some(id) = g.tables.iter().position(|(n, _)| n == name) else { continue };
                let held: Vec<Box<[u8]>> = g.tables[id].1.iter().filter(|(_, r)| r.last >= from as u64).map(|(k, _)| k.clone()).collect();
                (id as u8, g.spilled, held)
            };
            let mut held = held.into_iter().peekable();
            if let (true, Under::Store(w)) = (spilled, &self.under) {
                let mut after: Option<Vec<u8>> = None;
                loop {
                    let page = w.scan_after(TOUCHED, &[id], after.as_deref(), PAGE)?;
                    for (k, v) in &page {
                        if u64::from_be_bytes(v[..8].try_into().unwrap()) < from as u64 {
                            continue;
                        }
                        let key = &k[1..];
                        while let Some(h) = held.next_if(|h| h[..] <= *key) {
                            if h[..] != *key {
                                f(name, &h)?;
                            }
                        }
                        f(name, key)?;
                    }
                    if page.len() < PAGE {
                        break;
                    }
                    after = page.last().map(|x| x.0.clone());
                }
            }
            for h in held {
                f(name, &h)?;
            }
        }
        Ok(())
    }

    /// Each row that is there now and wasn't before, or the other way round: its table, its key and whether it was
    /// there before. For a view over an overlay (one over the store may have put rows on disk).
    pub fn each_come_or_gone(&self, mut f: impl FnMut(&str, &[u8], bool)) {
        for (table, rows) in &self.log.borrow().tables {
            for (key, row) in rows.iter().filter(|(_, r)| r.was != r.now) {
                f(table, key, row.was);
            }
        }
    }

    /// The block is read: its changes go to its undo record (when it has one), and the scratch table is emptied.
    pub fn finish(self) -> Result<()> {
        let Under::Store(w) = self.under else { return Ok(()) };
        let spilled = self.log.borrow().spilled;
        if let Some((c, b)) = self.undo {
            if spilled {
                self.spill()?;
            }
            let mut log = self.log.take();
            let mut rec = Record::open(w, c, b, self.part)?;
            for (table, key, val) in std::mem::take(&mut log.added) {
                rec.add(&UndoOp::DupAdded { table, key, val })?;
            }
            for (id, (table, rows)) in std::mem::take(&mut log.tables).into_iter().enumerate() {
                let mut after: Option<Vec<u8>> = None;
                while spilled {
                    let mut page = w.scan_after(TOUCHED, &[id as u8], after.as_deref(), PAGE)?;
                    let more = page.len() == PAGE;
                    after = page.last().map(|x| x.0.clone());
                    for (k, v) in page.drain(..) {
                        let old = (v[8] == 1).then(|| v[9..].to_vec());
                        if self.get(&table, &k[1..])? != old {
                            rec.add(&UndoOp::Restore { table: table.clone(), key: k[1..].to_vec(), old })?;
                        }
                    }
                    if !more {
                        break;
                    }
                }
                for (key, row) in rows.into_iter().filter(|(_, r)| !r.same) {
                    rec.add(&UndoOp::Restore { table: table.clone(), key: key.into_vec(), old: row.old })?;
                }
            }
            rec.close()?;
        }
        if spilled {
            w.clear(TOUCHED)?;
        }
        Ok(())
    }
}

/// Whether a row's key is longer than a table takes: said in the log, the row left out.
fn too_long(table: &str, key: &[u8]) -> bool {
    if key.len() <= MAX_KEY {
        return false;
    }
    eprintln!("chaindb: a row of {table} left out: its key is {} bytes (the most is {MAX_KEY})", key.len());
    true
}

/// Replay a block's undo record backwards.
pub fn apply_undo(w: &WriteTxn, ops: &[UndoOp]) -> Result<()> {
    for op in ops.iter().rev() {
        match op {
            UndoOp::Restore { table, key, old } => match old {
                Some(v) => w.put(table, key, v)?,
                None => {
                    w.del(table, key)?;
                }
            },
            UndoOp::DupAdded { table, key, val } => {
                w.del_dup(table, key, val)?;
            }
        }
    }
    Ok(())
}

/// The value of a record kept in parts starts with this, then their number (u32 LE). To a version that knows no
/// parts it is a record that doesn't read: it refuses to take the block back, and changes nothing.
const IN_PARTS: [u8; 10] = [1, 0, 0, 0, 3, 0, 0, 0, 0, 0];

/// The number of parts a record's row names (None: the row is the record).
fn parts_of(v: &[u8]) -> Option<u32> {
    (v.len() == 14 && v[..10] == IN_PARTS).then(|| u32::from_le_bytes(v[10..].try_into().unwrap()))
}

fn part_key(c: u16, b: u32, i: u32) -> Vec<u8> {
    let mut k = k_block(c, b);
    k.extend_from_slice(&i.to_be_bytes());
    k
}

/// A block's undo record being written, or added to.
struct Record<'a, 'db> {
    w: &'a WriteTxn<'db>,
    c: u16,
    b: u32,
    part: usize,
    /// Steps not written yet, encoded as [`encode`] does (their number first).
    buf: Vec<u8>,
    n: u32,
    /// Parts written.
    parts: u32,
}

impl<'a, 'db> Record<'a, 'db> {
    /// The record of block `b`, to add to when there is one.
    fn open(w: &'a WriteTxn<'db>, c: u16, b: u32, part: usize) -> Result<Self> {
        let mut r = Record { w, c, b, part, buf: vec![0; 4], n: 0, parts: 0 };
        if let Some(v) = w.get(UNDO, &k_block(c, b))? {
            match parts_of(&v) {
                Some(n) => r.parts = n,
                None if v.len() >= 4 => {
                    r.n = u32::from_le_bytes(v[..4].try_into().unwrap());
                    r.buf = v;
                }
                None => return Err(StoreError::Corrupt { table: UNDO, why: "truncated undo record" }),
            }
        }
        Ok(r)
    }

    fn add(&mut self, op: &UndoOp) -> Result<()> {
        if self.buf.len() >= self.part {
            self.write_part()?;
        }
        encode_op(&mut self.buf, op);
        self.n += 1;
        Ok(())
    }

    fn write_part(&mut self) -> Result<()> {
        self.buf[..4].copy_from_slice(&self.n.to_le_bytes());
        self.w.put(UNDO, &part_key(self.c, self.b, self.parts), &self.buf)?;
        self.parts += 1;
        self.n = 0;
        self.buf.truncate(4);
        Ok(())
    }

    fn close(mut self) -> Result<()> {
        let key = k_block(self.c, self.b);
        if self.parts == 0 {
            self.buf[..4].copy_from_slice(&self.n.to_le_bytes());
            return self.w.put(UNDO, &key, &self.buf);
        }
        if self.n > 0 {
            self.write_part()?;
        }
        self.w.put(UNDO, &key, &[&IN_PARTS[..], &self.parts.to_le_bytes()].concat())
    }
}

/// Block `b`'s undo record, a part at a time, the last first: `f` gets each part's steps. False: there is none.
pub fn each_part<R: Rd>(r: &R, c: u16, b: u32, mut f: impl FnMut(Vec<UndoOp>) -> Result<()>) -> Result<bool> {
    let Some(v) = r.get(UNDO, &k_block(c, b))? else { return Ok(false) };
    let Some(n) = parts_of(&v) else {
        f(decode(&v)?)?;
        return Ok(true);
    };
    for i in (0..n).rev() {
        let v = r.get(UNDO, &part_key(c, b, i))?.ok_or(StoreError::Corrupt { table: UNDO, why: "a part of an undo record is missing" })?;
        f(decode(&v)?)?;
    }
    Ok(true)
}

/// Take block `b`'s changes back with its undo record, which goes. False: it has none.
pub fn take_back(w: &WriteTxn, c: u16, b: u32) -> Result<bool> {
    let there = each_part(w, c, b, |ops| apply_undo(w, &ops))?;
    if there {
        forget(w, c, b)?;
    }
    Ok(there)
}

/// Delete block `b`'s undo record, if it has one.
pub fn forget(w: &WriteTxn, c: u16, b: u32) -> Result<()> {
    del_under(w, UNDO, &k_block(c, b), usize::MAX).map(|_| ())
}

/// Delete at most `most` rows whose keys start with `prefix`, without reading their values. Rows deleted.
pub(crate) fn del_under(w: &WriteTxn, table: &str, prefix: &[u8], most: usize) -> Result<usize> {
    let mut keys: Vec<Vec<u8>> = Vec::new();
    w.for_each_key(table, prefix, |k, _| {
        keys.push(k.to_vec());
        Ok(keys.len() < most)
    })?;
    for k in &keys {
        w.del(table, k)?;
    }
    Ok(keys.len())
}

fn field(o: &mut Vec<u8>, b: &[u8]) {
    o.extend_from_slice(&(b.len() as u32).to_le_bytes());
    o.extend_from_slice(b);
}

pub fn encode(ops: &[UndoOp]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend_from_slice(&(ops.len() as u32).to_le_bytes());
    for op in ops {
        encode_op(&mut o, op);
    }
    o
}

fn encode_op(o: &mut Vec<u8>, op: &UndoOp) {
    let (kind, table, key, val) = match op {
        UndoOp::Restore { table, key, old } => (old.is_some() as u8, table, key, old.as_ref()),
        UndoOp::DupAdded { table, key, val } => (2, table, key, Some(val)),
    };
    o.push(kind);
    o.push(table.len() as u8);
    o.extend_from_slice(table.as_bytes());
    field(o, key);
    if let Some(v) = val {
        field(o, v);
    }
}

pub fn decode(b: &[u8]) -> Result<Vec<UndoOp>> {
    let bad = || StoreError::Corrupt { table: "core.v1.undo", why: "truncated undo record" };
    let mut pos = 0usize;
    let mut take = |n: usize| -> Result<&[u8]> {
        let s = b.get(pos..pos + n).ok_or_else(bad)?;
        pos += n;
        Ok(s)
    };
    let n = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
    let mut ops = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let kind = take(1)?[0];
        let tl = take(1)?[0] as usize;
        let table = String::from_utf8(take(tl)?.to_vec()).map_err(|_| bad())?;
        let klen = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
        let key = take(klen)?.to_vec();
        let mut val = || -> Result<Vec<u8>> {
            let l = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
            Ok(take(l)?.to_vec())
        };
        ops.push(match kind {
            0 => UndoOp::Restore { table, key, old: None },
            1 => UndoOp::Restore { table, key, old: Some(val()?) },
            2 => UndoOp::DupAdded { table, key, val: val()? },
            _ => return Err(bad()),
        });
    }
    Ok(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let ops = vec![
            UndoOp::Restore { table: "core.v2.outputs".into(), key: vec![1, 2], old: None },
            UndoOp::Restore { table: "ledger.v1.tag".into(), key: vec![9], old: Some(vec![7, 7, 7]) },
            UndoOp::DupAdded { table: "core.v1.txs".into(), key: vec![5], val: vec![6] },
        ];
        assert_eq!(decode(&encode(&ops)).unwrap(), ops);
        assert!(decode(&encode(&ops)[..10]).is_err());
    }

    type Rows = Vec<(Vec<u8>, Vec<u8>)>;
    const C: u16 = 7;

    fn store() -> (tempfile::TempDir, arcade_store::Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = arcade_store::Store::open(dir.path().join("t.mdbx"), &crate::schema::CHAIN_SCHEMA).unwrap();
        (dir, s)
    }

    fn all(s: &arcade_store::Store, table: &str) -> Rows {
        s.read(|r| r.scan_prefix(table, b"")).unwrap()
    }

    /// A few thousand changes over 700 keys of three tables: rows made, changed again, put back as they were, deleted,
    /// a few with a key as long as a table takes, and values added to a dup table.
    fn change(l: &Logged, seed: u32) {
        use crate::schema::{OUTPUTS, SPENDS, STATE, TXS};
        let mut x = seed;
        for i in 0..6_000u32 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let t = [OUTPUTS, SPENDS, STATE][(x >> 8) as usize % 3];
            let mut key = [&C.to_be_bytes()[..], &((x >> 12) % 700).to_be_bytes()].concat();
            if (x >> 12) % 50 == 0 {
                key.resize(MAX_KEY, 9);
            }
            match (x >> 24) % 4 {
                0 => l.del(t, &key).unwrap(),
                n => l.put(t, &key, &vec![n as u8; ((x >> 26) % 40) as usize]).unwrap(),
            }
            if i % 100 == 0 {
                l.dup_add(TXS, &[&C.to_be_bytes()[..], &[1; 12]].concat(), &[&seed.to_be_bytes()[..], &i.to_be_bytes()].concat()).unwrap();
            }
        }
    }

    const CHANGED: [&str; 4] = [crate::schema::OUTPUTS, crate::schema::SPENDS, crate::schema::STATE, crate::schema::TXS];

    /// A block's changes past the part size: its record is in parts, none much over the size, its journal too; both
    /// say what they say whole, the scratch table is empty again, and taking the block back leaves every row as it was,
    /// also when an index was added to the record later.
    #[test]
    fn a_long_record_is_kept_in_parts_and_takes_everything_back() {
        use crate::schema::JOURNAL;
        let mut journals = Vec::new();
        for part in [PART, 3_000] {
            let (_d, s) = store();
            // Rows from before the block.
            s.write(|w| {
                let l = Logged::block(w, None, part);
                change(&l, 1);
                l.finish()
            })
            .unwrap();
            assert!(all(&s, UNDO).is_empty());
            let before = CHANGED.map(|t| all(&s, t));
            let jkey = crate::schema::k_journal(C, 1, 5);
            s.write(|w| {
                let l = Logged::block(w, Some((C, 5)), part);
                l.put(crate::schema::STATE, b"\x00\x07before the journal's start", b"1")?;
                let from = l.len();
                change(&l, 2);
                crate::journal::write(&l, C, 1, &[crate::schema::STATE, crate::schema::OUTPUTS], 5, from)?;
                l.finish()?;
                // An index caught up later, twice.
                for seed in 3..5 {
                    let l = Logged::block(w, Some((C, 5)), part);
                    change(&l, seed);
                    l.finish()?;
                }
                Ok(())
            })
            .unwrap();
            let (rows, jrows) = (all(&s, UNDO), all(&s, JOURNAL));
            assert!(all(&s, TOUCHED).is_empty());
            if part == PART {
                assert_eq!((rows.len(), jrows.len()), (1, 1), "an ordinary record is one row, as before");
                decode(&rows[0].1).unwrap();
            } else {
                assert!(rows.len() > 20 && jrows.len() > 5, "{} and {}", rows.len(), jrows.len());
                assert!(rows.iter().chain(&jrows).all(|r| r.1.len() < part + 2 * MAX_KEY));
                assert!(decode(&rows[0].1).is_err(), "a version that knows no parts refuses");
            }
            journals.push(s.read(|r| crate::journal::read(r, &jkey)).unwrap().unwrap());
            s.write(|w| {
                assert!(take_back(w, C, 5)?);
                assert!(!take_back(w, C, 5)?);
                Ok(())
            })
            .unwrap();
            for (t, was) in CHANGED.iter().zip(&before) {
                assert!(all(&s, t) == *was, "{t}");
            }
            assert!(all(&s, UNDO).is_empty() && all(&s, JOURNAL).is_empty());
            // The record's own row found elsewhere (an earlier version moves it to the files alone) stands for the
            // parts still in the table, and is no record when one of them is gone. A record's length and all its rows
            // go with it.
            s.write(|w| {
                for (k, v) in &jrows {
                    w.put(JOURNAL, k, v)?;
                }
                let (record, row) = (journals.last().unwrap(), jrows[0].1.clone());
                assert!(crate::journal::whole(w, &jkey, row.clone())? == *record);
                if jrows.len() > 1 {
                    let (k, v) = jrows.last().unwrap();
                    w.del(JOURNAL, k)?;
                    assert!(crate::journal::whole(w, &jkey, row).is_err());
                    w.put(JOURNAL, k, v)?;
                }
                assert_eq!(crate::journal::forget(w, &jkey)?, Some(record.len() as u64));
                assert_eq!(crate::journal::forget(w, &jkey)?, None);
                Ok(())
            })
            .unwrap();
            assert!(all(&s, JOURNAL).is_empty());
        }
        assert!(journals[0] == journals[1], "the same record, whole or in parts");
        let rows = crate::journal::decode(&journals[0]).unwrap();
        assert!(rows.len() > 500 && rows.windows(2).all(|w| (&w[0].0, &w[0].1) < (&w[1].0, &w[1].1)));
        assert!(rows.iter().all(|r| r.1.len() != 28), "what changed before the journal's start isn't in it");
    }

    /// A record an earlier version wrote (one row, a step for every change) is read, added to and taken back.
    #[test]
    fn a_record_of_an_earlier_version_is_read_and_added_to() {
        for part in [PART, 2_000] {
            let (_d, s) = store();
            let key = [&C.to_be_bytes()[..], b"row"].concat();
            let state = crate::schema::STATE;
            s.write(|w| {
                // The row was "a"; the block made it "b", then "c", then added one more.
                w.put(state, &key, b"c")?;
                w.put(state, b"\x00\x07new", b"x")?;
                let step = |old: &[u8]| UndoOp::Restore { table: state.into(), key: key.clone(), old: Some(old.to_vec()) };
                let ops = [step(b"a"), step(b"b"), UndoOp::Restore { table: state.into(), key: b"\x00\x07new".to_vec(), old: None }];
                w.put(UNDO, &k_block(C, 9), &encode(&ops))?;
                let l = Logged::block(w, Some((C, 9)), part);
                l.put(state, &key, b"d")?;
                change(&l, 6);
                l.finish()
            })
            .unwrap();
            assert_eq!(all(&s, UNDO).len() > 1, part != PART);
            s.write(|w| take_back(w, C, 9)).unwrap();
            assert_eq!(all(&s, state), vec![(key.clone(), b"a".to_vec())]);
            assert!(all(&s, crate::schema::OUTPUTS).is_empty() && all(&s, crate::schema::TXS).is_empty());
        }
    }

    /// The filters a pass saves come back as they were: every key known, the same false hits,
    /// the room charged; another tag, or a file cut short, loads nothing.
    #[test]
    fn filters_save_and_load() {
        let dir = std::env::temp_dir().join(format!("arcade-kf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f");
        let a = Overlay::new();
        a.set_track_room(64 << 20);
        a.track("t.one", 200_000);
        a.track_prefix("t.loc", 38, 1000);
        for i in 0u32..300_000 {
            a.add_stored("t.one", &i.to_be_bytes());
        }
        a.add_stored("t.loc", &[7u8; 50]);
        a.save_filters(&path, b"ord@5").unwrap();
        let b = Overlay::new();
        b.set_track_room(64 << 20);
        assert!(!b.load_filters(&path, b"ord@6"));
        assert!(b.load_filters(&path, b"ord@5"));
        assert_eq!(b.tracking_bytes(), a.tracking_bytes());
        assert_eq!(b.room.get(), (64 << 20) - a.tracking_bytes());
        for i in 0u32..300_000 {
            assert!(b.in_store("t.one", &i.to_be_bytes()));
        }
        let probe = |o: &Overlay| (1_000_000u32..1_100_000).filter(|i| o.in_store("t.one", &i.to_be_bytes())).count();
        assert_eq!(probe(&a), probe(&b));
        assert!(b.scan_store("t.loc", &[7u8; 38]) && !b.scan_store("t.loc", &[8u8; 38]));
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 9]).unwrap();
        let c = Overlay::new();
        c.set_track_room(64 << 20);
        assert!(!c.load_filters(&path, b"ord@5"));
        assert_eq!(c.room.get(), 64 << 20);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The key filter never says a stored key is absent; its false hits stay low with room (a
    /// fraction of a percent a filter), and grow with the overload (no cliff) when it is gone.
    #[test]
    fn key_filter_has_no_false_absent_and_few_false_hits() {
        let h = |i: u64| Overlay::key_hash(&i.to_be_bytes());
        // (room, keys expected, most false hits): from the smallest filter up (five of them), sized
        // at the start, and in 1 MB (filters for 512 Ki keys, the largest then takes twice its size).
        for (room, expect, max_fp) in [(64usize << 20, 0u64, 0.012), (64 << 20, 1_000_000, 0.004), (1 << 20, 0, 0.2)] {
            let room = Cell::new(room);
            let mut f = KeyFilter::new(expect, &room);
            assert!(f.is_empty());
            let n = 1_000_000u64;
            for i in 0..n {
                f.insert(h(i), &room);
            }
            assert!(!f.is_empty());
            assert!((0..n).all(|i| f.contains(h(i))), "a stored key reads as absent");
            let fp = (n..2 * n).filter(|&i| f.contains(h(i))).count() as f64 / n as f64;
            assert!(fp < max_fp, "false hits {fp} (room {}, full {})", room.get(), f.is_full());
            let tight = max_fp > 0.1;
            assert_eq!(f.is_full(), tight, "room left {}", room.get());
            assert!(f.bytes() <= if tight { 1 << 20 } else { 8 << 20 }, "{} bytes for a million keys", f.bytes());
        }
    }
}
