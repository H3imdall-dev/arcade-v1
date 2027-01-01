//! The init build's one pass over the stored blocks (docs/INDEXINIT.md §2).
//!
//! The build used to read every stored block three times: once for the tx index, once for the
//! rules check and once for the coin set. The rules check and the coin set also looked up every
//! input's spent coin by its txid in the tx index (a random read or two per input). Here the
//! blocks are read once:
//!
//! - **readers** (several threads, a few heights at a time) read and parse each block, and write
//!   its tx index rows into sorted run files;
//! - **the replay** (one thread, in height order) keeps the coin set in memory (crate::coinset:
//!   each transaction that still has coins by its full txid, with its place, block number and
//!   position, and its coins packed in one flat arena; the budget counts what it holds). Every input finds its coin there, with no lookup in the
//!   tx index, and the block goes on to the checkers with the coins it spends;
//! - **checkers** (the rules check's threads) check the blocks against the chain's rules, each
//!   with its spent coins, as `rules::replay` does.
//!
//! The rows and the coin set come out as the steps one by one give them (tested). Two things
//! differ, and only on a chain the older path got wrong. A txid made twice (BIP30) spends the
//! later copy by height, not by block number. A txid is matched in full, not by its index
//! prefix. A block with an input whose coin the replay doesn't have (a broken chain: the build
//! refuses it either way) is checked against the rules after the tx index is written, the older
//! way, so the build gives the same answer for it.
//!
//! When the coin set passes its memory budget, the pass stops building it in memory and stops
//! the rules check there. With the join on (the default, `Plan::join`), the replay writes the
//! coins it holds and every later output and spend to sorted runs instead (crate::initjoin), and
//! the build finishes the coin set and the rules from those without a lookup per input. With it
//! off, the pass goes on reading for the tx index only and the build does the rest the older way
//! (the rules from where they stopped, the coin set on disk).
//!
//! The same pass, given the join's spent coins (`Plan::feed`), is the join's rules check: it
//! reads the blocks from where the rules stopped and hands each to the checkers with its spent
//! coins from the feed.

use crate::coreimport::Sorted;
use crate::db::{is_unspendable_on, raw_block_at, ChainDb};
use crate::ixinit::{rec, Buf, Runs};
use crate::rules::{Report, Spent};
use crate::schema::*;
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256};
use arcade_store::key::be_u32;
use arcade_store::{Result, StoreError};
use crate::coinset::CoinSet;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Heights a reader takes at a time.
const CHUNK: u32 = if cfg!(test) { 3 } else { 16 };
/// Bytes of read blocks waiting for the replay before readers ahead of it wait.
const WINDOW: usize = if cfg!(test) { 4000 } else { 512 << 20 };

/// The coin set's budget beside the address build's extract (`extract` bytes, crate::ixinit::
/// OnePass::mem, ~3 GB at 8 readers) on a machine with `mem` bytes of memory: its own when both
/// fit in half of it, else the extract's bytes come out of it (as when the memory isn't known).
pub(crate) fn beside_extract(budget: usize, extract: usize, mem: Option<u64>) -> usize {
    match mem {
        Some(m) if (budget as u64).saturating_add(extract as u64) <= m / 2 => budget,
        _ => budget.saturating_sub(extract),
    }
}

/// The machine's memory in bytes (/proc/meminfo MemTotal; None elsewhere).
pub(crate) fn mem_total() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb: u64 = s.lines().find(|l| l.starts_with("MemTotal:"))?.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb.saturating_mul(1024))
}

fn err(s: impl Into<String>) -> StoreError {
    StoreError::Other(s.into())
}

/// What the pass is to build.
pub(crate) struct Plan {
    /// The first height read (1, or where the rules check carries on with a `feed`).
    pub from: u32,
    /// The last height (the pass reads from..=to).
    pub to: u32,
    /// Tx index rows for heights from here (None: no tx index).
    pub txs_from: Option<u32>,
    /// Rules checked for heights from here (None: no rules check).
    pub rules_from: Option<u32>,
    /// Whether the coin set is wanted (the replay runs for the rules check either way).
    pub coins: bool,
    /// Bytes the coin set may take in memory.
    pub budget: usize,
    /// The rules check's threads.
    pub threads: usize,
    pub all_scripts: bool,
    /// Past the budget, carry on with the coin set in sorted runs in this folder
    /// (crate::initjoin) instead of dropping it. None: the older way.
    pub join: Option<PathBuf>,
    /// The join's spent coins: no coin set in memory, each block's spent coins from here (a
    /// rules check only).
    pub feed: Option<Mutex<crate::initjoin::Feed>>,
}

