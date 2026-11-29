//! Litecoin MWEB roots, checked over the stored chain (a chain whose format has MWEB: ltc, ltctest,
//! jkc). docs/MWEB.md.
//!
//! Every MWEB header commits to its block's body and to the MWEB coin set by three roots
//! (arcade_chain::mweb): the kernel root needs only the block and is checked with the block's
//! other context-free checks; the output root and the leafset root need every MWEB output since
//! MWEB began. This pass keeps that state and checks both roots block by block, in height order:
//!
//! - It follows the main chain like an index: [`ChainDb::mweb_step`] takes up to `max` blocks (or
//!   `budget` of time) from where it is, reading only each block's MWEB bytes (its meta row), and
//!   writes the new state in one write. The same pass serves a chain synced block by block, an init
//!   install (its blocks stored in any order, then built) and a chain synced before this existed.
//! - State per chain: the unspent MWEB outputs ([`MWEB_UTXO`], id -> leaf), the leafset in 4 KiB
//!   pieces ([`MWEB_LEAF`]), and in STATE "mweb:pass" the height and hash it is at with the output
//!   MMR's peaks. Each block it takes leaves an undo row ([`MWEB_UNDO`]) for the newest
//!   [`KEEP_UNDO`] heights; a reorg takes blocks back off with them, and one deeper than that starts
//!   the pass again from MWEB's first block.
//! - A block whose body doesn't match its roots (a damaged or made-up extension block: the header
//!   is the one the proof of work names, through the HogEx) stops the pass under it and is kept in
//!   STATE "mweb:bad" with the reason; each later step tries that block again. [`MwebStatus`] says
//!   where things stand; an install isn't done until the pass is at the tip.

use crate::db::{parse_meta, ChainDb, Rd, STOPPING};
use crate::schema::*;
use arcade_chain::mweb::{first_height, MwebBlock, MwebUndo, Mmr, Roots, Unspent};
use arcade_chain::params::ChainParams;
use arcade_chain::Hash256;
use arcade_store::key::be_u32;
use arcade_store::{KeyBuf, Result, StoreError};
use std::collections::{BTreeSet, HashMap};

const PASS: &str = "mweb:pass";
const BAD: &str = "mweb:bad";
/// Leafset bytes per row.
const PIECE: usize = 4096;
/// Undo rows kept: deeper than the chain can be taken back (crate::db::UNDO_DEPTH), with room.
pub const KEEP_UNDO: u32 = crate::db::UNDO_DEPTH + 100;

#[cfg(test)]
thread_local! {
    /// Tests: MWEB's first height on any chain (made-up chains have no MWEB format).
    pub(crate) static TEST_FIRST: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// MWEB's first height on this chain, if it has MWEB.
fn first_of(params: &ChainParams) -> Option<u32> {
    #[cfg(test)]
    if let Some(f) = TEST_FIRST.with(|t| t.get()) {
        return Some(f);
    }
    first_height(params.key).filter(|_| params.format.mweb)
}

fn k_utxo(c: u16, id: &[u8; 32]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(id).done()
}
fn k_piece(c: u16, i: u32) -> Vec<u8> {
    KeyBuf::new().u16(c).u32(i).done()
}

/// Where the pass is: the block it has taken last, and the output MMR after it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pass {
    height: u32,
    hash: Hash256,
    outputs: Mmr,
}

fn put_mmr(v: &mut Vec<u8>, m: &Mmr) {
    v.extend_from_slice(&m.leaves.to_be_bytes());
    v.push(m.peaks.len() as u8);
    for (h, p) in &m.peaks {
        v.push(*h as u8);
        v.extend_from_slice(p);
    }
}

fn get_mmr(v: &[u8], at: &mut usize) -> Option<Mmr> {
    let leaves = u64::from_be_bytes(v.get(*at..*at + 8)?.try_into().ok()?);
    let n = *v.get(*at + 8)? as usize;
    *at += 9;
    let mut peaks = Vec::with_capacity(n);
    for _ in 0..n {
        let h = *v.get(*at)? as u32;
        peaks.push((h, v.get(*at + 1..*at + 33)?.try_into().ok()?));
        *at += 33;
    }
    Some(Mmr { leaves, peaks })
}

fn encode_pass(p: &Pass) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + 32 + 9 + 33 * p.outputs.peaks.len());
    v.extend_from_slice(&p.height.to_be_bytes());
    v.extend_from_slice(&p.hash.0);
    put_mmr(&mut v, &p.outputs);
    v
}

