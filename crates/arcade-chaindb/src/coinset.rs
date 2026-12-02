//! The init pass's coin set in memory (crate::initpass), packed.
//!
//! It used to be two hash maps: each transaction with coins left by its full txid (48 bytes and
//! the map's spare room) and each coin by its stored key (block number, position, output) with
//! its value | height | coinbase | script in a heap box of its own (a 32-byte entry, the map's
//! spare room and a ~48-byte allocation). About 170 bytes for a one-coin transaction.
//!
//! Here a transaction with coins left is one record in a flat byte arena, its coins in it:
//!
//! - record: `kind` (1: hogex, 2: coinbase, 4: kept) | txid (32, in full) | b | p | coins left |
//!   the coins, by output number up;
//! - coin: vout | value | script, the numbers as LEB128 varints, the script as 0 + 20 bytes
//!   (exactly `76 a9 14 <20> 88 ac`), 1 + 20 bytes (exactly `a9 14 <20> 87`) or its length + 2
//!   and the bytes as they are;
//! - the coin's height is its block's (by block number, `heights`), the same for all its coins.
//!
//! The txid is matched in full, the coin by its output number, so nothing is matched by a
//! fingerprint. The table over the arena is open addressing (linear probing) of 8-byte slots:
//! the arena offset (40 bits) and 24 bits of the txid's keyed hash, which are also the slot's
//! home while the table has at most 2^24 slots (past that the home comes from the txid).
//!
//! A spend rewrites its record in place without the coin and leaves the freed tail as a gap
//! (`GAP1`: one byte, `GAP`: its length follows); a record spent out becomes a gap whole.
//! `compact` slides the records down over the gaps (in arena order, which is the order they
//! were made in). `bytes` is what the set holds: arena, table and heights, gaps included.

use crate::db::encode_coin;
use arcade_store::{Result, StoreError};
use std::hash::BuildHasher;

const HOGEX: u8 = 1;
const COINBASE: u8 = 2;
/// An older copy of a txid made again (BIP30): its coins stay, nothing can spend them.
const KEPT: u8 = 4;
const GAP1: u8 = 0x40;
const GAP: u8 = 0x80;

const OFF_BITS: u32 = 40;
const OFF_MASK: u64 = (1 << OFF_BITS) - 1;
const TAG_BITS: u32 = 24;
/// The arena may not reach this (offsets are 40 bits); `full` well before.
const ARENA_MAX: usize = (1 << OFF_BITS) - 2;
const ARENA_FULL: usize = ARENA_MAX - (4 << 30);
/// Compaction on its own once the gaps are half the records' bytes and at least this.
const MIN_GARBAGE: usize = if cfg!(test) { 1 } else { 64 << 20 };

fn err(s: &str) -> StoreError {
    StoreError::Other(s.into())
}

fn put_var(v: &mut Vec<u8>, mut x: u64) {
    while x >= 0x80 {
        v.push(x as u8 | 0x80);
        x >>= 7;
    }
    v.push(x as u8);
}

#[inline]
fn get_var(a: &[u8], i: &mut usize) -> u64 {
    let mut x = 0u64;
    let mut s = 0;
    loop {
        let b = a[*i];
        *i += 1;
        x |= u64::from(b & 0x7f) << s;
        if b < 0x80 {
            return x;
        }
        s += 7;
    }
}

fn put_script(v: &mut Vec<u8>, s: &[u8]) {
    if s.len() == 25 && s[..3] == [0x76, 0xa9, 0x14] && s[23..] == [0x88, 0xac] {
        v.push(0);
        v.extend_from_slice(&s[3..23]);
    } else if s.len() == 23 && s[..2] == [0xa9, 0x14] && s[22] == 0x87 {
        v.push(1);
        v.extend_from_slice(&s[2..22]);
    } else {
        put_var(v, s.len() as u64 + 2);
        v.extend_from_slice(s);
    }
}

/// The script at `i` (its form and bytes), `i` moved past it.
#[inline]
fn script_at<'a>(a: &'a [u8], i: &mut usize) -> (u64, &'a [u8]) {
    let t = get_var(a, i);
    let n = if t < 2 { 20 } else { (t - 2) as usize };
    let s = &a[*i..*i + n];
    *i += n;
    (t, s)
}

fn script_into(out: &mut Vec<u8>, t: u64, s: &[u8]) {
    match t {
        0 => {
            out.extend_from_slice(&[0x76, 0xa9, 0x14]);
            out.extend_from_slice(s);
            out.extend_from_slice(&[0x88, 0xac]);
        }
        1 => {
            out.extend_from_slice(&[0xa9, 0x14]);
            out.extend_from_slice(s);
            out.push(0x87);
        }
        _ => out.extend_from_slice(s),
    }
}

/// A record's head.
struct Head {
    kind: u8,
    b: u32,
    p: u32,
    /// Where the count of coins left is.
    n_at: usize,
    n: u32,
    /// Where its coins start.
    coins: usize,
}

