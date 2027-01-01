//! Headers-first sync from P2P peers into a ChainDb.
//!
//! 1. Headers: ask for headers after our best, check each (link, checkpoints, difficulty,
//!    time, work), store with cumulative work; `best` follows the most work. A header whose
//!    work isn't checked counts only the chain's minimum work (ChainParams::header_work).
//! 2. Blocks: walk from the best header back to the connected chain (the fork point),
//!    disconnect anything above the fork, then fetch and connect blocks forward in
//!    batches, each batch one commit.

use crate::db::{ChainDb, HeaderRec, Tip, STATUS_HEADER, STATUS_INVALID};
use arcade_chain::params::{check_asert, check_block_work, check_context, check_header, ChainParams, PowCheck, MEDIAN_TIME_SPAN};
use arcade_chain::p2p::{HeaderEntry, Peer};
use arcade_chain::pow::{work_from_bits, U256};
use arcade_chain::{Block, Hash256, Header};
use std::collections::HashMap;

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("store: {0}")]
    Store(#[from] arcade_store::StoreError),
    #[error("p2p: {0}")]
    P2p(#[from] arcade_chain::p2p::P2pError),
    #[error("source: {0}")]
    Source(String),
    #[error("peer sent a bad header at height {height}: {why}")]
    BadHeader { height: u32, why: String },
    #[error("peer sent a bad block {hash}: {why}")]
    BadBlock { hash: Hash256, why: String },
    /// The block breaks the chain's rules: it and every block built on it are marked invalid,
    /// and the best valid chain is the one to follow again.
    #[error("block {hash} is invalid: {why}")]
    InvalidBlock { hash: Hash256, why: String },
    #[error("peer sent a header at height {height} built on the invalid block {parent}")]
    BuildsOnInvalid { height: u32, parent: Hash256 },
    #[error("reorg of {0} blocks is deeper than the undo window")]
    ReorgTooDeep(u32),
    #[error("reorg to below the checkpoint at height {0}")]
    BelowCheckpoint(u32),
    #[error("reorg of {0} blocks onto a branch with no checked proof of work")]
    UnverifiedReorg(u32),
}

pub type Result<T> = std::result::Result<T, SyncError>;

/// Whether headers asked for after `pin` show the source has it ([`Syncer::check_network`]): the first is its child,
/// or there are none (it is the source's tip, or nothing was said).
fn answers_from(entries: &[HeaderEntry], pin: &Hash256) -> bool {
    entries.first().is_none_or(|e| e.header.prev == *pin)
}

/// Where headers and blocks come from: a coin P2P peer or an arcade on the mesh.
/// Everything a source returns is checked the same way, so no source is trusted.
pub trait BlockSource {
    fn get_headers(&mut self, locator: &[Hash256]) -> std::result::Result<Vec<HeaderEntry>, String>;
    fn get_blocks(&mut self, hashes: &[Hash256]) -> std::result::Result<Vec<Vec<u8>>, String>;
    fn describe(&self) -> String;
    /// Headers after the block `at` and no other question ([`Syncer::check_network`]): unlike `get_headers`, which a
    /// wrapper may ask with a locator of its own or answer from what it fetched ahead, this goes to the source as it is.
    /// Empty (the default: a source that can't be asked): it settles nothing.
    fn headers_after(&mut self, _at: &Hash256) -> std::result::Result<Vec<HeaderEntry>, String> {
        Ok(vec![])
    }
    /// [`BlockSource::get_blocks`], refused once the blocks pass `max_bytes` in all (the error
    /// then contains [`OVER_BYTE_LIMIT`]). A P2P peer stops reading there; other sources
    /// (their answers bounded by their own frame limits) are checked once they answered.
    fn get_blocks_max(&mut self, hashes: &[Hash256], max_bytes: usize) -> std::result::Result<Vec<Vec<u8>>, String> {
        let raws = self.get_blocks(hashes)?;
        let bytes: usize = raws.iter().map(|r| r.len()).sum();
        if bytes > max_bytes {
            return Err(format!("{OVER_BYTE_LIMIT}: {} blocks came to {bytes} bytes, over {max_bytes}", raws.len()));
        }
        Ok(raws)
    }
    /// The source is of no further use (a P2P peer that broke the protocol and was shut).
    fn dropped(&self) -> bool {
        false
    }
}

pub use arcade_chain::p2p::OVER_BYTE_LIMIT;

impl BlockSource for Peer {
    fn get_headers(&mut self, locator: &[Hash256]) -> std::result::Result<Vec<HeaderEntry>, String> {
        Peer::get_headers(self, locator).map_err(|e| e.to_string())
    }
    fn headers_after(&mut self, at: &Hash256) -> std::result::Result<Vec<HeaderEntry>, String> {
        Peer::get_headers(self, &[*at]).map_err(|e| e.to_string())
    }
    fn get_blocks(&mut self, hashes: &[Hash256]) -> std::result::Result<Vec<Vec<u8>>, String> {
        Peer::get_blocks(self, hashes).map_err(|e| e.to_string())
    }
    fn get_blocks_max(&mut self, hashes: &[Hash256], max_bytes: usize) -> std::result::Result<Vec<Vec<u8>>, String> {
        Peer::get_blocks_max(self, hashes, max_bytes).map_err(|e| e.to_string())
    }
    fn describe(&self) -> String {
        format!("p2p {} {}", self.addr, self.version.user_agent)
    }
    fn dropped(&self) -> bool {
        Peer::dropped(self)
    }
}

pub struct Syncer<'a> {
    pub db: &'a ChainDb,
    pub params: &'static ChainParams,
    /// Remaining path to the best header, cached between rounds (walking 1.5M headers
    /// back every round would be quadratic). Valid while its first entry extends the tip.
    path: std::cell::RefCell<(Hash256, Vec<Hash256>)>,
    /// Put address rows off while far behind (on by default).
    pub defer_addresses: bool,
    /// The chain's height as a source told us, when our headers only run a little ahead of
    /// the blocks (sources that send headers with the blocks).
    pub known_top: std::cell::Cell<u32>,
    /// [`Progress::held`] of the last [`Syncer::sync_blocks`], whoever it was with.
    pub held: std::cell::Cell<Option<u32>>,
    /// The tip before the last reorg started: if the branch turns out invalid, it is the one
    /// to go back to when another valid branch has the same work (Core keeps the chain it
    /// had: the first seen wins a tie).
    pre_reorg_tip: std::cell::Cell<Option<Hash256>>,
    /// The ASERT rule's anchor as last looked up, and whether the stored headers were checked
    /// against the rule since the start (crate::asert).
    asert_last: crate::asert::LastAnchor,
    asert_checked: std::cell::Cell<bool>,
    /// The headers and stake rows stored by an older release were gone over (crate::powagain).
    pow_again_checked: std::cell::Cell<bool>,
    /// The source last shown to be on this chain's network ([`Syncer::check_network`]).
    net_ok: std::cell::RefCell<String>,
}

/// The deepest reorg taken onto a branch none of whose headers has a checked proof of work
/// (DigiByte algorithms not implemented here, proof-of-stake blocks). Such headers all count
/// the same minimum work, so between them the longest branch wins and anyone can make one up;
/// this keeps a made-up branch from taking back more than this many blocks. A real branch
/// that deep almost always carries a checked block on DigiByte (three of its five algorithms
/// are checked). On a staked chain it applies only until its stake checks are on
/// (crate::stake): then each block of a branch is checked as it connects, and only the undo
/// window (and checkpoints) bound a reorg.
pub const UNVERIFIED_REORG_DEPTH: u32 = 100;

/// Blocks behind the best header from which address rows are logged and built later.
/// ARCADE_BLOCK_BATCH: at most this many blocks per batch (fetched, checked and warmed together); unset = the caller's.
pub fn block_batch() -> Option<usize> {
    static N: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("ARCADE_BLOCK_BATCH").ok().and_then(|v| v.parse().ok()).filter(|n: &usize| *n > 0))
}

/// Threads that warm a batch's pages before it is written (ARCADE_WARM_THREADS, 1-64; default 8).
/// More threads keep more reads waiting at once: what a spinning disk needs to go faster.
pub fn warm_threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("ARCADE_WARM_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(8).clamp(1, 64))
}

/// Warm `blocks` ((height, block)) from warm_threads() threads. Each block is cut into pieces of
/// about 1/threads of its transactions, and the threads take pieces from one queue in order.
pub(crate) fn warm_blocks(db: &ChainDb, params: &ChainParams, blocks: &[(u32, &Block)], addresses: bool) {
    let threads = warm_threads();
    let mut pieces: Vec<(u32, &[arcade_chain::Tx])> = Vec::new();
    for (h, b) in blocks {
        let per = b.txs.len().div_ceil(threads).max(16);
        pieces.extend(b.txs.chunks(per).map(|part| (*h, part)));
    }
    if threads == 1 || pieces.len() < 2 {
        for (h, part) in pieces {
            db.warm_txs(params, part, h, addresses);
        }
        return;
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..threads.min(pieces.len()) {
            let (next, pieces) = (&next, &pieces);
            sc.spawn(move || loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((h, part)) = pieces.get(i) else { break };
                db.warm_txs(params, part, *h, addresses);
            });
        }
    });
}

pub const DEFER_BEHIND: u32 = 20_000;

/// Whether a block time is more than `days` before now: a copy whose best header has it may well be behind.
pub fn days_old(time: u32, days: u64) -> bool {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    now.saturating_sub(time as u64) > days * 24 * 3600
}

/// The height a chain is taken to have: its best header's (checked by proof of work), and what others say of it
/// (`told`) only while that header is `old` or there is none. Their word costs nothing, and a chain whose own headers
/// are of today is not behind because someone names a height past them.
pub fn top_of(best: u32, told: u32, old: bool) -> u32 {
    if best == 0 || old { best.max(told) } else { best }
}
// Deferred blocks keep no undo record: they must lie beyond the reorg window.
const _: () = assert!(crate::db::UNDO_DEPTH < DEFER_BEHIND);

#[derive(Debug, Default, Clone, Copy)]
pub struct Progress {
    pub headers: u32,
    pub blocks: u32,
    pub disconnected: u32,
    /// The blocks past this height carry almost none of the chain's usual work and wait (crate::cheaprun): no fault of
    /// the source's.
    pub held: Option<u32>,
}

impl<'a> Syncer<'a> {
    pub fn new(db: &'a ChainDb, params: &'static ChainParams) -> Self {
        Syncer {
            db,
            params,
            path: Default::default(),
            defer_addresses: true,
            known_top: Default::default(),
            held: Default::default(),
            pre_reorg_tip: Default::default(),
            asert_last: Default::default(),
            asert_checked: Default::default(),
            pow_again_checked: Default::default(),
            net_ok: Default::default(),
        }
    }