pub(crate) enum Coins {
    /// Not asked for.
    Off,
    /// The coin set as OUTPUTS rows, in key order (made as they are read).
    Mem(crate::coinset::Rows),
    /// Over the memory budget at this height: built no further.
    Over(u32),
    /// Over the memory budget, carried on in sorted runs (crate::initjoin) from `Emit::at`.
    Join(Box<crate::initjoin::Emit>),
}

pub(crate) struct Passed {
    pub txs: Option<Sorted>,
    pub coins: Coins,
    /// Inputs whose coin the replay doesn't have.
    pub missing: u64,
    /// done_to: every height up to it checked, or waiting in `deferred`.
    pub rules: Option<Report>,
    /// Heights whose rules check waits for the tx index (an input's coin not in the replay).
    pub deferred: Vec<u32>,
    pub stopped: bool,
    pub took: Duration,
}

/// A read block on its way to the replay.
struct Read {
    hash: Hash256,
    b: u32,
    blk: Block,
    bytes: usize,
}

#[derive(Default)]
struct Ready {
    blocks: BTreeMap<u32, Read>,
    bytes: usize,
    /// The height the replay takes next.
    next: u32,
    abort: bool,
}

/// A block for the checkers, with its spent coins (per transaction, per input: the coin's
/// value | height | coinbase | script, and whether it is a peg-out).
struct Job {
    h: u32,
    hash: Hash256,
    blk: Block,
    spent: Vec<Vec<(Box<[u8]>, bool)>>,
}

/// The rules check's progress: what is counted, the heights handed out and not finished, and
/// the last height handed out (or let through: deferred).
struct Checks {
    report: Report,
    open: BTreeSet<u32>,
    handed: u32,
}

impl Checks {
    fn done_to(&self) -> u32 {
        self.open.first().map(|h| h - 1).unwrap_or(self.handed)
    }
}

/// A coin as the replay keeps it: value (LE) | height (LE) | coinbase | the full script.
fn full_coin(value: u64, height: u32, coinbase: bool, script: &[u8]) -> Box<[u8]> {
    let mut v = Vec::with_capacity(13 + script.len());
    v.extend_from_slice(&value.to_le_bytes());
    v.extend_from_slice(&height.to_le_bytes());
    v.push(coinbase as u8);
    v.extend_from_slice(script);
    v.into_boxed_slice()
}

fn spent_of(v: &[u8], pegout: bool) -> Spent<'_> {
    Spent {
        value: u64::from_le_bytes(v[0..8].try_into().unwrap()),
        height: u32::from_le_bytes(v[8..12].try_into().unwrap()),
        coinbase: v[12] != 0,
        script: &v[13..],
        pegout,
    }
}

/// The coin set in memory at block `at`, written to the join's runs (crate::initjoin): each
/// transaction with coins left by its txid, an older copy of a txid made again straight into the
/// coin set (nothing can spend it). The memory goes back once it is written.
fn spill(dir: &Path, c: u16, at: u32, set: CoinSet, outputs_first: bool) -> Result<crate::initjoin::Emit> {
    let mut e = crate::initjoin::Emit::new(dir, c, at, outputs_first)?;
    set.for_each(&mut |x| if x.kept { e.kept(x.b, x.p, x.vout, x.full) } else { e.output(x.txid, x.vout, x.height, x.b, x.p, x.hogex, x.full) })?;
    Ok(e)
}