/// One coin of a record, as `for_each` gives it.
pub(crate) struct Coin<'a> {
    pub txid: &'a [u8; 32],
    pub b: u32,
    pub p: u32,
    pub vout: u32,
    pub height: u32,
    pub hogex: bool,
    /// An older copy of a txid made again: nothing can spend it.
    pub kept: bool,
    /// value (LE) | height (LE) | coinbase | the full script (initpass's coin).
    pub full: &'a [u8],
}

pub(crate) struct CoinSet {
    arena: Vec<u8>,
    /// 0: empty; else tag << 40 | (offset + 1). A power of two long, or empty.
    slots: Vec<u64>,
    used: usize,
    hasher: std::collections::hash_map::RandomState,
    /// Each block number's height (the height of the coins it made).
    heights: Vec<u32>,
    /// Bytes in gaps.
    garbage: usize,
    coins: u64,
    /// The coins of the transaction being added, and their count.
    adding: Vec<u8>,
    adding_n: u32,
    scratch: Vec<u8>,
}

impl Default for CoinSet {
    fn default() -> Self {
        Self::new()
    }
}

impl CoinSet {
    pub(crate) fn new() -> Self {
        CoinSet {
            arena: Vec::new(),
            slots: Vec::new(),
            used: 0,
            hasher: Default::default(),
            heights: Vec::new(),
            garbage: 0,
            coins: 0,
            adding: Vec::new(),
            adding_n: 0,
            scratch: Vec::new(),
        }
    }

    /// Coins held.
    pub(crate) fn len(&self) -> u64 {
        self.coins
    }

    /// Bytes held: the arena's and the table's allocations and the heights (gaps included).
    pub(crate) fn bytes(&self) -> usize {
        self.arena.capacity() + self.slots.capacity() * 8 + self.heights.capacity() * 4 + self.adding.capacity() + self.scratch.capacity()
    }

    /// Bytes in gaps (`compact` gives them back).
    pub(crate) fn garbage(&self) -> usize {
        self.garbage
    }

    /// Past what the arena's offsets can address (taken as over any budget).
    pub(crate) fn full(&self) -> bool {
        self.arena.len() >= ARENA_FULL
    }

    /// Block number `b` is at height `h` (before the coins it makes are added).
    pub(crate) fn block(&mut self, b: u32, h: u32) {
        let i = b as usize;
        if self.heights.len() <= i {
            let want = (i + 1).max(self.heights.len() + self.heights.len() / 4);
            self.heights.reserve_exact(want - self.heights.len());
            self.heights.resize(want, 0);
        }
        self.heights[i] = h;
    }

    /// A coin of the transaction being added (outputs in order, up).
    pub(crate) fn push_coin(&mut self, vout: u32, value: u64, script: &[u8]) {
        put_var(&mut self.adding, u64::from(vout));
        put_var(&mut self.adding, value);
        put_script(&mut self.adding, script);
        self.adding_n += 1;
    }

    /// The transaction whose coins were pushed: added (nothing when it has none). A txid made
    /// again takes over; the older copy's coins stay, unspendable.
    pub(crate) fn finish_tx(&mut self, txid: &[u8; 32], b: u32, p: u32, hogex: bool, coinbase: bool) -> Result<()> {
        if self.adding_n == 0 {
            return Ok(());
        }
        let mut rec = std::mem::take(&mut self.scratch);
        rec.clear();
        rec.push(if hogex { HOGEX } else { 0 } | if coinbase { COINBASE } else { 0 });
        rec.extend_from_slice(txid);
        put_var(&mut rec, u64::from(b));
        put_var(&mut rec, u64::from(p));
        put_var(&mut rec, u64::from(self.adding_n));
        rec.extend_from_slice(&self.adding);
        self.coins += u64::from(self.adding_n);
        self.adding.clear();
        self.adding_n = 0;
        let off = self.arena.len();
        if off + rec.len() > ARENA_MAX {
            return Err(err("the coin set in memory is past what its arena can address"));
        }
        if self.arena.capacity() - off < rec.len() {
            let more = rec.len().max(self.arena.capacity() / 8).max(256);
            self.arena.reserve_exact(more);
        }
        self.arena.extend_from_slice(&rec);
        self.scratch = rec;
        let h = self.hash(txid);
        if let Some((i, old)) = self.find_h(txid, h) {
            self.arena[old] |= KEPT;
            self.slots[i] = (self.slots[i] & !OFF_MASK) | (off as u64 + 1);
            return Ok(());
        }
        if (self.used + 1) * 5 > self.slots.len() * 4 {
            self.grow();
        }
        let mask = self.slots.len() - 1;
        let mut i = self.home_h(h, mask);
        while self.slots[i] != 0 {
            i = (i + 1) & mask;
        }
        self.slots[i] = (h & ((1 << TAG_BITS) - 1)) << OFF_BITS | (off as u64 + 1);
        self.used += 1;
        Ok(())
    }