    /// For a chain that shares its genesis and network magic with another (Bitcoin Cash chipnet and testnet4,
    /// [`ChainParams::fork_pin`]): whether `peer` is on this one, asked once per source once our headers come near the
    /// split (under it the two are one chain, and any source serves). It is asked for the headers after this chain's
    /// block at the split: a source that has it answers with its child; one of the other network, or not that far
    /// yet, with the headers after genesis, and is refused as having sent a bad header (the daemon rests it). An
    /// error or no headers settles nothing: the checkpoint at the split still refuses the other network's headers.
    pub fn check_network(&self, peer: &mut dyn BlockSource) -> Result<()> {
        match self.params.fork_pin() {
            Some((at, pin)) => self.check_network_at(peer, at, pin),
            None => Ok(()),
        }
    }

    /// [`Syncer::check_network`] with the block to ask for.
    pub(crate) fn check_network_at(&self, peer: &mut dyn BlockSource, at: u32, pin: Hash256) -> Result<()> {
        let c = self.c();
        let best = match self.db.best_header(c)? {
            Some(b) => self.db.header(c, &b)?.map(|r| r.height).unwrap_or(0),
            None => 0,
        };
        let who = peer.describe();
        if best.saturating_add(2000) < at || *self.net_ok.borrow() == who {
            return Ok(());
        }
        if let Ok(entries) = peer.headers_after(&pin) {
            if !answers_from(&entries, &pin) {
                return Err(SyncError::BadHeader {
                    height: at,
                    why: format!("{who} doesn't have {}'s block {pin} at {at}: another network with the same genesis, or not that far yet", self.params.name),
                });
            }
        }
        *self.net_ok.borrow_mut() = who;
        Ok(())
    }

    fn c(&self) -> u16 {
        self.params.chain_no
    }

    /// Make sure genesis is stored and connected (fetching it from the peer if needed).
    pub fn ensure_genesis(&self, peer: &mut dyn BlockSource) -> Result<Tip> {
        if let Some(t) = self.db.tip(self.c())? {
            return Ok(t);
        }
        let g = self.params.genesis_hash();
        let raw = peer.get_blocks(&[g]).map_err(SyncError::Source)?.into_iter().next().ok_or_else(|| SyncError::Source("genesis not sent".into()))?;
        let b = Block::parse_with(&raw, &self.params.format)
            .map_err(|e| SyncError::BadBlock { hash: g, why: e.to_string() })?;
        if b.hash() != g {
            return Err(SyncError::BadBlock { hash: g, why: "not the genesis block".into() });
        }
        if let Some(gh) = self.params.genesis_header() {
            if gh != b.header {
                return Err(SyncError::BadBlock { hash: g, why: "genesis header differs".into() });
            }
        }
        let rec = HeaderRec {
            b: 0,
            height: 0,
            status: STATUS_HEADER,
            work: work_from_bits(b.header.bits),
            header: b.header,
            auxpow: vec![],
        };
        self.db.put_headers(self.c(), &[(g, rec)])?;
        Ok(self.db.connect_blocks(self.params, &[b])?)
    }

    pub fn locator(&self) -> Result<Vec<Hash256>> {
        let c = self.c();
        let mut loc = Vec::new();
        if let Some(b) = self.db.best_header(c)? {
            loc.push(b);
        }
        if let Some(t) = self.db.tip(c)? {
            let mut step = 1u32;
            let mut h = t.height as i64;
            while h > 0 {
                if let Some(x) = self.db.hash_at(c, h as u32)? {
                    loc.push(x);
                }
                if loc.len() > 10 {
                    step *= 2;
                }
                h -= step as i64;
            }
        }
        loc.push(self.params.genesis_hash());
        loc.dedup();
        Ok(loc)
    }

    /// One round of getheaders. Returns how many new headers were stored (0 = caught up).
    pub fn sync_headers_once(&self, peer: &mut dyn BlockSource) -> Result<u32> {
        let c = self.c();
        // Headers stored by a release that didn't know the chain's ASERT rule yet: once, before new ones.
        if self.params.asert.is_some() && !self.asert_checked.get() {
            self.db.asert_recheck(self.params)?;
            self.asert_checked.set(true);
        }
        // The same for a chain with mined blocks again after a pause.
        if self.params.pow_again().is_some() && !self.pow_again_checked.get() {
            self.db.pow_again_recheck(self.params)?;
            self.pow_again_checked.set(true);
        }
        self.check_network(peer)?;
        let t0 = std::time::Instant::now();
        let entries = peer.get_headers(&self.locator()?).map_err(SyncError::Source)?;
        let t1 = std::time::Instant::now();
        let mut batch: Vec<(Hash256, HeaderRec)> = Vec::with_capacity(entries.len());
        let mut pending: HashMap<Hash256, HeaderRec> = HashMap::new();
        // No fork may start below the highest checkpoint our best header has passed.
        let best_height = match self.db.best_header(c)? {
            Some(b) => self.db.header(c, &b)?.map(|r| r.height).unwrap_or(0),
            None => 0,
        };
        let floor = self.params.last_checkpoint(best_height);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // The headers under the one being checked, parent first (for the time and difficulty
        // rules); slid along while the batch runs in order, looked up again when it doesn't.
        let mut below: (Hash256, Vec<Header>) = (Hash256::ZERO, Vec::new());
        let mut refused = None;
        for e in entries {
            let hash = self.params.block_id(&e.header);
            if pending.contains_key(&hash) || self.db.header(c, &hash)?.is_some() {
                continue;
            }
            let parent = match pending.get(&e.header.prev) {
                Some(p) => p.clone(),
                None => match self.db.header(c, &e.header.prev)? {
                    Some(p) => p,
                    None => break, // not connected to anything we know; stop this batch
                },
            };
            let height = parent.height + 1;
            if parent.status == STATUS_INVALID {
                // Core: bad-prevblk. Keep what came before it in this batch.
                refused = Some(SyncError::BuildsOnInvalid { height, parent: e.header.prev });
                break;
            }
            let bad = |why: String| SyncError::BadHeader { height, why };
            if let Some(cp) = floor.filter(|cp| height < *cp) {
                return Err(bad(format!("forks below the checkpoint at height {cp}")));
            }
            let check = check_header(self.params, &e.header, &parent.header, height).map_err(|x| bad(x.to_string()))?;
            if below.0 != e.header.prev || below.1.is_empty() {
                below = (e.header.prev, self.headers_below(&pending, e.header.prev)?);
            }
            check_context(self.params, &e.header, height, &below.1, now).map_err(|x| bad(x.to_string()))?;
            if self.params.asert.is_some_and(|r| height >= r.from) {
                let anchor = self.db.asert_anchor(self.params, &pending, e.header.prev, &self.asert_last)?;
                if let Err(x) = check_asert(self.params, &e.header, height, &parent.header, anchor) {
                    // A peer that doesn't know the rule sends good headers up to here: those are kept.
                    refused = Some(bad(x.to_string()));
                    break;
                }
            }
            match check {
                PowCheck::AuxPow => {
                    let a = e.auxpow.as_ref().ok_or_else(|| bad("AuxPoW flag without data".into()))?;
                    arcade_chain::params::check_auxpow_proof(self.params, &e.header, hash, a, height).map_err(bad)?;
                }
                // PoS candidates are settled when the block arrives (check_block_work).
                PowCheck::Verified | PowCheck::NotCheckable | PowCheck::NeedsBlock => {}
            }
            let rec = HeaderRec {
                b: 0,
                height,
                status: STATUS_HEADER,
                // Unchecked work (NotCheckable, and NeedsBlock even if its block later turns
                // out to be proof of work) counts the minimum: never more than was checked.
                work: parent.work.checked_add(self.params.header_work(e.header.bits, check, height, self.params.mined_again(&e.header, height, &below.1))).unwrap_or(U256::MAX),
                header: e.header,
                // Checked above; the proof is kept once, with the block (block_meta).
                auxpow: Vec::new(),
            };
            pending.insert(hash, rec.clone());
            batch.push((hash, rec));
            below.0 = hash;
            below.1.insert(0, e.header);
            below.1.truncate(MEDIAN_TIME_SPAN);
        }
        let n = batch.len() as u32;
        let t2 = std::time::Instant::now();
        if n > 0 {
            self.db.put_headers(c, &batch)?;
        }
        header_times_add(c, [t1 - t0, t2 - t1, t2.elapsed()], n);
        match refused {
            Some(e) => Err(e),
            None => Ok(n),
        }
    }

    /// Up to MEDIAN_TIME_SPAN headers ending at `prev`, newest first, from this batch or the store.
    fn headers_below(&self, pending: &HashMap<Hash256, HeaderRec>, prev: Hash256) -> Result<Vec<Header>> {
        let mut v = Vec::with_capacity(MEDIAN_TIME_SPAN);
        let mut h = prev;
        while v.len() < MEDIAN_TIME_SPAN {
            let rec = match pending.get(&h) {
                Some(r) => r.clone(),
                None => match self.db.header(self.c(), &h)? {
                    Some(r) => r,
                    None => break,
                },
            };
            v.push(rec.header);
            if rec.height == 0 {
                break;
            }
            h = rec.header.prev;
        }
        Ok(v)
    }