fn decode_pass(v: &[u8]) -> Option<Pass> {
    let height = be_u32(v.get(..4)?, 0);
    let hash = Hash256(v.get(4..36)?.try_into().ok()?);
    let mut at = 36;
    Some(Pass { height, hash, outputs: get_mmr(v, &mut at)? })
}

/// An undo row: the block's hash and its parent's, then what it changed.
fn encode_undo(hash: &Hash256, prev: &Hash256, u: &MwebUndo) -> Vec<u8> {
    let mut v = Vec::with_capacity(64 + 9 + 33 * 40 + 4 + 32 * u.added.len() + 4 + 40 * u.spent.len());
    v.extend_from_slice(&hash.0);
    v.extend_from_slice(&prev.0);
    put_mmr(&mut v, &u.outputs_before);
    v.extend_from_slice(&(u.added.len() as u32).to_be_bytes());
    for id in &u.added {
        v.extend_from_slice(id);
    }
    v.extend_from_slice(&(u.spent.len() as u32).to_be_bytes());
    for (id, leaf) in &u.spent {
        v.extend_from_slice(id);
        v.extend_from_slice(&leaf.to_be_bytes());
    }
    v
}

fn decode_undo(v: &[u8]) -> Option<(Hash256, Hash256, MwebUndo)> {
    let hash = Hash256(v.get(..32)?.try_into().ok()?);
    let prev = Hash256(v.get(32..64)?.try_into().ok()?);
    let mut at = 64;
    let outputs_before = get_mmr(v, &mut at)?;
    let n = be_u32(v.get(at..at + 4)?, 0) as usize;
    at += 4;
    let mut added = Vec::with_capacity(n);
    for _ in 0..n {
        added.push(v.get(at..at + 32)?.try_into().ok()?);
        at += 32;
    }
    let n = be_u32(v.get(at..at + 4)?, 0) as usize;
    at += 4;
    let mut spent = Vec::with_capacity(n);
    for _ in 0..n {
        let id: [u8; 32] = v.get(at..at + 32)?.try_into().ok()?;
        spent.push((id, u64::from_be_bytes(v.get(at + 32..at + 40)?.try_into().ok()?)));
        at += 40;
    }
    Some((hash, prev, MwebUndo { outputs_before, added, spent }))
}

/// The unspent outputs as the store has them, with this step's changes on top.
struct Overlay<'a> {
    db: &'a ChainDb,
    c: u16,
    changes: HashMap<[u8; 32], Option<u64>>,
    err: Option<StoreError>,
}

impl Unspent for Overlay<'_> {
    fn take(&mut self, id: &[u8; 32]) -> Option<u64> {
        let now = match self.changes.get(id) {
            Some(v) => *v,
            None => match self.db.store(self.c).read(|r| r.get(MWEB_UTXO, &k_utxo(self.c, id))) {
                Ok(v) => v.map(|b| u64::from_be_bytes(b[..8].try_into().unwrap())),
                Err(e) => {
                    self.err.get_or_insert(e);
                    None
                }
            },
        };
        if now.is_some() {
            self.changes.insert(*id, None);
        }
        now
    }
    fn put(&mut self, id: [u8; 32], leaf: u64) {
        self.changes.insert(id, Some(leaf));
    }
}

/// Where the MWEB roots pass stands on a chain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MwebStatus {
    /// The chain has MWEB blocks to check.
    pub mweb: bool,
    /// MWEB's first height on the chain.
    pub first: u32,
    /// The height checked up to (every block from `first` to it matches its roots); None before
    /// the pass starts.
    pub at: Option<u32>,
    pub tip: u32,
    /// MWEB outputs made so far (the output MMR's leaves) and unspent now.
    pub outputs: u64,
    /// The block the pass stopped at, and why: its MWEB body doesn't match its header.
    pub bad: Option<(u32, String)>,
    /// What it waits for, if anything.
    pub why: Option<String>,
}

impl MwebStatus {
    /// Every MWEB block of the main chain checked (true on a chain without MWEB).
    pub fn done(&self) -> bool {
        !self.mweb || self.tip < self.first || self.at.is_some_and(|a| a >= self.tip)
    }
}