    /// Spend output `vout` of `txid`: its coin as initpass keeps it (when `want`) and whether
    /// it is a peg-out (an output past the first of a HogEx); None when the set has no such coin.
    pub(crate) fn spend(&mut self, txid: &[u8; 32], vout: u32, want: bool) -> Option<(Option<Box<[u8]>>, bool)> {
        let h = self.hash(txid);
        let (slot, off) = self.find_h(txid, h)?;
        let hd = self.head(off);
        let a = &self.arena;
        let mut q = hd.coins;
        let mut found = None;
        let mut left = hd.n;
        while left > 0 {
            let at = q;
            let v = get_var(a, &mut q) as u32;
            let value = get_var(a, &mut q);
            let (t, s) = script_at(a, &mut q);
            left -= 1;
            if v == vout {
                let coin = want.then(|| {
                    let mut x = Vec::with_capacity(13 + s.len() + 5);
                    x.extend_from_slice(&value.to_le_bytes());
                    x.extend_from_slice(&self.heights[hd.b as usize].to_le_bytes());
                    x.push((hd.kind & COINBASE != 0) as u8);
                    script_into(&mut x, t, s);
                    x.into_boxed_slice()
                });
                found = Some((at, q, coin));
                break;
            }
            if v > vout {
                return None;
            }
        }
        let (at, past, coin) = found?;
        let pegout = hd.kind & HOGEX != 0 && vout > 0;
        self.coins -= 1;
        if hd.n == 1 {
            let end = past;
            self.gap(off, end - off);
            self.remove_slot(slot);
            return Some((coin, pegout));
        }
        // The rest of the record, to its end.
        let mut end = past;
        for _ in 0..left {
            get_var(a, &mut end);
            get_var(a, &mut end);
            script_at(a, &mut end);
        }
        let mut rec = std::mem::take(&mut self.scratch);
        rec.clear();
        rec.extend_from_slice(&a[off..hd.n_at]);
        put_var(&mut rec, u64::from(hd.n - 1));
        rec.extend_from_slice(&a[hd.coins..at]);
        rec.extend_from_slice(&a[past..end]);
        self.arena[off..off + rec.len()].copy_from_slice(&rec);
        self.gap(off + rec.len(), end - off - rec.len());
        self.scratch = rec;
        Some((coin, pegout))
    }

    /// Compaction when the gaps are half the records' bytes or more.
    pub(crate) fn tidy(&mut self) {
        if self.garbage >= MIN_GARBAGE && self.garbage * 2 >= self.arena.len() - self.garbage {
            self.compact();
        }
    }

    /// Slide the records down over the gaps; the arena gives back what it no longer needs.
    pub(crate) fn compact(&mut self) {
        if self.garbage == 0 {
            return;
        }
        let mut r = 0usize;
        let mut w = 0usize;
        let len = self.arena.len();
        while r < len {
            let end = self.end_of(r);
            let kind = self.arena[r];
            if kind & (GAP | GAP1) == 0 {
                if w != r {
                    if kind & KEPT == 0 {
                        let txid: [u8; 32] = self.arena[r + 1..r + 33].try_into().unwrap();
                        let h = self.hash(&txid);
                        let i = self.slot_of(h, r).expect("a record the table has");
                        self.slots[i] = (self.slots[i] & !OFF_MASK) | (w as u64 + 1);
                    }
                    self.arena.copy_within(r..end, w);
                }
                w += end - r;
            }
            r = end;
        }
        self.arena.truncate(w);
        self.arena.shrink_to(w + w / 16);
        self.garbage = 0;
    }

    /// Every coin, record by record in arena order.
    pub(crate) fn for_each(&self, f: &mut dyn FnMut(Coin) -> Result<()>) -> Result<()> {
        let mut full = Vec::new();
        let mut r = 0usize;
        while r < self.arena.len() {
            let kind = self.arena[r];
            if kind & (GAP | GAP1) != 0 {
                r = self.end_of(r);
                continue;
            }
            let hd = self.head(r);
            let txid: &[u8; 32] = self.arena[r + 1..r + 33].try_into().unwrap();
            let height = self.heights[hd.b as usize];
            let mut q = hd.coins;
            for _ in 0..hd.n {
                let vout = get_var(&self.arena, &mut q) as u32;
                let value = get_var(&self.arena, &mut q);
                let (t, s) = script_at(&self.arena, &mut q);
                full.clear();
                full.extend_from_slice(&value.to_le_bytes());
                full.extend_from_slice(&height.to_le_bytes());
                full.push((kind & COINBASE != 0) as u8);
                script_into(&mut full, t, s);
                f(Coin { txid, b: hd.b, p: hd.p, vout, height, hogex: kind & HOGEX != 0, kept: kind & KEPT != 0, full: &full })?;
            }
            r = q;
        }
        Ok(())
    }