    /// Does any header on `path` (above the block at height `fork`) have a checked proof of work?
    /// Not one from the staked blocks' height on: a block mined again there proves nothing of its branch.
    fn has_checked_work(&self, fork: u32, path: &[Hash256]) -> Result<bool> {
        let c = self.c();
        for (i, h) in path.iter().enumerate() {
            if self.params.staked_from().is_some_and(|f| fork + 1 + i as u32 >= f) {
                break;
            }
            let rec = self.db.header(c, h)?.expect("best chain headers are stored");
            let parent = self.db.header(c, &rec.header.prev)?.expect("parent stored");
            if let Ok(PowCheck::Verified | PowCheck::AuxPow) = check_header(self.params, &rec.header, &parent.header, fork + 1 + i as u32) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `hash` breaks the chain's rules: mark it (and what is built on it) invalid, so the next
    /// round goes back to the best valid chain; the error to return.
    fn invalid(&self, hash: Hash256, why: String) -> SyncError {
        eprintln!("{}: block {hash} is invalid ({why}); marked, back to the best valid chain", self.params.key);
        *self.path.borrow_mut() = (Hash256::ZERO, Vec::new());
        match self.db.mark_invalid(self.params, &hash, self.pre_reorg_tip.take()) {
            Ok(_) => SyncError::InvalidBlock { hash, why },
            Err(e) => SyncError::Store(e),
        }
    }

    /// Hashes from just above the fork point up to the best header, and the fork height.
    fn path_to_best(&self) -> Result<(u32, Vec<Hash256>)> {
        let c = self.c();
        let Some(best) = self.db.best_header(c)? else { return Ok((0, vec![])) };
        if let Some(tip) = self.db.tip(c)? {
            let cached = self.path.borrow();
            if cached.0 == best {
                if let Some(first) = cached.1.first() {
                    if self.db.header(c, first)?.map(|r| r.header.prev) == Some(tip.hash) {
                        return Ok((tip.height, cached.1.clone()));
                    }
                }
            }
        }
        let (fork, path) = self.walk_to_best(best)?;
        *self.path.borrow_mut() = (best, path.clone());
        Ok((fork, path))
    }

    fn walk_to_best(&self, best: Hash256) -> Result<(u32, Vec<Hash256>)> {
        let c = self.c();
        let mut h = best;
        let mut path = Vec::new();
        loop {
            let rec = self.db.header(c, &h)?.expect("best chain headers are stored");
            if self.db.hash_at(c, rec.height)? == Some(h) {
                path.reverse();
                return Ok((rec.height, path));
            }
            path.push(h);
            h = rec.header.prev;
        }
    }

    /// Connect up to `max` blocks toward the best header. Returns progress.
    pub fn sync_blocks(&self, peer: &mut dyn BlockSource, max: u32, batch: usize) -> Result<Progress> {
        let c = self.c();
        let mut prog = Progress::default();
        let (fork, path) = self.path_to_best()?;
        let tip = self.db.tip(c)?.expect("genesis connected first");
        // The blocks this round takes, up to a run with almost none of the chain's usual work: that one waits a while.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let round = &path[..path.len().min(max as usize)];
        let take = self.db.past_cheap_runs(self.params, fork, &path, round.len(), now)?;
        self.held.set(None);
        if take < round.len() {
            // Nothing to connect, or (a reorganisation) not enough yet to outweigh the chain there is: it stays.
            let lighter = |h: &Hash256| -> Result<bool> {
                let (a, b) = (self.db.header(c, h)?, self.db.header(c, &tip.hash)?);
                Ok(a.zip(b).is_none_or(|(a, b)| a.work <= b.work))
            };
            prog.held = Some(fork + take as u32);
            self.held.set(prog.held);
            if take == 0 || (fork < tip.height && lighter(&round[take - 1])?) {
                return Ok(prog);
            }
        }
        if fork < tip.height {
            let depth = tip.height - fork;
            if depth > crate::db::UNDO_DEPTH {
                return Err(SyncError::ReorgTooDeep(depth));
            }
            if let Some(cp) = self.params.last_checkpoint(tip.height).filter(|cp| fork < *cp) {
                return Err(SyncError::BelowCheckpoint(cp));
            }
            // A staked chain with its stake checks on: every block of the branch is checked as it connects (an invalid
            // one sends the sync back to the chain it had), so its depth is bounded by the undo window alone.
            // Back to a block under a branch that breaks the ASERT rule (asert_recheck): no other branch is taken on.
            let only_back = self.params.asert.is_some() && path.is_empty();
            if depth > UNVERIFIED_REORG_DEPTH && !only_back && !self.db.stake_on(self.params)? && !self.has_checked_work(fork, &path)? {
                return Err(SyncError::UnverifiedReorg(depth));
            }
            self.pre_reorg_tip.set(Some(tip.hash));
            for _ in 0..depth {
                self.db.disconnect_tip(c)?;
                prog.disconnected += 1;
            }
        }
        // Far behind the best header, address rows go to a log and are built afterwards in key
        // order (addrbuild): written in place they are what limits a long catch-up.
        // Blocks connected that way keep no undo record, so a height someone only names must not bring it about.
        let head = path.last().copied().unwrap_or(tip.hash);
        let old = self.db.header(c, &head)?.is_none_or(|r| days_old(r.header.time, 14));
        let best_h = top_of(fork + path.len() as u32, self.known_top.get(), old);
        let defer = self.defer_addresses && best_h.saturating_sub(tip.height) > DEFER_BEHIND;
        let addresses_live = !defer && self.db.addresses_on(c)?;
        let path: Vec<_> = path.into_iter().take(take).collect();
        let mut height = fork;
        // Parsing and the per-block checks don't depend on each other: spread over the cores.
        // And the next batch is fetched and checked while this one is written (the database
        // writes stay in order, on this thread).
        let format = &self.params.format;
        let (db, params) = (self.db, self.params);
        // The blocks that pass, and the first failure (connected up to it: Core too connects
        // what it has, and one damaged block doesn't hold back the good ones before it).
        let check_chunk = move |raws: Vec<Vec<u8>>, first_height: u32| -> (HashMap<Hash256, Block>, Option<SyncError>) {
            let one = |(i, raw): (usize, &Vec<u8>)| -> std::result::Result<Block, SyncError> {
                // Parsing, checking and warming each block is the heavy part: within the CPU share (crate::cpushare).
                crate::cpushare::pace();
                let b = Block::parse_with(raw, format).map_err(|e| SyncError::BadBlock { hash: Hash256::ZERO, why: e.to_string() })?;
                if b.encode() != *raw {
                    return Err(SyncError::BadBlock { hash: b.hash(), why: "does not rebuild byte-identically".into() });
                }
                // The chain's own body checks (its coinbase-script limit, Litecoin's MWEB block),
                // as every other way a block is stored (coreimport::check_stored_block).
                arcade_chain::params::check_block_body(params, &b).map_err(|e| match e.breaks_rules() {
                    // Marked by the writer thread, which owns the syncer.
                    true => SyncError::InvalidBlock { hash: b.hash(), why: e.to_string() },
                    false => SyncError::BadBlock { hash: b.hash(), why: e.to_string() },
                })?;
                // What follows is about the copy, not the block: a copy that fails is damaged
                // (BadBlock, fetched again from another source), never marked invalid. Its bytes
                // are stored once and never replaced, so a wrong copy kept here would stay.
                // Its merged-mining proof isn't covered by the block's id, and counts for the block's size.
                if b.auxpow.is_some() {
                    let height = db.header(params.chain_no, &b.hash()).ok().flatten().map_or(u32::MAX, |r| r.height);
                    arcade_chain::params::check_copy_auxpow(params, &b, height).map_err(|why| SyncError::BadBlock { hash: b.hash(), why })?;
                }
                // Bytes the merkle root doesn't cover: only Litecoin's MWEB block may follow.
                if !b.extra.is_empty() && !format.mweb {
                    return Err(SyncError::BadBlock { hash: b.hash(), why: format!("{} bytes after its transactions", b.extra.len()) });
                }
                // A SegWit block sent without its witnesses has the same id and merkle root and
                // passes the checks above (no transaction carries a witness); its coinbase no
                // longer matches its witness commitment. Checked wherever SegWit is on, whether
                // or not the chain's block rules are enforced here.
                if let Some(br) = params.block_rules {
                    let height = db.header(params.chain_no, &b.hash()).ok().flatten().map(|r| r.height);
                    if height.is_some_and(|h| (br.script_flags)(h) & arcade_chain::params::SCRIPT_WITNESS != 0) {
                        b.check_witness_commitment().map_err(|e| SyncError::BadBlock { hash: b.hash(), why: format!("{e} (a copy without its witnesses?)") })?;
                    }
                }
                Ok(b)
            };
            let threads = crate::cpushare::threads(crate::cpushare::all_cores().min(8));
            let parsed: Vec<std::result::Result<Block, SyncError>> = if raws.len() < 32 || threads == 1 {
                raws.iter().enumerate().map(one).collect()
            } else {
                let per = raws.len().div_ceil(threads);
                std::thread::scope(|sc| {
                    let one = &one;
                    let hs: Vec<_> = raws.chunks(per).enumerate().map(|(n, part)| sc.spawn(move || part.iter().enumerate().map(|(i, r)| one((n * per + i, r))).collect::<Vec<_>>())).collect();
                    hs.into_iter().flat_map(|h| h.join().expect("block check thread")).collect()
                })
            };
            // Touch the pages the write will need, read-only, from warm_threads() threads, in
            // pieces of a block each (so one block at the tip is spread over them too).
            let ok: Vec<(u32, &Block)> = parsed.iter().enumerate().filter_map(|(i, b)| b.as_ref().ok().map(|b| (first_height + i as u32, b))).collect();
            warm_blocks(db, params, &ok, addresses_live);
            let mut by_hash = HashMap::with_capacity(parsed.len());
            let mut first_err = None;
            for b in parsed {
                match b {
                    Ok(b) => {
                        by_hash.insert(b.hash(), b);
                    }
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
            (by_hash, first_err)
        };
        // ARCADE_BLOCK_BATCH caps the blocks fetched, checked and warmed as one batch: on a disk much bigger than memory
        // (a spinning disk), a big batch's warmed pages are pushed out before its write needs them, so keep it small there.
        let batch = block_batch().map_or(batch, |b| b.min(batch.max(1)));
        let chunks: Vec<&[Hash256]> = path.chunks(batch.max(1)).collect();
        std::thread::scope(|sc| -> Result<()> {
            let mut next: Option<(std::thread::ScopedJoinHandle<'_, (HashMap<Hash256, Block>, Option<SyncError>)>, std::time::Duration, std::time::Instant)> = None;
            for (i, chunk) in chunks.iter().enumerate() {
                let first = height + 1;
                let ((mut by_hash, mut chunk_err), got, checked) = match next.take() {
                    Some((h, got, t0)) => {
                        let m = h.join().expect("block check thread");
                        (m, got, t0.elapsed())
                    }
                    None => {
                        let t_get = std::time::Instant::now();
                        let raws = peer.get_blocks(chunk).map_err(SyncError::Source)?;
                        let got = t_get.elapsed();
                        let t0 = std::time::Instant::now();
                        (check_chunk(raws, first), got, t0.elapsed())
                    }
                };
                if let Some(nc) = chunks.get(i + 1) {
                    let t_get = std::time::Instant::now();
                    let raws = peer.get_blocks(nc).map_err(SyncError::Source)?;
                    let got = t_get.elapsed();
                    let nf = first + chunk.len() as u32;
                    let check_chunk = &check_chunk;
                    next = Some((sc.spawn(move || check_chunk(raws, nf)), got, std::time::Instant::now()));
                }
                let mut blocks = Vec::with_capacity(chunk.len());
                let mut stop = None;
                for h in chunk.iter() {
                    height += 1;
                    let Some(b) = by_hash.remove(h) else {
                        stop = Some(match chunk_err.take() {
                            Some(SyncError::InvalidBlock { hash, why }) => self.invalid(hash, why),
                            Some(e) => e,
                            None => SyncError::BadBlock { hash: *h, why: "peer did not send it".into() },
                        });
                        break;
                    };
                    if let Some(rec) = self.db.header(c, h)? {
                        let parent = self.db.header(c, &rec.header.prev)?.expect("parent stored");
                        if let Ok(PowCheck::NeedsBlock) = check_header(self.params, &b.header, &parent.header, height) {
                            if let Err(e) = check_block_work(self.params, &b, height) {
                                stop = Some(self.invalid(*h, e.to_string()));
                                break;
                            }
                        }
                    }
                    blocks.push(b);
                }
                let before = ChainDb::connect_times();
                let parts0 = ChainDb::connect_parts();
                let t_w = std::time::Instant::now();
                // One commit per run of blocks up to COMMIT_TXS transactions: a commit that
                // changes more pages than the database keeps in memory spills them to disk
                // midway, and full blocks (the Doginals stretch) made 250-block commits slow.
                let ntx: usize = blocks.iter().map(|b| b.txs.len()).sum();
                let mut from = 0;
                while from < blocks.len() {
                    let mut to = from;
                    let mut n = 0;
                    while to < blocks.len() && (to == from || n + blocks[to].txs.len() <= commit_txs()) {
                        n += blocks[to].txs.len();
                        to += 1;
                    }
                    match self.db.connect_blocks_checked(self.params, &blocks[from..to], defer) {
                        Ok(_) => {}
                        Err(arcade_store::StoreError::InvalidBlock { block, why }) => return Err(self.invalid(Hash256(block), why)),
                        Err(e) => return Err(e.into()),
                    }
                    from = to;
                }
                let wrote = t_w.elapsed();
                let after = ChainDb::connect_times();
                if std::env::var_os("ARCADE_SYNC_TIMES").is_some() {
                    let parts = ChainDb::connect_parts();
                    let d = |i: usize| (parts[i] - parts0[i]) as f64 / 1e9;
                    let inner = d(0) + d(1) + d(2) + d(3);
                    eprintln!(
                        "  write parts: blocks {:.1}s · spends {:.1}s · new coins + tx index {:.1}s · undo {:.1}s · commit and the rest {:.1}s",
                        d(0), d(1), d(2), d(3), (wrote.as_secs_f64() - inner).max(0.0)
                    );
                    eprintln!(
                        "sync {} at {}: {} blocks, {} txs · waiting for them {:.2}s · checks {:.2}s · write {:.2}s (indexes {:.2}s){}",
                        self.params.key, height, blocks.len(), ntx, got.as_secs_f64(), checked.as_secs_f64(), wrote.as_secs_f64(),
                        (after[1] - before[1]) as f64 / 1e9, if defer { " · addresses and indexes put off" } else { "" }
                    );
                }
                prog.blocks += blocks.len() as u32;
                // Drop what we connected from the cached path.
                let mut cached = self.path.borrow_mut();
                let n = blocks.len().min(cached.1.len());
                cached.1.drain(..n);
                drop(cached);
                if let Some(e) = stop {
                    return Err(e);
                }
            }
            Ok(())
        })?;
        Ok(prog)
    }
}

/// Transactions per commit while syncing (ARCADE_COMMIT_TXS overrides).
fn commit_txs() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("ARCADE_COMMIT_TXS").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or(20_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::encode::write_varint;
    use arcade_chain::hash::merkle_root;
    use arcade_chain::asert::Anchor;
    use arcade_chain::params::{DIGIBYTE_MAIN, KOTIA_MAIN, LITECOIN_MAIN, PEPECOIN_TEST, WOJAKCOIN_MAIN};
    use arcade_chain::pow::{meets_target, try_pow_hash, PowAlgo, PowRule};
    use arcade_chain::{Format, Header, Tx};

    const T0: u32 = 1_600_000_000;
    const EASY: u32 = 0x207fffff;
    /// Target 1: claims nearly 2^256 work.
    const TINY: u32 = 0x0300_0001;

    fn coinbase(tag: u32) -> Tx {
        let mut o = Vec::new();
        o.extend_from_slice(&1i32.to_le_bytes());
        write_varint(&mut o, 1);
        o.extend_from_slice(&[0; 32]);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut o, 4);
        o.extend_from_slice(&tag.to_le_bytes());
        o.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut o, 1);
        o.extend_from_slice(&50u64.to_le_bytes());
        write_varint(&mut o, 1);
        o.push(0x51);
        o.extend_from_slice(&0u32.to_le_bytes());
        Tx::parse(&o).unwrap()
    }

    /// A one-transaction block, mined when `algo` is one we can check.
    fn block(prev: Hash256, version: i32, time: u32, bits: u32, tag: u32, algo: Option<PowAlgo>) -> Block {
        let cb = coinbase(tag);
        let mut header = Header { version, prev, merkle_root: merkle_root(&[cb.txid]), time, bits, nonce: 0 };
        if let Some(a) = algo {
            while try_pow_hash(a, &header.encode()).is_some_and(|h| !meets_target(&h, bits)) {
                header.nonce += 1;
            }
        }
        let mut raw = header.encode().to_vec();
        write_varint(&mut raw, 1);
        raw.extend_from_slice(&cb.raw);
        Block::parse(&raw).unwrap()
    }

    /// `n` blocks on top of `parent` (at `height`), one minute apart.
    fn extend(parent: &Block, height: u32, n: u32, version: i32, bits: u32, tag: u32, algo: Option<PowAlgo>) -> Vec<Block> {
        let mut v: Vec<Block> = Vec::new();
        for i in 1..=n {
            let prev = v.last().unwrap_or(parent);
            v.push(block(prev.hash(), version, T0 + 60 * (height + i) + tag % 60, bits, tag * 10_000 + i, algo));
        }
        v
    }

    fn genesis() -> Block {
        block(Hash256::ZERO, 1, T0, EASY, 0, None)
    }

    /// Test params from `base`: our genesis, plain blocks, an easy powLimit.
    fn params(base: &ChainParams, g: &Block, tweak: impl FnOnce(&mut ChainParams)) -> &'static ChainParams {
        let mut p = base.clone();
        // Made-up chains for indexing tests: no coin rules (consensus has its own tests).
        p.value_rules = None;
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = Format::BITCOIN;
        p.pow_limit_bits = EASY;
        p.checkpoints = &[];
        tweak(&mut p);
        Box::leak(Box::new(p))
    }

    struct Src {
        headers: Vec<Header>,
        blocks: HashMap<Hash256, Vec<u8>>,
    }

    impl Src {
        fn new(blocks: &[&[Block]]) -> Src {
            let all: Vec<&Block> = blocks.iter().flat_map(|x| x.iter()).collect();
            Src { headers: all.iter().map(|b| b.header).collect(), blocks: all.iter().map(|b| (b.hash(), b.encode())).collect() }
        }
    }

    impl BlockSource for Src {
        /// Headers after the first locator hash it has, else all of them.
        fn get_headers(&mut self, locator: &[Hash256]) -> std::result::Result<Vec<HeaderEntry>, String> {
            let ids: Vec<Hash256> = self.headers.iter().map(|h| h.hash()).collect();
            let from = locator.iter().find_map(|l| ids.iter().position(|x| x == l)).map(|i| i + 1).unwrap_or(0);
            Ok(self.headers[from..].iter().map(|h| HeaderEntry { header: *h, auxpow: None }).collect())
        }
        fn get_blocks(&mut self, hashes: &[Hash256]) -> std::result::Result<Vec<Vec<u8>>, String> {
            hashes.iter().map(|h| self.blocks.get(h).cloned().ok_or_else(|| format!("no block {h}"))).collect()
        }
        fn describe(&self) -> String {
            "test".into()
        }
    }

    /// Chipnet and testnet4: a source is asked for the block after the split only near it, and refused when it
    /// answers from genesis.
    #[test]
    fn a_source_of_the_other_network_is_told_apart() {
        use arcade_chain::params::{BITCOIN_CASH_CHIP, BITCOIN_CASH_TEST};
        let pin = BITCOIN_CASH_CHIP.fork_pin().unwrap().1;
        let h = |prev: Hash256| HeaderEntry { header: Header { version: 1, prev, merkle_root: Hash256::ZERO, time: 0, bits: 0, nonce: 0 }, auxpow: None };
        assert!(answers_from(&[h(pin)], &pin));
        assert!(answers_from(&[], &pin));
        assert!(!answers_from(&[h(BITCOIN_CASH_CHIP.genesis_hash())], &pin));
        // Far under the split nothing is asked: any source of the shared chain serves.
        let (_dir, db) = open();
        for p in [&BITCOIN_CASH_CHIP, &BITCOIN_CASH_TEST] {
            let s = Syncer::new(&db, p);
            let mut src = Src { headers: vec![], blocks: HashMap::new() };
            assert!(s.check_network(&mut src).is_ok());
        }
    }

    fn sync(s: &Syncer, src: &mut Src) -> Result<()> {
        s.ensure_genesis(src)?;
        while s.sync_headers_once(src)? > 0 {}
        s.sync_blocks(src, 100_000, 50)?;
        Ok(())
    }

    fn open() -> (tempfile::TempDir, ChainDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        (dir, db)
    }

    /// A heavier branch holding a block that can't be connected (it spends a coin that doesn't
    /// exist): V1 marks it and what is built on it invalid and goes back to the chain it had,
    /// as Core does, instead of failing on it every round; headers built on it are refused.
    #[test]
    fn invalid_block_in_a_heavier_branch_is_marked_and_left() {
        let g = genesis();
        let p = params(&PEPECOIN_TEST, &g, |p| p.digishield_from = None);
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        let main = extend(&g, 0, 3, 1, EASY, 1, Some(PowAlgo::Scrypt));
        sync(&s, &mut Src::new(&[&[g.clone()], &main])).unwrap();
        let top = main[2].hash();

        // Branch from height 1: a good block, then one spending a coin nobody made, then two more.
        let b2 = extend(&main[0], 1, 1, 1, EASY, 2, Some(PowAlgo::Scrypt)).remove(0);
        let mut b3 = extend(&b2, 2, 1, 1, EASY, 3, Some(PowAlgo::Scrypt)).remove(0);
        let ghost = {
            let mut o = Vec::new();
            o.extend_from_slice(&1i32.to_le_bytes());
            write_varint(&mut o, 1);
            o.extend_from_slice(&[7; 32]);
            o.extend_from_slice(&0u32.to_le_bytes());
            write_varint(&mut o, 0);
            o.extend_from_slice(&u32::MAX.to_le_bytes());
            write_varint(&mut o, 1);
            o.extend_from_slice(&1u64.to_le_bytes());
            write_varint(&mut o, 1);
            o.push(0x51);
            o.extend_from_slice(&0u32.to_le_bytes());
            Tx::parse(&o).unwrap()
        };
        b3.txs.push(ghost);
        b3.header.merkle_root = merkle_root(&b3.txs.iter().map(|t| t.txid).collect::<Vec<_>>());
        b3.header.nonce = 0;
        while !meets_target(&try_pow_hash(PowAlgo::Scrypt, &b3.header.encode()).unwrap(), EASY) {
            b3.header.nonce += 1;
        }
        let b3 = Block::parse(&b3.encode()).unwrap();
        let rest = extend(&b3, 3, 2, 1, EASY, 4, Some(PowAlgo::Scrypt));
        let mut src = Src::new(&[&[g.clone()], &main, &[b2.clone(), b3.clone()], &rest]);
        while s.sync_headers_once(&mut src).unwrap() > 0 {}
        assert_eq!(db.best_header(p.chain_no).unwrap(), Some(rest[1].hash()), "the branch has more work");

        let r = s.sync_blocks(&mut src, 100, 50);
        assert!(matches!(r, Err(SyncError::InvalidBlock { hash, .. }) if hash == b3.hash()), "{r:?}");
        assert_eq!(db.best_header(p.chain_no).unwrap(), Some(top), "back to the chain it had");
        for h in [b3.hash(), rest[0].hash(), rest[1].hash()] {
            assert_eq!(db.header(p.chain_no, &h).unwrap().unwrap().status, crate::db::STATUS_INVALID);
        }
        s.sync_blocks(&mut src, 100, 50).unwrap();
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, top, "the old tip is connected again");
        s.sync_blocks(&mut src, 100, 50).unwrap();
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, top, "and stays: no retrying the bad block");

        // A header on top of the invalid branch is refused.
        let more = extend(&rest[1], 5, 1, 1, EASY, 5, Some(PowAlgo::Scrypt));
        let r = s.sync_headers_once(&mut Src::new(&[&more]));
        assert!(matches!(r, Err(SyncError::BuildsOnInvalid { .. })), "{r:?}");

        // reconsider_invalid clears the marks (and the heavier branch is best again).
        db.reconsider_invalid(p).unwrap();
        assert_eq!(db.best_header(p.chain_no).unwrap(), Some(rest[1].hash()));
    }