impl ChainDb {
    /// Read the stored main chain's blocks 1..=plan.to once, for the tx index, the rules check
    /// and the coin set (see the module notes). Nothing is written to the database. A stop
    /// returns `stopped` with the rules check's progress; a block not stored here is an error.
    pub(crate) fn init_pass(&self, params: &ChainParams, plan: &Plan, tmp: &Path, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Passed> {
        self.init_pass_with(params, plan, None, tmp, stop, note)
    }

    /// As [`ChainDb::init_pass`]; with `extract` its readers also write the address build's
    /// step 1 rows of each block they read (crate::ixinit::OnePass), from the same parse.
    pub(crate) fn init_pass_with(&self, params: &ChainParams, plan: &Plan, extract: Option<&crate::ixinit::OnePass<'_>>, tmp: &Path, stop: &AtomicBool, note: &mut dyn FnMut(String)) -> Result<Passed> {
        let c = params.chain_no;
        let t0 = Instant::now();
        let to = plan.to;
        std::fs::create_dir_all(tmp).map_err(|e| err(e.to_string()))?;
        let from = plan.from.max(1);
        // Read ahead while the pass runs (arcade_store::Streaming).
        let _streaming = self.streaming(c);
        let runs = Runs::new(tmp, &format!("txs-{c}"));
        // The tx index rows from the address build's extract when it reads the same blocks: its
        // `t` runs hold them (txid -> block number | position, sorted by txid, which sorts as the
        // tx index's 12-byte keys do), so they are not sorted and written a second time.
        let txs_by_extract = extract.filter(|x| plan.txs_from.is_some_and(|f| f <= from) && x.covers(from, to));
        let ready = Mutex::new(Ready { next: from, ..Default::default() });
        let cv = Condvar::new();
        let next = AtomicU32::new(from);
        let failed: Mutex<Option<StoreError>> = Mutex::new(None);
        let readers = crate::cpushare::threads(crate::cpushare::all_cores().min(8));
        let checkers = crate::cpushare::threads(plan.threads).max(1);
        let rules_from = plan.rules_from.filter(|f| *f <= to);
        let checks = Mutex::new(Checks {
            report: Report { from: rules_from.unwrap_or(1), to, done_to: rules_from.unwrap_or(1).saturating_sub(1), ..Default::default() },
            open: BTreeSet::new(),
            handed: rules_from.unwrap_or(1).saturating_sub(1),
        });
        let halt = AtomicBool::new(false);
        let abort = |e: Option<StoreError>| {
            if let Some(e) = e {
                failed.lock().unwrap().get_or_insert(e);
            }
            halt.store(true, Ordering::Relaxed);
            ready.lock().unwrap().abort = true;
            cv.notify_all();
        };
        let read = || -> Result<()> {
            let mut buf = Buf::new(&runs);
            let mut xst = extract.map(|x| x.state());
            loop {
                if halt.load(Ordering::Relaxed) {
                    break;
                }
                crate::cpushare::pace();
                crate::pace::wait(c);
                let lo = next.fetch_add(CHUNK, Ordering::Relaxed);
                if lo > to {
                    break;
                }
                let hi = lo.saturating_add(CHUNK - 1).min(to);
                let mut got = Vec::with_capacity((hi - lo + 1) as usize);
                self.store(c).read(|r| {
                    for h in lo..=hi {
                        let hv = r.get(HEIGHT, &k_height(c, h))?.ok_or_else(|| err(format!("height {h} is not on the main chain")))?;
                        let (hash, b) = (Hash256(hv[..32].try_into().unwrap()), be_u32(&hv, 32));
                        let raw = raw_block_at(r, c, b)?.ok_or_else(|| err(format!("block {h}'s transactions are held by other arcades (Shared storage)")))?;
                        got.push((h, hash, b, raw));
                    }
                    Ok(())
                })?;
                for (h, hash, b, raw) in got {
                    let blk = Block::parse_with(&raw, &params.format).map_err(|e| err(format!("block {h} does not parse: {e}")))?;
                    if let (Some(x), Some(st)) = (extract, xst.as_mut()) {
                        x.block(st, h, b, &blk.txs)?;
                    }
                    if txs_by_extract.is_none() && plan.txs_from.is_some_and(|f| h >= f) {
                        for (p, tx) in blk.txs.iter().enumerate() {
                            let mut bp = b.to_be_bytes().to_vec();
                            bp.extend_from_slice(&(p as u32).to_be_bytes());
                            buf.push(rec(&k_txs(c, &tx.txid.t12()), &bp))?;
                        }
                    }
                    let bytes = raw.len() * 2 + 256;
                    let mut q = ready.lock().unwrap();
                    // Ahead of the replay with the window full: wait (the reader holding the
                    // height it needs never waits).
                    while !q.abort && h != q.next && q.bytes > WINDOW {
                        q = cv.wait(q).unwrap();
                    }
                    if q.abort {
                        return Ok(());
                    }
                    q.bytes += bytes;
                    q.blocks.insert(h, Read { hash, b, blk, bytes });
                    drop(q);
                    cv.notify_all();
                }
            }
            if let (Some(x), Some(st)) = (extract, xst.take()) {
                x.done(st)?;
            }
            buf.flush()
        };
        let (jobs_tx, jobs_rx) = std::sync::mpsc::sync_channel::<Job>(checkers * 2);
        let jobs_rx = Mutex::new(jobs_rx);
        let check = || {
            crate::rules::blocks_in_parallel(checkers > 1);
            loop {
                let job = jobs_rx.lock().unwrap().recv();
                let Ok(job) = job else { break };
                if halt.load(Ordering::Relaxed) {
                    continue; // left open: done_to stays under it
                }
                crate::cpushare::pace();
                let spent: Vec<Vec<Spent>> = job.spent.iter().map(|v| v.iter().map(|(x, pegout)| spent_of(x, *pegout)).collect()).collect();
                let mut part = Report::default();
                crate::rules::check_into(self, params, job.h, &job.hash, &job.blk, &spent, plan.all_scripts, &mut part);
                let mut k = checks.lock().unwrap();
                k.open.remove(&job.h);
                crate::rules::add_part(&mut k.report, part);
            }
        };
        // The replay, on this thread.
        let mut set = CoinSet::new();
        let mut missing = 0u64;
        let mut over: Option<u32> = None;
        let mut deferred: Vec<u32> = Vec::new();
        let mut emit: Option<crate::initjoin::Emit> = None;
        let mut last = Instant::now();
        let replay_on = rules_from.is_some() || plan.coins;
        let what = if plan.feed.is_some() { "the rules check with the joined coins" } else { "one pass over the blocks (tx index, rules, coin set)" };
        let mut replay = |jobs: &std::sync::mpsc::SyncSender<Job>, note: &mut dyn FnMut(String)| -> Result<()> {
            for h in from..=to {
                let got = {
                    let mut q = ready.lock().unwrap();
                    loop {
                        if q.abort {
                            return Ok(());
                        }
                        if stop.load(Ordering::Relaxed) {
                            drop(q);
                            abort(None);
                            return Ok(());
                        }
                        if let Some(x) = q.blocks.remove(&h) {
                            q.bytes -= x.bytes;
                            q.next = h + 1;
                            break x;
                        }
                        q = cv.wait_timeout(q, Duration::from_millis(100)).unwrap().0;
                    }
                };
                cv.notify_all();
                if h == from || last.elapsed() >= Duration::from_secs(if cfg!(test) { 0 } else { 5 }) {
                    let rules = rules_from.map(|_| format!(" · rules checked to {} of {to}", checks.lock().unwrap().done_to())).unwrap_or_default();
                    let held = match (&emit, over) {
                        (Some(e), _) => format!(" · coin set in sorted runs from block {}", e.at),
                        (None, Some(_)) => String::new(),
                        (None, None) if plan.feed.is_some() => String::new(),
                        (None, None) => format!(" · {} coins", set.len()),
                    };
                    note(format!("{what}: block {h} of {to}{held}{rules}"));
                    crate::initprog::set(c, if plan.feed.is_some() { "rules" } else { "pass" }, u64::from(h + 1 - from), u64::from(to + 1 - from), "blocks");
                    last = Instant::now();
                }
                if let Some(e) = emit.as_mut() {
                    // Past the budget with the join: every output and spend to the runs.
                    let Read { b, blk, .. } = got;
                    for (p, tx) in blk.txs.iter().enumerate() {
                        let p = p as u32;
                        if !tx.is_coinbase() {
                            for (i, inp) in tx.inputs.iter().enumerate() {
                                e.spend(&inp.prevout.txid.0, inp.prevout.vout, h, p, i as u32)?;
                            }
                        }
                        let coinbase = tx.is_coinbase() || tx.is_coinstake();
                        for (vout, o) in tx.outputs.iter().enumerate() {
                            if !is_unspendable_on(params, o.value, &o.script_pubkey) {
                                e.output(&tx.txid.0, vout as u32, h, b, p, tx.hogex, &full_coin(o.value, h, coinbase, &o.script_pubkey))?;
                            }
                        }
                    }
                    continue;
                }
                if !replay_on || over.is_some() {
                    continue;
                }
                let Read { hash, b, blk, .. } = got;
                let check_it = rules_from.is_some_and(|f| h >= f);
                if let Some(feed) = &plan.feed {
                    // The join's rules check: the spent coins from the feed.
                    if !check_it {
                        continue;
                    }
                    let spent = feed.lock().unwrap().take(h, &blk)?;
                    let mut k = checks.lock().unwrap();
                    k.handed = h;
                    match spent {
                        None => deferred.push(h),
                        Some(spent) => {
                            k.open.insert(h);
                            drop(k);
                            if jobs.send(Job { h, hash, blk, spent }).is_err() {
                                return Ok(());
                            }
                        }
                    }
                    continue;
                }
                let mut spent: Vec<Vec<(Box<[u8]>, bool)>> = Vec::with_capacity(if check_it { blk.txs.len() } else { 0 });
                let mut lacks = false;
                set.block(b, h);
                // A transaction's outputs into the set. A txid made again (BIP30) takes over: the older copy's
                // coins stay, unspendable.
                let make = |set: &mut CoinSet, p: usize, tx: &arcade_chain::Tx| -> Result<()> {
                    for (vout, o) in tx.outputs.iter().enumerate() {
                        if !is_unspendable_on(params, o.value, &o.script_pubkey) {
                            set.push_coin(vout as u32, o.value, &o.script_pubkey);
                        }
                    }
                    set.finish_tx(&tx.txid.0, b, p as u32, tx.hogex, tx.is_coinbase() || tx.is_coinstake())
                };
                // Bitcoin Cash (CTOR): every output of the block first, then the spends (as connect_one).
                let outputs_first = params.format.cash;
                if outputs_first {
                    for (p, tx) in blk.txs.iter().enumerate() {
                        make(&mut set, p, tx)?;
                    }
                }
                for (p, tx) in blk.txs.iter().enumerate() {
                    let mut sv = Vec::new();
                    if !tx.is_coinbase() {
                        for i in &tx.inputs {
                            match set.spend(&i.prevout.txid.0, i.prevout.vout, check_it) {
                                Some((x, pegout)) => {
                                    if let Some(x) = x {
                                        sv.push((x, pegout));
                                    }
                                }
                                None => {
                                    missing += 1;
                                    lacks = true;
                                }
                            }
                        }
                    }
                    if check_it {
                        spent.push(sv);
                    }
                    if !outputs_first {
                        make(&mut set, p, tx)?;
                    }
                }
                if check_it {
                    let mut k = checks.lock().unwrap();
                    k.handed = h;
                    if lacks {
                        deferred.push(h);
                    } else {
                        k.open.insert(h);
                        drop(k);
                        if jobs.send(Job { h, hash, blk, spent }).is_err() {
                            return Ok(());
                        }
                    }
                }
                set.tidy();
                if set.bytes() > plan.budget && set.garbage() >= plan.budget / 16 {
                    // What the gaps hold back first, when it is worth a compaction: close under
                    // the budget the set would be compacted block after block.
                    set.compact();
                }
                if set.bytes() > plan.budget || set.full() {
                    over = Some(h);
                    if let (Some(dir), true) = (&plan.join, plan.coins) {
                        note(format!("the coin set is over its memory budget (ARCADE_INIT_COINS_MB) at block {h}: it goes on in sorted runs"));
                        emit = Some(spill(dir, c, h, std::mem::take(&mut set), params.format.cash)?);
                        crate::initprog::spill(c, u64::from(to - h), u64::from(to + 1 - from));
                        continue;
                    }
                    set = CoinSet::new();
                    note(format!("the coin set is over its memory budget (ARCADE_INIT_COINS_MB) at block {h}: the pass goes on for the tx index only"));
                    if plan.txs_from.is_none() {
                        abort(None);
                        return Ok(());
                    }
                }
            }
            Ok(())
        };
        std::thread::scope(|sc| {
            let (read, check, abort) = (&read, &check, &abort);
            let rs: Vec<_> = (0..readers).map(|_| sc.spawn(move || if let Err(e) = read() { abort(Some(e)) })).collect();
            let cs: Vec<_> = (0..if rules_from.is_some() { checkers } else { 0 }).map(|_| sc.spawn(check)).collect();
            if let Err(e) = replay(&jobs_tx, note) {
                abort(Some(e));
            }
            drop(jobs_tx);
            for h in rs.into_iter().chain(cs) {
                let _ = h.join();
            }
        });
        if let Some(e) = failed.into_inner().unwrap() {
            runs.remove();
            return Err(e);
        }
        let k = checks.into_inner().unwrap();
        let mut report = k.report;
        report.done_to = k.open.first().map(|h| h - 1).unwrap_or(k.handed).max(report.done_to);
        report.broken.sort();
        let stopped = stop.load(Ordering::Relaxed) || halt.load(Ordering::Relaxed) && over.is_none();
        if stopped {
            runs.remove();
        }
        let coins = match (over, emit) {
            (Some(_), Some(e)) if !stopped => Coins::Join(Box::new(e)),
            (Some(h), _) => Coins::Over(h),
            (None, _) if plan.coins && !stopped => Coins::Mem(set.into_rows(c)),
            (None, _) => Coins::Off,
        };
        Ok(Passed {
            txs: match txs_by_extract {
                _ if plan.txs_from.is_none() || stopped => None,
                Some(x) => Some(x.txs_rows()?),
                None => Some(runs.sorted()?),
            },
            coins,
            missing,
            rules: rules_from.map(|_| report),
            deferred,
            stopped,
            took: t0.elapsed(),
        })
    }
}