    /// The coin set as OUTPUTS rows of chain `c`, in key order.
    pub(crate) fn into_rows(mut self, c: u16) -> Rows {
        self.compact();
        self.slots = Vec::new();
        self.scratch = Vec::new();
        self.adding = Vec::new();
        // Records are in the order they were made: by block number too unless the blocks were
        // stored out of height order.
        let mut recs: Vec<(u64, u64)> = Vec::new();
        let mut sorted = true;
        let mut last = None;
        let mut r = 0usize;
        while r < self.arena.len() {
            let hd = self.head(r);
            let k = u64::from(hd.b) << 32 | u64::from(hd.p);
            sorted &= last.is_none_or(|l| l < k);
            last = Some(k);
            r = self.end_of(r);
        }
        if !sorted {
            r = 0;
            while r < self.arena.len() {
                let hd = self.head(r);
                recs.push((u64::from(hd.b) << 32 | u64::from(hd.p), r as u64));
                r = self.end_of(r);
            }
            recs.sort_unstable();
        }
        Rows::Set(Box::new(SetRows { left: self.coins, set: self, c, order: recs, next_rec: 0, at: 0, cur: None, script: Vec::new() }))
    }

    fn hash(&self, txid: &[u8; 32]) -> u64 {
        self.hasher.hash_one(txid)
    }

    fn home_h(&self, h: u64, mask: usize) -> usize {
        (h & mask as u64) as usize
    }

    /// The home slot of what slot `s` holds, in a table of `mask + 1` slots.
    fn home_of(&self, s: u64, mask: usize) -> usize {
        if mask < (1 << TAG_BITS) {
            ((s >> OFF_BITS) as usize) & mask
        } else {
            let off = ((s & OFF_MASK) - 1) as usize;
            let txid: [u8; 32] = self.arena[off + 1..off + 33].try_into().unwrap();
            self.home_h(self.hash(&txid), mask)
        }
    }

    fn find_h(&self, txid: &[u8; 32], h: u64) -> Option<(usize, usize)> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let tag = h & ((1 << TAG_BITS) - 1);
        let mut i = self.home_h(h, mask);
        loop {
            let s = self.slots[i];
            if s == 0 {
                return None;
            }
            if s >> OFF_BITS == tag {
                let off = ((s & OFF_MASK) - 1) as usize;
                if self.arena[off + 1..off + 33] == txid[..] {
                    return Some((i, off));
                }
            }
            i = (i + 1) & mask;
        }
    }

    /// The slot holding the record at `off` (txid hash `h`), without reading the arena.
    fn slot_of(&self, h: u64, off: usize) -> Option<usize> {
        let mask = self.slots.len().checked_sub(1)?;
        let want = off as u64 + 1;
        let mut i = self.home_h(h, mask);
        loop {
            let s = self.slots[i];
            if s == 0 {
                return None;
            }
            if s & OFF_MASK == want {
                return Some(i);
            }
            i = (i + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let n = (self.slots.len() * 2).max(16);
        let old = std::mem::replace(&mut self.slots, vec![0u64; n]);
        let mask = n - 1;
        for s in old.into_iter().filter(|s| *s != 0) {
            let mut i = self.home_of(s, mask);
            while self.slots[i] != 0 {
                i = (i + 1) & mask;
            }
            self.slots[i] = s;
        }
    }

    /// Empty slot `i`, shifting back the slots after it that would no longer be found.
    fn remove_slot(&mut self, mut i: usize) {
        let mask = self.slots.len() - 1;
        let mut j = i;
        loop {
            j = (j + 1) & mask;
            let s = self.slots[j];
            if s == 0 {
                break;
            }
            let k = self.home_of(s, mask);
            // Move it back unless its home is cyclically in (i, j].
            let stays = if i <= j { i < k && k <= j } else { i < k || k <= j };
            if !stays {
                self.slots[i] = s;
                i = j;
            }
        }
        self.slots[i] = 0;
        self.used -= 1;
    }

    fn gap(&mut self, at: usize, n: usize) {
        if n == 0 {
            return;
        }
        self.garbage += n;
        if n == 1 {
            self.arena[at] = GAP1;
            return;
        }
        let mut v = Vec::with_capacity(10);
        v.push(GAP);
        put_var(&mut v, n as u64);
        debug_assert!(v.len() <= n);
        self.arena[at..at + v.len()].copy_from_slice(&v);
    }

    fn head(&self, off: usize) -> Head {
        let a = &self.arena;
        let mut q = off + 33;
        let b = get_var(a, &mut q) as u32;
        let p = get_var(a, &mut q) as u32;
        let n_at = q;
        let n = get_var(a, &mut q) as u32;
        Head { kind: a[off], b, p, n_at, n, coins: q }
    }

    /// Where the record or gap at `off` ends.
    fn end_of(&self, off: usize) -> usize {
        let a = &self.arena;
        match a[off] {
            GAP1 => off + 1,
            GAP => {
                let mut q = off + 1;
                off + get_var(a, &mut q) as usize
            }
            _ => {
                let hd = self.head(off);
                let mut q = hd.coins;
                for _ in 0..hd.n {
                    get_var(a, &mut q);
                    get_var(a, &mut q);
                    script_at(a, &mut q);
                }
                q
            }
        }
    }
}

/// The coin set's rows in key order, made one at a time (each coin's key is chain | b | p |
/// vout, its value as `encode_coin` makes it).
pub(crate) struct SetRows {
    set: CoinSet,
    c: u16,
    /// (b | p, offset) by key when the arena isn't in key order; empty when it is.
    order: Vec<(u64, u64)>,
    next_rec: usize,
    /// The next record's offset (arena order).
    at: usize,
    /// The record being read: (head, where its next coin is, coins left in it).
    cur: Option<(Head, usize, u32)>,
    script: Vec<u8>,
    left: u64,
}

pub(crate) enum Rows {
    Sorted(std::vec::IntoIter<(Vec<u8>, Vec<u8>)>),
    Set(Box<SetRows>),
}

impl Rows {
    /// Rows still to come.
    pub(crate) fn len(&self) -> usize {
        match self {
            Rows::Sorted(v) => v.len(),
            Rows::Set(s) => s.left as usize,
        }
    }
}

impl Iterator for Rows {
    type Item = (Vec<u8>, Vec<u8>);
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Rows::Sorted(v) => v.next(),
            Rows::Set(s) => s.next(),
        }
    }
}