    /// One made-up header whose work isn't checked (a DigiByte algorithm not implemented here,
    /// a proof-of-stake block, a PoS candidate before the last PoW height) claims huge work
    /// with tiny bits: it counts the minimum, so it neither becomes best nor takes the tip.
    #[test]
    fn unchecked_header_with_tiny_bits_does_not_become_best() {
        let g = genesis();
        let cases: Vec<(&'static ChainParams, i32, Option<PowAlgo>, i32)> = vec![
            // DigiByte: honest sha256d blocks; the made-up one says groestl.
            (params(&DIGIBYTE_MAIN, &g, |_| {}), 0x0202, Some(PowAlgo::Sha256d), 0x0402),
            // Proof of stake from block 1 on: nothing is checked, honest blocks included.
            (params(&KOTIA_MAIN, &g, |p| p.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 0, pow_again: None }), 1, None, 1),
            // Before the last PoW height: a header missing its target waits for its block.
            (params(&KOTIA_MAIN, &g, |p| p.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 1000, pow_again: None }), 1, Some(PowAlgo::Scrypt), 1),
        ];
        for (p, version, algo, forged_version) in cases {
            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let honest = extend(&g, 0, 5, version, EASY, 1, algo);
            sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
            let top = honest.last().unwrap().hash();
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, top);

            let forged = block(g.hash(), forged_version, T0 + 30, TINY, 99, None);
            let mut bad = Src::new(&[&[forged.clone()]]);
            assert_eq!(s.sync_headers_once(&mut bad).unwrap(), 1, "{}: stored as a side branch", p.name);
            assert_eq!(db.best_header(p.chain_no).unwrap(), Some(top), "{}: the made-up header is not best", p.name);
            s.sync_blocks(&mut bad, 100, 50).unwrap();
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, top, "{}: no reorg", p.name);
        }
    }

    /// Someone names a height far past the chain's: blocks of today still keep their undo record, so an ordinary
    /// orphan is taken back. While the headers are old the word counts, and a long catch-up is put off as before.
    #[test]
    fn a_named_height_does_not_cost_todays_blocks_their_undo() {
        assert_eq!((top_of(100, 90_000, false), top_of(100, 90_000, true), top_of(0, 90_000, false), top_of(100, 50, true)), (100, 90_000, 90_000, 100));
        let g = genesis();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
        assert!(days_old(T0, 14) && !days_old(now, 1) && !days_old(now + 600, 1));
        assert!(days_old(now - 3 * 24 * 3600, 1) && !days_old(now - 3 * 24 * 3600, 14));
        let p = params(&KOTIA_MAIN, &g, |p| p.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 0, pow_again: None });
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        s.known_top.set(4_000_000);
        let run = |from: &Block, n: u32, start: u32, seed: u32| {
            let mut v: Vec<Block> = Vec::new();
            for i in 0..n {
                let prev = v.last().unwrap_or(from).hash();
                v.push(block(prev, 1, start + i * 10, EASY, seed + i, None));
            }
            v
        };
        let honest = run(&g, 5, now - 3_000, 1);
        sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, honest[4].hash());
        // The last block orphaned: two others on the one before it.
        let other = run(&honest[3], 2, now - 2_000, 50);
        sync(&s, &mut Src::new(&[&other])).unwrap();
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, other[1].hash());
    }

    /// Between unchecked branches the longest wins (each block counts the same), but not past
    /// UNVERIFIED_REORG_DEPTH; a branch with checked work may go deeper.
    #[test]
    fn unchecked_branches_reorg_only_so_deep() {
        let g = genesis();
        let p = params(&KOTIA_MAIN, &g, |p| p.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 0, pow_again: None });
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        let n = UNVERIFIED_REORG_DEPTH + 5;
        let honest = extend(&g, 0, n, 1, EASY, 1, None);
        sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
        // Shallow: three blocks replaced by four.
        let fork = &honest[n as usize - 4];
        let shallow = extend(fork, n - 3, 4, 1, EASY, 2, None);
        sync(&s, &mut Src::new(&[&shallow])).unwrap();
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, shallow.last().unwrap().hash());
        // Deep, from genesis: the headers are kept but the tip stays.
        let tip = db.tip(p.chain_no).unwrap().unwrap();
        let deep = extend(&g, 0, n + 10, 1, EASY, 3, None);
        let r = sync(&s, &mut Src::new(&[&deep]));
        assert!(matches!(r, Err(SyncError::UnverifiedReorg(d)) if d == tip.height), "{r:?}");
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap(), tip);

        // DigiByte: an unchecked (groestl) chain gives way to a deeper sha256d branch.
        let p = params(&DIGIBYTE_MAIN, &g, |_| {});
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        let groestl = extend(&g, 0, n, 0x0402, EASY, 1, None);
        sync(&s, &mut Src::new(&[&[g.clone()], &groestl])).unwrap();
        let sha = extend(&g, 0, n + 1, 0x0202, EASY, 2, Some(PowAlgo::Sha256d));
        sync(&s, &mut Src::new(&[&sha])).unwrap();
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, sha.last().unwrap().hash());
    }

    /// A header marked as mined again on a branch of staked blocks doesn't lift that limit.
    #[test]
    fn a_marked_header_does_not_let_a_branch_go_deeper() {
        use arcade_chain::pow::{PowAgain, POW_AGAIN_BIT};
        let g = genesis();
        for mtp in [T0 + 1_000, u32::MAX] {
            let again = Some(PowAgain { mtp, last_mined: (EASY, T0), mined_before_time: T0 });
            let p = params(&KOTIA_MAIN, &g, |p| p.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 0, pow_again: again });
            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let n = UNVERIFIED_REORG_DEPTH + 5;
            let honest = extend(&g, 0, n, 1, EASY, 1, None);
            sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
            let tip = db.tip(p.chain_no).unwrap().unwrap();
            let mut deep = extend(&g, 0, 40, 1, EASY, 3, None);
            deep.extend(extend(&deep[39].clone(), 40, 1, 1 | POW_AGAIN_BIT, EASY, 4, Some(PowAlgo::Scrypt)));
            deep.extend(extend(&deep[40].clone(), 41, n, 1, EASY, 5, None));
            let r = sync(&s, &mut Src::new(&[&deep]));
            assert!(matches!(r, Err(SyncError::UnverifiedReorg(d)) if d == tip.height), "{r:?}");
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap(), tip);
        }
    }

    /// `n` blocks a minute apart on `parent`, the last at `end`.
    fn ending(parent: &Block, n: u32, end: u32, version: i32, bits: u32, tag: u32, algo: Option<PowAlgo>) -> Vec<Block> {
        let mut v: Vec<Block> = Vec::new();
        for i in 0..n {
            let prev = v.last().unwrap_or(parent).hash();
            v.push(block(prev, version, end - 60 * (n - 1 - i), bits, tag * 10_000 + i, algo));
        }
        v
    }

    /// Blocks with almost none of the chain's usual work wait, and a heavier branch is taken meanwhile. They go on once
    /// one of the chain's usual blocks is on them (its miners were only away), or after a day (it lost its miners).
    #[test]
    fn light_blocks_wait_for_heavier_ones_or_a_day() {
        use crate::cheaprun::{RUN, SPAN, WAIT};
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
        let n = SPAN + RUN + 10;
        for (base, version, algo) in [(&DIGIBYTE_MAIN, 0x0402, None), (&WOJAKCOIN_MAIN, 1, sha)] {
            let p = params(base, &g, |_| {});
            let v_sha = if p.key == "dgb" { 0x0202 } else { 1 };
            let made = 400;
            let chain = |end: u32| {
                let usual = ending(&g, n, end - 60 * made, v_sha, HARD, 1, sha);
                let light = ending(usual.last().unwrap(), made, end, version, EASY, 2, algo);
                (usual, light)
            };

            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let (usual, light) = chain(now - 60);
            sync(&s, &mut Src::new(&[&[g.clone()], &usual])).unwrap();
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap().height, n, "{}: its own blocks are never held", p.name);
            let mut src = Src::new(&[&light]);
            sync(&s, &mut src).unwrap();
            let tip = db.tip(p.chain_no).unwrap().unwrap().height;
            assert!(tip > n && tip < n + RUN, "{}: held at {tip}, {} past the usual blocks", p.name, tip - n);
            sync(&s, &mut src).unwrap();
            let again = s.sync_blocks(&mut src, 500, 50).unwrap();
            assert_eq!((again.held, s.held.get(), again.blocks), (Some(tip), Some(tip), 0), "{}", p.name);
            // A heavier branch from where they began.
            let heavier = ending(usual.last().unwrap(), 12, now, v_sha, HARD, 3, sha);
            sync(&s, &mut Src::new(&[&heavier])).unwrap();
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, heavier[11].hash(), "{}: the heavier branch", p.name);
            assert_eq!(s.held.get(), None);

            // With one of the chain's usual blocks on them.
            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let usual = ending(&g, n, now - 60 * 120, v_sha, HARD, 1, sha);
            let mut away = ending(usual.last().unwrap(), 110, now - 60 * 5, version, EASY, 2, algo);
            sync(&s, &mut Src::new(&[&[g.clone()], &usual, &away])).unwrap();
            assert!(db.tip(p.chain_no).unwrap().unwrap().height < n + 110, "{}: held", p.name);
            away.extend(ending(away.last().unwrap(), 1, now, v_sha, HARD, 4, sha));
            sync(&s, &mut Src::new(&[&away])).unwrap();
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap().height, n + 111, "{}: goes on", p.name);

            // After a day by this arcade's clock, an hour of it asking: all of them, and the next ones as they come.
            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let (usual, light) = chain(now - 60 * 60);
            let mut src = Src::new(&[&[g.clone()], &usual, &light]);
            let height = || db.tip(p.chain_no).unwrap().unwrap().height;
            sync(&s, &mut src).unwrap();
            let held = height();
            assert!(held < n + RUN, "{}", p.name);
            db.age_held_runs(p.chain_no, WAIT + 1, false);
            sync(&s, &mut src).unwrap();
            assert_eq!(height(), held, "{}: just started", p.name);
            db.age_held_runs(p.chain_no, crate::cheaprun::STEADY + 1, true);
            sync(&s, &mut src).unwrap();
            assert_eq!(height(), n + made, "{}: goes on", p.name);
            sync(&s, &mut Src::new(&[&ending(light.last().unwrap(), 30, now, version, EASY, 5, algo)])).unwrap();
            assert_eq!(height(), n + made + 30, "{}: and on", p.name);
        }
    }

    /// An arcade that was off for two days: it goes by its own clock, not by the times in the blocks, and takes the
    /// heaviest chain.
    #[test]
    fn an_arcade_that_was_off_takes_the_heaviest_chain() {
        use crate::cheaprun::{RUN, SPAN};
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
        for (base, version, algo) in [(&DIGIBYTE_MAIN, 0x0402, None), (&WOJAKCOIN_MAIN, 1, sha)] {
            let p = params(base, &g, |_| {});
            let v_sha = if p.key == "dgb" { 0x0202 } else { 1 };
            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let (n, off) = (SPAN + RUN + 10, now - 50 * 3600);
            let usual = ending(&g, n, off, v_sha, HARD, 1, sha);
            sync(&s, &mut Src::new(&[&[g.clone()], &usual])).unwrap();
            let mut light: Vec<Block> = Vec::new();
            for i in 0..400 {
                let prev = light.last().unwrap_or(usual.last().unwrap()).hash();
                light.push(block(prev, version, off + 1 + i, EASY, 20_000 + i, algo));
            }
            sync(&s, &mut Src::new(&[&light])).unwrap();
            let tip = db.tip(p.chain_no).unwrap().unwrap().height;
            assert!(tip < n + RUN, "{}: held at {tip}", p.name);
            let heavier = ending(usual.last().unwrap(), 1500, now, v_sha, HARD, 3, sha);
            sync(&s, &mut Src::new(&[&heavier])).unwrap();
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, heavier.last().unwrap().hash(), "{}: the heaviest", p.name);
        }
    }

    /// History under a checkpoint is connected, whatever its blocks weigh.
    #[test]
    fn a_run_under_a_checkpoint_is_not_held() {
        use crate::cheaprun::{RUN, SPAN};
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        let usual = extend(&g, 0, SPAN + RUN + 10, 1, HARD, 1, sha);
        let lost = extend(usual.last().unwrap(), usual.len() as u32, 400, 1, EASY, 2, sha);
        let at = usual.len() as u32 + 300;
        let hash: &'static str = Box::leak(lost[299].hash().to_hex().into_boxed_str());
        let p = params(&WOJAKCOIN_MAIN, &g, |p| p.checkpoints = Box::leak(Box::new([(at, hash)])));
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        sync(&s, &mut Src::new(&[&[g.clone()], &usual, &lost])).unwrap();
        let tip = db.tip(p.chain_no).unwrap().unwrap().height;
        assert!(tip >= at && tip < at + 100, "{tip}");
    }

    /// Harder than the test powLimit (EASY): about 256 hashes a block, work 256 against EASY's 2.
    const HARD: u32 = 0x2000ffff;

    /// On DigiByte and Wojakcoin, blocks whose work isn't checked (groestl) or that sit at the
    /// minimum difficulty extend the tip but confirm nothing for money; a payment counts
    /// confirmations only by the checked work above it, as the chain's real blocks carry it.
    #[test]
    fn money_depth_counts_only_checked_work() {
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        for (p, v_sha, v_free) in [
            (params(&DIGIBYTE_MAIN, &g, |_| {}), 0x0202, 0x0402),
            (params(&WOJAKCOIN_MAIN, &g, |_| {}), 1, 1),
        ] {
            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let honest = extend(&g, 0, 30, v_sha, HARD, 1, sha);
            sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
            let m = db.money_depth_with(p, 20, 10).unwrap();
            assert!(m.confirms());
            for h in [1, 20, 30] {
                assert_eq!(m.at(h), 31 - h, "{}: real blocks confirm one each", p.name);
            }
            assert_eq!(m.at(31), 0);

            // Made-up blocks on the tip: unchecked ones (DigiByte groestl; on Wojakcoin, sha256d at
            // the minimum difficulty), then checked sha256d ones at the minimum difficulty.
            let unchecked = extend(&honest[29], 30, 6, v_free, if p.key == "dgb" { HARD } else { EASY }, 2, if p.key == "dgb" { None } else { sha });
            let cheap = extend(&unchecked[5], 36, 6, v_sha, EASY, 3, sha);
            sync(&s, &mut Src::new(&[&unchecked, &cheap])).unwrap();
            assert_eq!(db.tip(p.chain_no).unwrap().unwrap().height, 42, "{}: they extend the tip", p.name);
            let m = db.money_depth_with(p, 20, 10).unwrap();
            for h in 31..=42 {
                assert_eq!(m.at(h), 0, "{}: a payment at {h} is not confirmed", p.name);
            }
            // The last real block has only its own work above it (worth PROVEN_SHARE blocks).
            assert_eq!(m.at(30), crate::proven::PROVEN_SHARE as u32, "{}", p.name);
            // The default reference (all of a chain this short) leaves the free blocks at 0 too.
            assert_eq!(db.money_depth(p).unwrap().at(31), 0, "{}", p.name);

            // One real block on top: what lies under it is buried under real work again.
            let real = extend(&cheap[5], 42, 1, v_sha, HARD, 4, sha);
            sync(&s, &mut Src::new(&[&real])).unwrap();
            let m = db.money_depth_with(p, 20, 10).unwrap();
            assert_eq!(m.at(43), 1);
            assert_eq!(m.at(31), crate::proven::PROVEN_SHARE as u32, "{}", p.name);
        }
    }

    /// A chain of staked blocks (Kotia after its last PoW height) confirms nothing for money.
    #[test]
    fn staked_chain_confirms_nothing() {
        let g = genesis();
        let p = params(&KOTIA_MAIN, &g, |p| p.pow = PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height: 0, pow_again: None });
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        let staked = extend(&g, 0, 20, 1, HARD, 1, None);
        sync(&s, &mut Src::new(&[&[g.clone()], &staked])).unwrap();
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().height, 20);
        let m = db.money_depth(p).unwrap();
        assert!(!m.confirms());
        assert!((0..=20).all(|h| m.at(h) == 0));
    }

    /// Where every header's work is checked and bounded, money confirmations are the depth.
    #[test]
    fn money_depth_is_plain_where_work_is_bounded() {
        let g = genesis();
        let p = checked_params(&g, |_| {});
        assert!(!p.confirms_by_proven_work());
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        let blocks = extend(&g, 0, 8, 1, EASY, 1, Some(PowAlgo::Sha256d));
        sync(&s, &mut Src::new(&[&[g.clone()], &blocks])).unwrap();
        let m = db.money_depth(p).unwrap();
        assert!(m.confirms());
        assert!((0..=8).all(|h| m.at(h) == 9 - h));
        assert_eq!(m.at(9), 0);
    }

    fn checked_params(g: &Block, tweak: impl FnOnce(&mut ChainParams)) -> &'static ChainParams {
        params(&LITECOIN_MAIN, g, |p| {
            p.pow = PowRule::Single(PowAlgo::Sha256d);
            tweak(p)
        })
    }

    #[test]
    fn checkpoints_hold_in_sync() {
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        let honest = extend(&g, 0, 5, 1, EASY, 1, sha);
        let cp: &'static str = Box::leak(honest[2].hash().to_hex().into_boxed_str());
        let p = checked_params(&g, |p| p.checkpoints = Box::leak(vec![(3, cp)].into_boxed_slice()));

        // Another block at the checkpoint's height is refused.
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        let other3 = extend(&honest[1], 2, 1, 1, EASY, 2, sha);
        let r = sync(&s, &mut Src::new(&[&[g.clone()], &honest[..2], &other3]));
        assert!(matches!(&r, Err(SyncError::BadHeader { height: 3, why }) if why.contains("checkpoint")), "{r:?}");

        // Past the checkpoint, a heavier branch forking below it is refused.
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
        let below = extend(&honest[0], 1, 10, 1, EASY, 3, sha);
        let r = s.sync_headers_once(&mut Src::new(&[&below]));
        assert!(matches!(&r, Err(SyncError::BadHeader { height: 2, why }) if why.contains("checkpoint")), "{r:?}");
        // And if such a branch is stored anyway, the tip does not go back below the checkpoint.
        let mut parent = db.header(p.chain_no, &honest[0].hash()).unwrap().unwrap();
        let mut recs = Vec::new();
        for b in &below {
            let rec = HeaderRec { b: 0, height: parent.height + 1, status: STATUS_HEADER, work: ChainDb::child_work(&parent, b.header.bits), header: b.header, auxpow: vec![] };
            parent = rec.clone();
            recs.push((b.hash(), rec));
        }
        db.put_headers(p.chain_no, &recs).unwrap();
        assert_eq!(db.best_header(p.chain_no).unwrap(), Some(below.last().unwrap().hash()));
        let r = s.sync_blocks(&mut Src::new(&[&below]), 100, 50);
        assert!(matches!(r, Err(SyncError::BelowCheckpoint(3))), "{r:?}");
        assert_eq!(db.tip(p.chain_no).unwrap().unwrap().hash, honest[4].hash());
    }

    #[test]
    fn header_times_are_checked_in_sync() {
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        let p = checked_params(&g, |_| {});
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        let honest = extend(&g, 0, 12, 1, EASY, 1, sha);
        sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
        let tip = honest.last().unwrap();
        // The median of the last 11 (blocks 2..=12) is block 7's time.
        let old = block(tip.hash(), 1, honest[6].header.time, EASY, 50, sha);
        let r = s.sync_headers_once(&mut Src::new(&[&[old]]));
        assert!(matches!(&r, Err(SyncError::BadHeader { height: 13, why }) if why.contains("median")), "{r:?}");
        let ok = block(tip.hash(), 1, honest[6].header.time + 1, EASY, 51, sha);
        assert_eq!(s.sync_headers_once(&mut Src::new(&[&[ok]])).unwrap(), 1);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
        let future = block(tip.hash(), 1, now + 3 * 3600, EASY, 52, sha);
        let r = s.sync_headers_once(&mut Src::new(&[&[future]]));
        assert!(matches!(&r, Err(SyncError::BadHeader { height: 13, why }) if why.contains("ahead")), "{r:?}");
    }

    /// Pepecoin: bits must be exactly the Digishield next work (the step limit alone let any
    /// harder or powLimit bits through).
    #[test]
    fn pepecoin_bits_are_checked_in_sync() {
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        let p = params(&PEPECOIN_TEST, &g, |p| p.pow = PowRule::Single(PowAlgo::Sha256d));
        assert_eq!(p.digishield_from, Some(2));
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        // One-minute blocks at powLimit: Digishield keeps powLimit.
        let honest = extend(&g, 0, 5, 1, EASY, 1, sha);
        sync(&s, &mut Src::new(&[&[g.clone()], &honest])).unwrap();
        let tip = honest.last().unwrap();
        let want = arcade_chain::pepecoin::next_bits(p, 5, tip.header.bits, tip.header.time, Some(honest[3].header.time), tip.header.time + 60);
        assert_eq!(want, EASY);
        let harder = block(tip.hash(), 1, tip.header.time + 60, 0x2000ffff, 50, sha);
        let r = s.sync_headers_once(&mut Src::new(&[&[harder]]));
        assert!(matches!(&r, Err(SyncError::BadHeader { height: 6, why }) if why.contains("difficulty")), "{r:?}");
        let right = block(tip.hash(), 1, tip.header.time + 60, want, 51, sha);
        assert_eq!(s.sync_headers_once(&mut Src::new(&[&[right]])).unwrap(), 1);
    }

    /// An anchor's bits: about 2^17 hashes a block, the easiest whose ASERT product stays within 256 bits.
    const ANCHOR: u32 = 0x1e7fffff;

    /// Headers at Wojakcoin's real heights, on an easy powLimit: `n` on top of `parent` (at `height`), each with the
    /// bits the rule asks (easy ones under it, `bits` on the anchor), `step` seconds apart give or take.
    fn asert_headers(p: &ChainParams, parent: Header, height: u32, n: u32, bits: u32, step: u32, mut anchor: Option<Anchor>) -> Vec<Header> {
        let rule = p.asert.unwrap();
        let (mut v, mut last) = (Vec::new(), parent);
        for h in height + 1..=height + n {
            let bits = if h >= rule.from { rule.next_bits(p.pow_limit_bits, anchor.unwrap(), h, last.time) } else if h == rule.anchor_height() { bits } else { EASY };
            let b = block(last.hash(), 1, last.time + step + h * 37 % 50, bits, h, Some(PowAlgo::Sha256d)).header;
            if h == rule.anchor_height() {
                anchor = Some(Anchor { bits: b.bits, parent_time: last.time });
            }
            v.push(b);
            last = b;
        }
        v
    }

    /// Wojakcoin across block 271,000: blocks with the ASERT bits are taken, the old rule's bits are not, and a branch
    /// that leaves below the anchor is judged by its own anchor.
    #[test]
    fn wojakcoin_bits_are_checked_in_sync_from_271_000() {
        let g = genesis();
        let p = params(&WOJAKCOIN_MAIN, &g, |_| {});
        let c = p.chain_no;
        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        s.ensure_genesis(&mut Src::new(&[&[g.clone()]])).unwrap();
        // Stored up to 270,990, as if synced (what is below 270,980 is left out).
        let first = block(Hash256([5; 32]), 1, T0, EASY, 1, Some(PowAlgo::Sha256d)).header;
        let mut stored = vec![first];
        stored.extend(asert_headers(p, first, 270_980, 10, EASY, 90, None));
        let mut work = U256::ZERO;
        let recs: Vec<_> = stored.iter().zip(270_980..).map(|(h, height)| {
            work = work.checked_add(work_from_bits(h.bits)).unwrap();
            (h.hash(), HeaderRec { b: 0, height, status: STATUS_HEADER, work, header: *h, auxpow: vec![] })
        }).collect();
        db.put_headers(c, &recs).unwrap();
        let at = |h: u32, v: &[Header], from: u32| v[(h - from) as usize];
        let src = |h: &[Header]| Src { headers: h.to_vec(), blocks: HashMap::new() };

        let base = stored[10]; // 270,990
        let main = asert_headers(p, base, 270_990, 60, ANCHOR, 2_000, None); // to 271,050
        // A chain that goes on with the old bits: kept up to 270,999, refused at 271,000.
        let mut old = main[..9].to_vec();
        old.push(block(at(270_999, &main, 270_991).hash(), 1, at(270_999, &main, 270_991).time + 60, ANCHOR, 7, Some(PowAlgo::Sha256d)).header);
        assert_ne!(at(271_000, &main, 270_991).bits, ANCHOR);
        let r = s.sync_headers_once(&mut src(&old));
        assert!(matches!(&r, Err(SyncError::BadHeader { height: 271_000, why }) if why.contains("difficulty")), "{r:?}");
        assert_eq!(db.best_header(c).unwrap(), Some(at(270_999, &main, 270_991).hash()));
        // The upgraded chain, in one batch and over a restart.
        assert_eq!(s.sync_headers_once(&mut src(&main[..30])).unwrap(), 21);
        let s = Syncer::new(&db, p);
        assert_eq!(s.sync_headers_once(&mut src(&main)).unwrap(), 30);
        assert_eq!(db.best_header(c).unwrap(), Some(main[59].hash()));

        // A branch from 270,990 with its own times and bits, so its own anchor.
        let fork = asert_headers(p, base, 270_990, 60, 0x1e6fffff, 2_500, None);
        let bits = |v: &[Header]| at(271_000, v, 270_991).bits;
        assert_ne!(bits(&fork), bits(&main));
        // With the other branch's bits it is refused; with its own, taken.
        let mut wrong = fork[..9].to_vec();
        wrong.push(block(fork[8].hash(), 1, fork[8].time + 60, bits(&main), 8, Some(PowAlgo::Sha256d)).header);
        let r = s.sync_headers_once(&mut src(&wrong));
        assert!(matches!(&r, Err(SyncError::BadHeader { height: 271_000, .. })), "{r:?}");
        assert_eq!(s.sync_headers_once(&mut src(&fork)).unwrap(), 51);
        assert_eq!(db.header(c, &fork[59].hash()).unwrap().unwrap().height, 271_050);
        // Nothing stored breaks the rule.
        assert!(db.asert_recheck(p).unwrap().is_empty());
        assert_eq!(db.state_text(c, "asert_checked").unwrap().as_deref(), Some("271050"));
    }

    /// An arcade updated after the rule's height, on a branch that breaks it with more work than the right one: at
    /// the first sync the branch is marked and its blocks are taken back, in favor of the right one.
    #[test]
    fn a_stored_branch_that_breaks_asert_is_left_at_the_update() {
        use arcade_chain::asert::Asert;
        let g = genesis();
        let sha = Some(PowAlgo::Sha256d);
        let before = params(&WOJAKCOIN_MAIN, &g, |p| p.asert = None);
        let p = params(&WOJAKCOIN_MAIN, &g, |p| p.asert = Some(Asert { from: 10, spacing: 120, half_life: 10_800 }));
        let c = p.chain_no;
        let mut shared = extend(&g, 0, 8, 1, EASY, 1, sha);
        shared.extend(extend(&shared[7], 8, 1, 1, ANCHOR, 1, sha));
        let (a, parent_time) = (&shared[8], shared[7].header.time);
        let anchor = Anchor { bits: ANCHOR, parent_time };
        let mut right: Vec<Block> = Vec::new();
        for h in 10..=14 {
            let last = right.last().unwrap_or(a);
            right.push(block(last.hash(), 1, last.header.time + 2_000, p.asert.unwrap().next_bits(p.pow_limit_bits, anchor, h, last.header.time), h, sha));
        }
        // More of them than an unchecked branch may take back.
        let mut wrong = extend(a, 9, 20, 1, ANCHOR, 2, sha);
        wrong.extend(extend(&wrong[19], 29, UNVERIFIED_REORG_DEPTH, 1, EASY, 2, sha));
        let (n, last) = (wrong.len(), wrong.last().unwrap().clone());
        let (_d, db) = open();
        sync(&Syncer::new(&db, before), &mut Src::new(&[&[g.clone()], &shared, &wrong])).unwrap();
        assert_eq!(db.tip(c).unwrap().unwrap().hash, last.hash());

        // The update. Nothing new from the peer yet: back to the last block both have.
        let s = Syncer::new(&db, p);
        assert_eq!(s.sync_headers_once(&mut Src::new(&[&shared])).unwrap(), 0);
        assert_eq!(db.best_header(c).unwrap(), Some(a.hash()));
        assert_eq!(db.header(c, &last.hash()).unwrap().unwrap().status, STATUS_INVALID);
        assert_eq!(s.sync_blocks(&mut Src::new(&[]), 100, 50).unwrap().disconnected as usize, n);
        assert_eq!(db.tip(c).unwrap().unwrap().hash, a.hash());
        // Then the right branch; a peer still on the wrong one changes nothing.
        sync(&s, &mut Src::new(&[&[g.clone()], &shared, &right])).unwrap();
        assert_eq!(db.tip(c).unwrap().unwrap().hash, right[4].hash());
        let more = extend(&last, 9 + n as u32, 1, 1, EASY, 3, sha);
        let r = s.sync_headers_once(&mut Src::new(&[&more]));
        assert!(matches!(r, Err(SyncError::BuildsOnInvalid { .. })), "{r:?}");
        assert_eq!(db.best_header(c).unwrap(), Some(right[4].hash()));
        // The same as an arcade that never saw the wrong branch.
        let (_d2, fresh) = open();
        sync(&Syncer::new(&fresh, p), &mut Src::new(&[&[g.clone()], &shared, &right])).unwrap();
        assert_eq!(fresh.tip(c).unwrap().unwrap().hash, right[4].hash());
        assert_eq!(db.money_depth(p).unwrap().tip(), fresh.money_depth(p).unwrap().tip());
    }

    /// A header whose id shares its first 4 bytes with the tip's (the HDR key) is kept beside
    /// it, not over it: the tip's own bytes and work stay, and the chain goes on. On DigiByte a
    /// header of an algorithm checked nowhere here needs no work, so such a match costs about
    /// 2^32 hashes.
    #[test]
    fn a_header_sharing_the_tips_key_is_kept_beside_it() {
        let g = genesis();
        let p = params(&DIGIBYTE_MAIN, &g, |_| {});
        let c = p.chain_no;
        // A birthday match: honest sha256d candidates, then made-up groestl headers (no work).
        let mut by_key: HashMap<[u8; 4], u32> = HashMap::new();
        for tag in 0..150_000u32 {
            let b = block(g.hash(), 0x0202, T0 + 60, EASY, tag, Some(PowAlgo::Sha256d));
            by_key.insert(b.hash().0[..4].try_into().unwrap(), tag);
        }
        let mut forged = Header { version: 0x0402, prev: g.hash(), merkle_root: Hash256::ZERO, time: T0 + 61, bits: TINY, nonce: 0 };
        let tag = loop {
            if let Some(t) = by_key.get(&forged.hash().0[..4]) {
                break *t;
            }
            forged.nonce += 1;
        };
        let a = block(g.hash(), 0x0202, T0 + 60, EASY, tag, Some(PowAlgo::Sha256d));
        assert_eq!(a.hash().0[..4], forged.hash().0[..4]);
        assert_ne!(a.hash(), forged.hash());

        let (_d, db) = open();
        let s = Syncer::new(&db, p);
        sync(&s, &mut Src::new(&[&[g.clone()], &[a.clone()]])).unwrap();
        let before = db.header(c, &a.hash()).unwrap().unwrap();
        assert_eq!(s.sync_headers_once(&mut Src { headers: vec![forged], blocks: HashMap::new() }).unwrap(), 1);
        // Both are there, each with its own bytes.
        let after = db.header(c, &a.hash()).unwrap().unwrap();
        assert_eq!(after.header, a.header);
        assert_eq!(after.work, before.work);
        assert_eq!(db.header(c, &forged.hash()).unwrap().unwrap().header, forged);
        assert_eq!(db.tip(c).unwrap().unwrap().hash, a.hash());
        // The tip's real child is taken, and the chain moves on.
        let child = block(a.hash(), 0x0202, T0 + 120, EASY, 999_999, Some(PowAlgo::Sha256d));
        sync(&s, &mut Src::new(&[&[g, a.clone(), child.clone()]])).unwrap();
        assert_eq!(db.tip(c).unwrap().unwrap().hash, child.hash());
        assert_eq!(db.header_hash_at(p, 1).unwrap(), Some(a.hash()));
        // Stored again (a second round of the same headers), nothing changes.
        db.put_headers(c, &[(forged.hash(), db.header(c, &forged.hash()).unwrap().unwrap())]).unwrap();
        assert_eq!(db.header(c, &a.hash()).unwrap().unwrap().header, a.header);
        assert_eq!(db.header(c, &forged.hash()).unwrap().unwrap().header, forged);
    }

    mod copies {
        use super::*;
        use arcade_chain::hash::{sha256, sha256d};
        use arcade_chain::params::{SCRIPT_P2SH, SCRIPT_WITNESS};

        const WS: &[u8] = &[0x00, 0x63, 0x0b, b'i', b'n', b's', b'c', b'r', b'i', b'p', b't', b'i', b'o', b'n', 0x68, 0x51];

        fn mine(prev: Hash256, time: u32, txs: &[Vec<u8>], ids: &[Hash256]) -> Vec<u8> {
            let mut header = Header { version: 1, prev, merkle_root: merkle_root(ids), time, bits: EASY, nonce: 0 };
            while !meets_target(&try_pow_hash(PowAlgo::Scrypt, &header.encode()).unwrap(), EASY) {
                header.nonce += 1;
            }
            let mut raw = header.encode().to_vec();
            write_varint(&mut raw, txs.len() as u64);
            for t in txs {
                raw.extend_from_slice(t);
            }
            raw
        }

        /// (full, stripped) coinbase paying `script`, with a witness commitment if given.
        fn coinbase(tag: u8, script: &[u8], commit: Option<[u8; 32]>) -> (Vec<u8>, Vec<u8>) {
            let build = |wit: bool| {
                let mut o = Vec::new();
                o.extend_from_slice(&1i32.to_le_bytes());
                if wit {
                    o.extend_from_slice(&[0, 1]);
                }
                write_varint(&mut o, 1);
                o.extend_from_slice(&[0; 32]);
                o.extend_from_slice(&u32::MAX.to_le_bytes());
                write_varint(&mut o, 2);
                o.extend_from_slice(&[1, tag]);
                o.extend_from_slice(&u32::MAX.to_le_bytes());
                write_varint(&mut o, if commit.is_some() { 2 } else { 1 });
                o.extend_from_slice(&50u64.to_le_bytes());
                write_varint(&mut o, script.len() as u64);
                o.extend_from_slice(script);
                if let Some(c) = commit {
                    o.extend_from_slice(&0u64.to_le_bytes());
                    write_varint(&mut o, 38);
                    o.extend_from_slice(&[0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed]);
                    o.extend_from_slice(&c);
                }
                if wit {
                    write_varint(&mut o, 1);
                    write_varint(&mut o, 32);
                    o.extend_from_slice(&[0; 32]);
                }
                o.extend_from_slice(&0u32.to_le_bytes());
                o
            };
            (build(commit.is_some()), build(false))
        }

        /// (full, stripped) spend of `prev`:0 with WS (an inscription, say) in its witness.
        fn spend(prev: Hash256) -> (Vec<u8>, Vec<u8>) {
            let build = |wit: bool| {
                let mut o = Vec::new();
                o.extend_from_slice(&2i32.to_le_bytes());
                if wit {
                    o.extend_from_slice(&[0, 1]);
                }
                write_varint(&mut o, 1);
                o.extend_from_slice(&prev.0);
                o.extend_from_slice(&0u32.to_le_bytes());
                write_varint(&mut o, 0);
                o.extend_from_slice(&u32::MAX.to_le_bytes());
                write_varint(&mut o, 1);
                o.extend_from_slice(&1u64.to_le_bytes());
                write_varint(&mut o, 1);
                o.push(0x51);
                if wit {
                    write_varint(&mut o, 1);
                    write_varint(&mut o, WS.len() as u64);
                    o.extend_from_slice(WS);
                }
                o.extend_from_slice(&0u32.to_le_bytes());
                o
            };
            (build(true), build(false))
        }

        fn src(raws: &[&Vec<u8>]) -> Src {
            let bs: Vec<Block> = raws.iter().map(|r| Block::parse(r).unwrap()).collect();
            Src { headers: bs.iter().map(|b| b.header).collect(), blocks: bs.iter().zip(raws).map(|(b, r)| (b.hash(), (*r).clone())).collect() }
        }

        /// A SegWit block sent without its witnesses is refused as a damaged copy, whether or
        /// not the chain's block rules are enforced: never kept (its bytes would be stored for
        /// good, the witness gone), never marked invalid (the real block would be refused for
        /// good). The full copy from another source then connects.
        fn stripped(enforced: bool) {
            let g = genesis();
            let p = params(&LITECOIN_MAIN, &g, |p| {
                let mut br = p.block_rules.unwrap();
                br.script_flags = |_| SCRIPT_P2SH | SCRIPT_WITNESS;
                br.bip34_height = u32::MAX;
                br.min_version = |_| 1;
                br.version_rule = None;
                br.enforced = enforced;
                p.block_rules = Some(br);
            });
            let c = p.chain_no;
            let mut spk = vec![0x00, 0x20];
            spk.extend_from_slice(&sha256(WS));
            let (cb1, _) = coinbase(1, &spk, None);
            let cb1_id = Tx::parse(&cb1).unwrap().txid;
            let b1 = mine(g.hash(), T0 + 60, &[cb1], &[cb1_id]);
            let b1_hash = Block::parse(&b1).unwrap().hash();
            let (sp_full, sp_bare) = spend(cb1_id);
            let sp_id = Tx::parse(&sp_full).unwrap().txid;
            let mut buf = merkle_root(&[Hash256::ZERO, sha256d(&sp_full)]).0.to_vec();
            buf.extend_from_slice(&[0; 32]);
            let (cb2_full, cb2_bare) = coinbase(2, &[0x51], Some(sha256d(&buf).0));
            let cb2_id = Tx::parse(&cb2_full).unwrap().txid;
            let full = mine(b1_hash, T0 + 120, &[cb2_full, sp_full], &[cb2_id, sp_id]);
            let bare = mine(b1_hash, T0 + 120, &[cb2_bare, sp_bare], &[cb2_id, sp_id]);
            let id = Block::parse(&full).unwrap().hash();
            assert_eq!(Block::parse(&bare).unwrap().hash(), id, "same block id");
            let graw = g.encode();

            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let mut bad = src(&[&graw, &b1, &bare]);
            s.ensure_genesis(&mut bad).unwrap();
            while s.sync_headers_once(&mut bad).unwrap() > 0 {}
            let r = s.sync_blocks(&mut bad, 100, 50);
            assert!(matches!(&r, Err(SyncError::BadBlock { why, .. }) if why.contains("witnesses")), "enforced={enforced}: {r:?}");
            assert_eq!(db.tip(c).unwrap().unwrap().hash, b1_hash, "connected up to the damaged copy");
            assert_ne!(db.header(c, &id).unwrap().unwrap().status, crate::db::STATUS_INVALID);
            assert_eq!(db.block_raw(c, &id).unwrap(), None, "nothing of the copy kept");

            let mut ok = src(&[&graw, &b1, &full]);
            s.sync_blocks(&mut ok, 100, 50).unwrap();
            assert_eq!(db.tip(c).unwrap().unwrap().hash, id);
            assert_eq!(db.block_raw(c, &id).unwrap().unwrap(), full, "the witness is kept");
        }

        #[test]
        fn a_copy_without_witnesses_is_refused_rules_not_enforced() {
            stripped(false);
        }

        #[test]
        fn a_copy_without_witnesses_is_refused_rules_enforced() {
            stripped(true);
        }

        /// Bytes after the transactions (not covered by the merkle root) on a chain without
        /// MWEB: a damaged copy, not stored as part of the block.
        #[test]
        fn a_copy_with_bytes_after_its_transactions_is_refused() {
            let g = genesis();
            let p = params(&DIGIBYTE_MAIN, &g, |_| {});
            let c = p.chain_no;
            let a = block(g.hash(), 0x0202, T0 + 60, EASY, 1, Some(PowAlgo::Sha256d));
            let mut padded = a.encode();
            padded.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
            let graw = g.encode();
            let (_d, db) = open();
            let s = Syncer::new(&db, p);
            let mut bad = src(&[&graw, &padded]);
            s.ensure_genesis(&mut bad).unwrap();
            while s.sync_headers_once(&mut bad).unwrap() > 0 {}
            let r = s.sync_blocks(&mut bad, 100, 50);
            assert!(matches!(&r, Err(SyncError::BadBlock { why, .. }) if why.contains("after its transactions")), "{r:?}");
            assert_eq!(db.tip(c).unwrap().unwrap().hash, g.hash());
            s.sync_blocks(&mut Src::new(&[&[g, a.clone()]]), 100, 50).unwrap();
            assert_eq!(db.tip(c).unwrap().unwrap().hash, a.hash());
            assert_eq!(db.block_raw(c, &a.hash()).unwrap().unwrap(), a.encode());
        }
    }
}