impl ChainDb {
    pub fn mweb_status(&self, params: &ChainParams) -> Result<MwebStatus> {
        let c = params.chain_no;
        let Some(first) = first_of(params) else { return Ok(MwebStatus::default()) };
        let tip = self.tip(c)?.map(|t| t.height).unwrap_or(0);
        let (pass, bad) = self.store(c).read(|r| Ok((r.get(STATE, &k_state(c, PASS))?, r.get(STATE, &k_state(c, BAD))?)))?;
        let pass = pass.and_then(|v| decode_pass(&v));
        let bad = bad.filter(|v| v.len() >= 36).map(|v| (be_u32(&v, 0), String::from_utf8_lossy(&v[36..]).into_owned()));
        let mut s = MwebStatus { mweb: true, first, at: pass.as_ref().map(|p| p.height), tip, outputs: pass.as_ref().map_or(0, |p| p.outputs.leaves), bad, why: None };
        if !s.done() {
            s.why = Some(match (&s.bad, s.at) {
                (Some((h, why)), _) => format!("block {h}'s MWEB body doesn't match its header: {why}"),
                (None, None) => "its MWEB blocks are not checked yet".into(),
                (None, Some(a)) => format!("checking its MWEB blocks: block {a} of {tip}"),
            });
        }
        Ok(s)
    }

    /// The whole leafset as stored.
    fn mweb_leafset<R: Rd>(r: &R, c: u16) -> Result<Vec<u8>> {
        let mut v = Vec::new();
        for (k, piece) in r.scan(MWEB_LEAF, &k_chain(c))? {
            let i = be_u32(&k, 2) as usize;
            if v.len() < i * PIECE {
                v.resize(i * PIECE, 0);
            }
            v.truncate(i * PIECE);
            v.extend_from_slice(&piece);
        }
        Ok(v)
    }

    /// Forget the pass and its state: it starts again from MWEB's first block.
    pub(crate) fn mweb_reset(&self, c: u16) -> Result<()> {
        self.wstore(c)?.write(|w| {
            for t in [MWEB_UTXO, MWEB_LEAF, MWEB_UNDO] {
                for (k, _) in w.scan_prefix(t, &k_chain(c))? {
                    w.del(t, &k)?;
                }
            }
            w.del(STATE, &k_state(c, PASS))?;
            w.del(STATE, &k_state(c, BAD))?;
            Ok(())
        })
    }