impl SetRows {
    fn next(&mut self) -> Option<(Vec<u8>, Vec<u8>)> {
        loop {
            if let Some((hd, q, n)) = self.cur.as_mut() {
                if *n > 0 {
                    *n -= 1;
                    let a = &self.set.arena;
                    let vout = get_var(a, q) as u32;
                    let value = get_var(a, q);
                    let (t, s) = script_at(a, q);
                    self.script.clear();
                    script_into(&mut self.script, t, s);
                    let mut k = Vec::with_capacity(14);
                    k.extend_from_slice(&self.c.to_be_bytes());
                    k.extend_from_slice(&hd.b.to_be_bytes());
                    k.extend_from_slice(&hd.p.to_be_bytes());
                    k.extend_from_slice(&vout.to_be_bytes());
                    self.left -= 1;
                    return Some((k, encode_coin(value, self.set.heights[hd.b as usize], hd.kind & COINBASE != 0, &self.script)));
                }
            }
            let off = if self.order.is_empty() {
                if self.at >= self.set.arena.len() {
                    return None;
                }
                let off = self.at;
                self.at = self.set.end_of(off);
                off
            } else {
                let (_, off) = *self.order.get(self.next_rec)?;
                self.next_rec += 1;
                off as usize
            };
            let hd = self.set.head(off);
            let (q, n) = (hd.coins, hd.n);
            self.cur = Some((hd, q, n));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The set as the replay kept it before: transactions by txid, coins by stored key.
    #[derive(Default)]
    struct Model {
        live: HashMap<[u8; 32], (u32, u32, u32, bool)>,
        coins: HashMap<[u8; 12], Box<[u8]>>,
    }

    fn pos_key(b: u32, p: u32, vout: u32) -> [u8; 12] {
        let mut k = [0u8; 12];
        k[..4].copy_from_slice(&b.to_be_bytes());
        k[4..8].copy_from_slice(&p.to_be_bytes());
        k[8..].copy_from_slice(&vout.to_be_bytes());
        k
    }

    fn full(value: u64, height: u32, coinbase: bool, script: &[u8]) -> Vec<u8> {
        let mut v = value.to_le_bytes().to_vec();
        v.extend_from_slice(&height.to_le_bytes());
        v.push(coinbase as u8);
        v.extend_from_slice(script);
        v
    }

    fn script(r: &mut Rng, pool: &[Vec<u8>]) -> Vec<u8> {
        match r.below(10) {
            0..=4 => pool[(r.below(pool.len() as u64) * r.below(pool.len() as u64) / pool.len() as u64) as usize].clone(),
            5 => {
                // Near misses of the two templates.
                let mut s = pool[0].clone();
                let i = r.below(s.len() as u64) as usize;
                s[i] ^= 1 << r.below(8);
                s
            }
            6 => vec![0u8; [0, 1, 22, 24, 26][r.below(5) as usize]],
            7 => (0..[200usize, 520, 10_000][r.below(3) as usize]).map(|_| r.next() as u8).collect(),
            _ => {
                let mut s = if r.below(2) == 0 { vec![0x76, 0xa9, 0x14] } else { vec![0xa9, 0x14] };
                s.extend((0..20).map(|_| r.next() as u8));
                s.extend_from_slice(if s[0] == 0x76 { &[0x88, 0xac][..] } else { &[0x87][..] });
                s
            }
        }
    }

    fn model_rows(m: &Model, c: u16) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut v: Vec<(Vec<u8>, Vec<u8>)> = m
            .coins
            .iter()
            .map(|(k, x)| {
                let mut key = c.to_be_bytes().to_vec();
                key.extend_from_slice(k);
                let value = u64::from_le_bytes(x[0..8].try_into().unwrap());
                let height = u32::from_le_bytes(x[8..12].try_into().unwrap());
                (key, encode_coin(value, height, x[12] != 0, &x[13..]))
            })
            .collect();
        v.sort_unstable();
        v
    }

    /// Random adds and spends (txids made again, scripts shared, long and near-template ones,
    /// blocks stored out of height order) against the older maps: the same spends, coins and rows.
    #[test]
    fn coin_set_matches_the_maps() {
        for seed in [1u64, 7, 99, 12345] {
            let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
            let mut pool: Vec<Vec<u8>> = (0..30).map(|i| {
                let mut s = vec![0x76, 0xa9, 0x14];
                s.extend([i as u8; 20]);
                s.extend([0x88, 0xac]);
                s
            }).collect();
            pool.push(vec![0x51]);
            pool.push((0..100).map(|i| i as u8).collect());
            let mut set = CoinSet::new();
            let mut m = Model::default();
            let mut txids: Vec<[u8; 32]> = Vec::new();
            let shuffled = seed % 2 == 0;
            for h in 1..=400u32 {
                let b = if shuffled { (h * 7919) % 1009 + 1 } else { h };
                set.block(b, h);
                for p in 0..(1 + r.below(6) as u32) {
                    // Spends: known txids (some vouts not there), now and then an unknown one.
                    if p > 0 {
                        for _ in 0..r.below(4) {
                            let txid = if txids.is_empty() || r.below(20) == 0 { [r.next() as u8; 32] } else { txids[r.below(txids.len() as u64) as usize] };
                            let vout = r.below(5) as u32;
                            let want = r.below(2) == 0;
                            let got = set.spend(&txid, vout, want);
                            let exp = m.live.get_mut(&txid).and_then(|l| {
                                let x = m.coins.remove(&pos_key(l.0, l.1, vout))?;
                                l.2 -= 1;
                                Some((x, l.3 && vout > 0, l.2 == 0))
                            });
                            match (got, exp) {
                                (None, None) => {}
                                (Some((x, peg)), Some((y, peg2, last))) => {
                                    assert_eq!(peg, peg2);
                                    if want {
                                        assert_eq!(x.unwrap(), y);
                                    } else {
                                        assert!(x.is_none());
                                    }
                                    if last {
                                        m.live.remove(&txid);
                                    }
                                }
                                (g, e) => panic!("seed {seed} h {h}: set {:?} maps {:?}", g.is_some(), e.is_some()),
                            }
                        }
                    }
                    // Outputs: a txid made again now and then.
                    let txid = if !txids.is_empty() && r.below(25) == 0 { txids[r.below(txids.len() as u64) as usize] } else {
                        let mut t = [0u8; 32];
                        for c in t.chunks_mut(8) {
                            c.copy_from_slice(&r.next().to_le_bytes());
                        }
                        t
                    };
                    let (hogex, coinbase) = (r.below(8) == 0, p == 0);
                    let mut left = 0;
                    for vout in 0..r.below(7) as u32 {
                        if r.below(4) == 0 {
                            continue; // unspendable
                        }
                        let value = match r.below(3) {
                            0 => 100_000,
                            1 => r.next(),
                            _ => r.below(1000),
                        };
                        let s = script(&mut r, &pool);
                        set.push_coin(vout, value, &s);
                        m.coins.insert(pos_key(b, p, vout), full(value, h, coinbase, &s).into_boxed_slice());
                        left += 1;
                    }
                    set.finish_tx(&txid, b, p, hogex, coinbase).unwrap();
                    if left > 0 {
                        m.live.insert(txid, (b, p, left, hogex));
                        txids.push(txid);
                    }
                }
                assert_eq!(set.len(), m.coins.len() as u64);
                if h % 50 == 0 {
                    set.compact();
                } else {
                    set.tidy();
                }
            }
            // Every coin as the spill gives it.
            let mut seen: Vec<([u8; 12], Vec<u8>, bool)> = Vec::new();
            set.for_each(&mut |x| {
                if !x.kept {
                    let l = m.live[x.txid];
                    assert_eq!((l.0, l.1, l.3), (x.b, x.p, x.hogex));
                }
                assert_eq!(u32::from_le_bytes(x.full[8..12].try_into().unwrap()), x.height);
                seen.push((pos_key(x.b, x.p, x.vout), x.full.to_vec(), x.kept));
                Ok(())
            })
            .unwrap();
            assert_eq!(seen.len(), m.coins.len());
            for (k, x, kept) in &seen {
                assert_eq!(&m.coins[k][..], &x[..]);
                let l = m.live.values().any(|l| l.0 == be(k, 0) && l.1 == be(k, 4));
                assert_eq!(!kept, l, "kept only for an older copy");
            }
            let rows = set.into_rows(3);
            assert_eq!(rows.len(), m.coins.len());
            assert!(rows.eq(model_rows(&m, 3)), "seed {seed}: the rows");
        }
    }

    fn be(k: &[u8], i: usize) -> u32 {
        u32::from_be_bytes(k[i..i + 4].try_into().unwrap())
    }

    /// The address build's extract has a budget of its own while both fit in half the memory.
    #[test]
    fn the_extract_has_its_own_budget_when_both_fit() {
        use crate::initpass::beside_extract;
        let g = 1usize << 30;
        assert_eq!(beside_extract(4 * g, 3 * g, Some(46 << 30)), 4 * g);
        assert_eq!(beside_extract(20 * g, 3 * g, Some(46 << 30)), 20 * g);
        assert_eq!(beside_extract(22 * g, 3 * g, Some(46 << 30)), 19 * g);
        assert_eq!(beside_extract(4 * g, 3 * g, Some(7 << 30)), g);
        assert_eq!(beside_extract(4 * g, 3 * g, None), g);
        assert_eq!(beside_extract(2 * g, 3 * g, Some(7 << 30)), 0);
    }

    /// A table past 2^24 slots finds each slot's home from its txid.
    #[test]
    fn coin_set_big_table() {
        let mut set = CoinSet::new();
        set.block(1, 1);
        let n = 14_000_000u32;
        let txid = |i: u32| {
            let mut t = [0u8; 32];
            t[..4].copy_from_slice(&i.to_le_bytes());
            t
        };
        for i in 0..n {
            set.push_coin(0, u64::from(i), &[0x51]);
            set.finish_tx(&txid(i), 1, i, false, false).unwrap();
        }
        assert!(set.slots.len() > 1 << TAG_BITS);
        for i in (0..n).step_by(3) {
            assert!(set.spend(&txid(i), 0, false).is_some(), "{i}");
        }
        for i in 0..n {
            assert_eq!(set.spend(&txid(i), 0, false).is_some(), i % 3 != 0, "{i}");
        }
        assert_eq!(set.len(), 0);
    }

    /// The bytes held from the start (VmRSS / VmHWM, kB) and when read.
    fn status_kb(field: &str) -> u64 {
        std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with(field)).and_then(|l| l.split_whitespace().nth(1)?.parse().ok()).unwrap()
    }