/// Where the time of fetching headers went, a chain: asking a source and waiting for its
/// answer (with our locator's lookups), checking the headers (proof of work, the rules, each
/// one's lookups in the store), writing them. Summed since the last [`header_times_take`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HeaderTimes {
    pub ask: std::time::Duration,
    pub check: std::time::Duration,
    pub write: std::time::Duration,
    pub headers: u64,
    pub batches: u64,
}

static HEADER_TIMES: std::sync::Mutex<Vec<(u16, HeaderTimes)>> = std::sync::Mutex::new(Vec::new());

fn header_times_add(c: u16, d: [std::time::Duration; 3], n: u32) {
    let mut g = HEADER_TIMES.lock().unwrap();
    let i = g.iter().position(|x| x.0 == c).unwrap_or_else(|| {
        g.push((c, HeaderTimes::default()));
        g.len() - 1
    });
    let t = &mut g[i].1;
    (t.ask, t.check, t.write, t.headers, t.batches) = (t.ask + d[0], t.check + d[1], t.write + d[2], t.headers + u64::from(n), t.batches + 1);
}

/// The times summed for chain `c` so far, and start again from zero.
pub fn header_times_take(c: u16) -> HeaderTimes {
    let mut g = HEADER_TIMES.lock().unwrap();
    g.iter().position(|x| x.0 == c).map(|i| g.swap_remove(i).1).unwrap_or_default()
}

impl HeaderTimes {
    /// "asking 12.0s, checking 3.4s, writing 0.6s over 5 batches": one line for the timing list.
    pub fn text(&self) -> String {
        format!("asking the sources {:.1}s, checking {:.1}s, writing {:.1}s over {} batches ({} headers)", self.ask.as_secs_f64(), self.check.as_secs_f64(), self.write.as_secs_f64(), self.batches, self.headers)
    }
}