    /// One step of the pass (see the module notes): back down to the main chain after a reorg,
    /// then up to `max` blocks or `budget` of reading, then one write. Returns where things stand.
    pub fn mweb_step(&self, params: &ChainParams, max: u32, budget: std::time::Duration) -> Result<MwebStatus> {
        let c = params.chain_no;
        let Some(first) = first_of(params) else { return self.mweb_status(params) };
        let Some(tip) = self.tip(c)? else { return self.mweb_status(params) };
        if tip.height < first {
            return self.mweb_status(params);
        }
        let stored = self.store(c).read(|r| r.get(STATE, &k_state(c, PASS)))?.and_then(|v| decode_pass(&v));
        let started = stored.is_some();
        let mut pass = match stored {
            Some(p) => p,
            None => {
                let Some(hash) = self.hash_at(c, first - 1)? else { return self.mweb_status(params) };
                Pass { height: first - 1, hash, outputs: Mmr::default() }
            }
        };
        let mut roots = Roots { outputs: pass.outputs.clone(), leafset: self.store(c).read(|r| Self::mweb_leafset(r, c))? };
        let mut un = Overlay { db: self, c, changes: HashMap::new(), err: None };
        // Undo rows to drop (taken back off) and to write (taken now).
        let mut undone: Vec<u32> = Vec::new();
        let mut done: Vec<(u32, Vec<u8>)> = Vec::new();
        // The lowest leaf whose bit changed: the leafset is written from its piece on.
        let mut dirty: Option<u64> = None;
        let mark = |d: &mut Option<u64>, leaf: u64| *d = Some(d.map_or(leaf, |x| x.min(leaf)));
        // Back down to the main chain.
        while pass.height >= first && self.hash_at(c, pass.height)? != Some(pass.hash) {
            let row = self.store(c).read(|r| r.get(MWEB_UNDO, &k_height(c, pass.height)))?;
            let Some((hash, prev, u)) = row.and_then(|v| decode_undo(&v)).filter(|(h, _, _)| *h == pass.hash) else {
                self.mweb_reset(c)?;
                return self.mweb_status(params);
            };
            let _ = hash;
            mark(&mut dirty, u.outputs_before.leaves);
            for (_, leaf) in &u.spent {
                mark(&mut dirty, *leaf);
            }
            roots.undo(&mut un, u);
            undone.push(pass.height);
            pass.height -= 1;
            pass.hash = prev;
        }
        if pass.height < first - 1 || (pass.height == first - 1 && self.hash_at(c, pass.height)? != Some(pass.hash)) {
            self.mweb_reset(c)?;
            return self.mweb_status(params);
        }
        let t0 = std::time::Instant::now();
        let mut bad: Option<(u32, Hash256, String)> = None;
        let mut waiting = false;
        let mut taken = 0u32;
        while pass.height < tip.height && taken < max && t0.elapsed() < budget {
            let h = pass.height + 1;
            let Some(hash) = self.hash_at(c, h)? else { break };
            let Some(rec) = self.header(c, &hash)? else { break };
            if rec.header.prev != pass.hash {
                break; // the chain changed under us: next step
            }
            let meta = if rec.b == 0 { None } else { self.store(c).read(|r| r.get(BLOCK_META, &k_block(c, rec.b)))? };
            let Some(meta) = meta else {
                waiting = true; // the block isn't stored yet (an install still fetching)
                break;
            };
            let extra = parse_meta(&meta)?.extra;
            let mw = match MwebBlock::parse_extra(&extra) {
                Ok(Some(mw)) => Some(mw),
                Ok(None) => None,
                Err(e) => {
                    bad = Some((h, hash, format!("unreadable MWEB block: {e}")));
                    break;
                }
            };
            if let Some(mw) = mw {
                match roots.apply(&mut un, &mw) {
                    Ok(u) => {
                        mark(&mut dirty, u.outputs_before.leaves);
                        for (_, leaf) in &u.spent {
                            mark(&mut dirty, *leaf);
                        }
                        // An undo row only where a reorg can reach (catching up, the deep ones are skipped).
                        if h + KEEP_UNDO >= tip.height {
                            done.push((h, encode_undo(&hash, &pass.hash, &u)));
                        }
                    }
                    Err(e) => {
                        bad = Some((h, hash, e.to_string()));
                        break;
                    }
                }
            }
            if let Some(e) = un.err.take() {
                return Err(e);
            }
            pass.height = h;
            pass.hash = hash;
            taken += 1;
        }
        if let Some(e) = un.err.take() {
            return Err(e);
        }
        let _ = waiting;
        pass.outputs = roots.outputs.clone();
        let changed = !undone.is_empty() || !done.is_empty() || taken > 0;
        if STOPPING.load(std::sync::atomic::Ordering::SeqCst) {
            return self.mweb_status(params);
        }
        let had_bad = self.store(c).read(|r| r.get(STATE, &k_state(c, BAD)))?.is_some();
        if !changed && bad.is_none() && !had_bad && started {
            return self.mweb_status(params);
        }
        let leafset = roots.leafset;
        let wrote = self.wstore(c)?.write(|w| {
            // Only if the stretch is still the main chain.
            if pass.height >= first && w.get(HEIGHT, &k_height(c, pass.height))?.is_none_or(|v| v[..32] != pass.hash.0) {
                return Ok(false);
            }
            for (id, leaf) in &un.changes {
                match leaf {
                    Some(l) => w.put(MWEB_UTXO, &k_utxo(c, id), &l.to_be_bytes())?,
                    None => {
                        w.del(MWEB_UTXO, &k_utxo(c, id))?;
                    }
                }
            }
            if let Some(d) = dirty {
                let from = (d / 8) as usize / PIECE;
                let pieces = leafset.len().div_ceil(PIECE);
                for i in from..pieces {
                    let end = ((i + 1) * PIECE).min(leafset.len());
                    w.put(MWEB_LEAF, &k_piece(c, i as u32), &leafset[i * PIECE..end])?;
                }
                // Pieces past the end (a reorg shrank it).
                let past: BTreeSet<u32> = w.scan_prefix(MWEB_LEAF, &k_chain(c))?.into_iter().map(|(k, _)| be_u32(&k, 2)).filter(|&i| i as usize >= pieces).collect();
                for i in past {
                    w.del(MWEB_LEAF, &k_piece(c, i))?;
                }
            }
            for h in &undone {
                w.del(MWEB_UNDO, &k_height(c, *h))?;
            }
            for (h, v) in &done {
                w.put(MWEB_UNDO, &k_height(c, *h), v)?;
            }
            // Undo rows too deep to need.
            if !done.is_empty() {
                let h = pass.height;
                for (k, _) in w.scan_prefix(MWEB_UNDO, &k_chain(c))? {
                    if be_u32(&k, 2) + KEEP_UNDO >= h {
                        break;
                    }
                    w.del(MWEB_UNDO, &k)?;
                }
            }
            w.put(STATE, &k_state(c, PASS), &encode_pass(&pass))?;
            match &bad {
                Some((h, hash, why)) => {
                    let mut v = h.to_be_bytes().to_vec();
                    v.extend_from_slice(&hash.0);
                    v.extend_from_slice(why.as_bytes());
                    w.put(STATE, &k_state(c, BAD), &v)?;
                }
                None => {
                    w.del(STATE, &k_state(c, BAD))?;
                }
            }
            Ok(true)
        })?;
        let _ = wrote;
        self.mweb_status(params)
    }
}