    fn txid_of(n: u32) -> [u8; 32] {
        let mut t = [0u8; 32];
        let mut x = u64::from(n) ^ 0x5bd1e995;
        for c in t.chunks_mut(8) {
            x = x.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            c.copy_from_slice(&(z ^ (z >> 31)).to_le_bytes());
        }
        t
    }

    /// Bytes per coin of the coin set, the older maps (ARCADE_BENCH_LAYOUT=old) or this one
    /// (new), on a synthetic Dogecoin-like set grown to ARCADE_BENCH_COINS coins (default 4M):
    /// mostly one- and two-output transactions, 30% dust, 85% P2PKH paying a skewed pool of
    /// addresses (a few take most), 10% P2SH, 5% others; each transaction spends 0-2 random
    /// coins. Then the rows the build writes, made from it. Run each layout in its own process:
    /// `cargo test -p arcade-chaindb --release --lib coin_set_bytes_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn coin_set_bytes_timing() {
        let n: usize = std::env::var("ARCADE_BENCH_COINS").ok().and_then(|v| v.parse().ok()).unwrap_or(4_000_000);
        let old = std::env::var("ARCADE_BENCH_LAYOUT").is_ok_and(|v| v == "old");
        // The live outpoints (tx number, vout), touched before the baseline.
        let mut outs: Vec<(u32, u32)> = vec![(0, 0); n + n / 2];
        outs.clear();
        let mut r = Rng(0x2545F4914F6CDD1D);
        let pool = (n / 4).max(1) as u64;
        let script = |r: &mut Rng, s: &mut Vec<u8>| {
            s.clear();
            match r.below(100) {
                0..=84 => {
                    // Skewed: u^3 puts most payments on a few addresses.
                    let u = (r.below(1 << 20) as f64) / (1u64 << 20) as f64;
                    let a = ((u * u * u) * pool as f64) as u64;
                    s.extend_from_slice(&[0x76, 0xa9, 0x14]);
                    s.extend_from_slice(&txid_of(a as u32)[..20]);
                    s.extend_from_slice(&[0x88, 0xac]);
                }
                85..=94 => {
                    s.extend_from_slice(&[0xa9, 0x14]);
                    s.extend_from_slice(&txid_of(r.next() as u32)[..20]);
                    s.push(0x87);
                }
                95..=97 => {
                    s.push(0x21);
                    s.extend_from_slice(&txid_of(r.next() as u32));
                    s.push(2);
                    s.push(0xac);
                }
                _ => {
                    s.extend_from_slice(&[0x51, 0x21]);
                    for _ in 0..3 {
                        s.extend_from_slice(&txid_of(r.next() as u32)[..]);
                        s.push(3);
                    }
                    s.extend_from_slice(&[0x53, 0xae]);
                }
            }
        };
        let value = |r: &mut Rng| if r.below(10) < 3 { 100_000 } else { 1 + (r.next() >> (r.below(40) + 20)) };
        let rss0 = status_kb("VmRSS:");
        let t = std::time::Instant::now();
        let mut set = CoinSet::new();
        let mut m = Model::default();
        let (mut txs, mut spent, mut made) = (0u32, 0u64, 0u64);
        let mut sc = Vec::new();
        let mut h = 1u32;
        let mut live_n = 0usize;
        while live_n < n {
            if txs % 200 == 0 {
                h += 1;
                if !old {
                    set.tidy();
                    set.block(h, h);
                }
            }
            let spends = match r.below(10) { 0..=3 => 0, 4..=8 => 1, _ => 2 };
            for _ in 0..spends.min(outs.len()) {
                let i = r.below(outs.len() as u64) as usize;
                let (tn, vout) = outs.swap_remove(i);
                let txid = txid_of(tn);
                if old {
                    let l = m.live.get_mut(&txid).unwrap();
                    let x = m.coins.remove(&pos_key(l.0, l.1, vout)).unwrap();
                    l.2 -= 1;
                    if l.2 == 0 {
                        m.live.remove(&txid);
                    }
                    drop(x);
                } else {
                    set.spend(&txid, vout, false).unwrap();
                }
                spent += 1;
            }
            let k = match r.below(20) { 0..=10 => 1, 11..=17 => 2, _ => 3 + r.below(10) as u32 };
            let txid = txid_of(txs);
            for vout in 0..k {
                script(&mut r, &mut sc);
                let v = value(&mut r);
                if old {
                    m.coins.insert(pos_key(h, txs % 200, vout), full(v, h, false, &sc).into_boxed_slice());
                } else {
                    set.push_coin(vout, v, &sc);
                }
                outs.push((txs, vout));
            }
            if old {
                m.live.insert(txid, (h, txs % 200, k, false));
            } else {
                set.finish_tx(&txid, h, txs % 200, false, false).unwrap();
            }
            made += u64::from(k);
            txs += 1;
            live_n = outs.len();
        }
        let took = t.elapsed();
        let rss1 = status_kb("VmRSS:");
        let with_coins = if old { m.live.len() } else { set.used };
        let per = (rss1 - rss0) as f64 * 1024.0 / live_n as f64;
        eprintln!(
            "{} layout: {live_n} coins in {with_coins} transactions ({made} made, {spent} spent, {txs} txs) · RSS +{} MB = {per:.1} bytes/coin · {}{:.0} ns per tx",
            if old { "old" } else { "new" },
            (rss1 - rss0) / 1024,
            if old { format!("counted {} MB (80/72 per coin/tx + bytes) · ", (m.coins.values().map(|x| x.len() + 80).sum::<usize>() + m.live.len() * 72) >> 20) } else { format!("bytes() {} MB · ", set.bytes() >> 20) },
            took.as_nanos() as f64 / f64::from(txs)
        );
        if !old {
            let t = std::time::Instant::now();
            set.compact();
            eprintln!(
                "compacted in {:.2} s: arena {} MB ({:.1} bytes/tx + /coin), table {} MB ({:.1} bytes/tx), bytes() {} MB = {:.1} bytes/coin",
                t.elapsed().as_secs_f64(),
                set.arena.len() >> 20,
                set.arena.len() as f64 / with_coins as f64,
                (set.slots.len() * 8) >> 20,
                (set.slots.len() * 8) as f64 / with_coins as f64,
                set.bytes() >> 20,
                set.bytes() as f64 / live_n as f64
            );
        }
        // The rows the build writes, from the set.
        drop(outs);
        let t = std::time::Instant::now();
        let mut rows = 0u64;
        let mut sum = 0u64;
        if old {
            let v = model_rows(&m, 1);
            drop(m);
            for (k, x) in v {
                rows += 1;
                sum = sum.wrapping_add(k.len() as u64 + x.len() as u64);
            }
        } else {
            for (k, x) in set.into_rows(1) {
                rows += 1;
                sum = sum.wrapping_add(k.len() as u64 + x.len() as u64);
            }
        }
        eprintln!("rows: {rows} ({sum} bytes) in {:.2} s · peak RSS {} MB over the start", t.elapsed().as_secs_f64(), (status_kb("VmHWM:") - rss0) / 1024);
    }
}
