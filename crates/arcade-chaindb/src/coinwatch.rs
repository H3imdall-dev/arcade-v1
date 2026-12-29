//! Step 4 of the address build (address coins) without a coin lookup per row
//! (docs/ADDRBUILD.md, "Step 4 without a lookup per row").
//!
//! An address coin is written only while its coin is unspent. The rows were made from the coins
//! unspent at some height (the join: every block read up to its target; the coin scans: the
//! coin table at the time each page was read), so the only rows that can be stale are coins
//! spent by blocks connected since. Instead of looking every row's coin up in the coin table
//! (one random page read per row on a hard drive), the build keeps the set of coins spent by
//! the blocks above an *as-of* point `(A, hash at A)` and looks up only:
//!
//! - rows whose as-of is not known (older records, a scan that saw the chain change at `A`);
//! - rows of coins made above `A` (the few made in the last `ASOF_DEPTH` blocks before the target);
//! - rows whose coin is in the set.
//!
//! Why that is exact (the same rows as a lookup for every row): a row with as-of `A` and coin
//! height `<= A` is a coin of the chain through `(A, hash)` unspent at `A`. At the write, in
//! the same transaction: the main chain still has that hash at `A`; the coin table is complete
//! at a height `f >= A` of the main chain (`coins_at`; the coin cache, if any, holds only
//! blocks above it); and every block of the main chain in `(A, tip]` has had its spends put in
//! the set (the tip's hash is in `seen`, and a block is only put in `seen` together with all
//! its ancestors down to `A + 1`). So if the coin is not in the table it was spent by a block
//! in `(A, f]`, and it is in the set. If any of the three fails, every row of that write is
//! looked up, as before.
//!
//! Reorgs: a block disconnected above `A` puts its spent coins back in the table; whether its
//! spends are still in the set doesn't matter (a row in the set is only looked up). Blocks of
//! the new branch are added before the write can vouch for any row (by hash, not height). A
//! reorg reaching `A` changes the hash there: then every row is looked up. `A` is `ASOF_DEPTH`
//! (`UNDO_DEPTH + 1`) below the build's target, a block that already had no undo record when
//! the target was set, so it can't be disconnected.
//!
//! A block's spends come from its undo record (each coin it deleted from the coin table) while
//! it has one (the last 1,000 blocks); older blocks are read and each input's transaction is
//! found through the tx index, every candidate taken (a candidate too many only means a lookup).
//! A transaction made in a block of the window itself is not looked up: its coins are above
//! `A`, so their rows are looked up anyway. A block that can't be read (pruned) or an input
//! whose transaction isn't in the tx index stops the shortcut for the rest of the build.
//!
//! `ARCADE_ADDR_COIN_FAST=0` (or `ChainDb::set_addr_coin_fast`) looks every row up, as before.

use crate::db::{decode_tip, is_pruned, ChainDb, Rd, UNDO_DEPTH};
use crate::schema::*;
use crate::undo::UndoOp;
use arcade_chain::params::ChainParams;
use arcade_chain::Tx;
use arcade_store::key::be_u32;
use arcade_store::Result;
use std::collections::{HashMap, HashSet};

/// How far below the build's target its as-of point is.
pub(crate) const ASOF_DEPTH: u32 = if cfg!(test) { 3 } else { UNDO_DEPTH + 1 };

/// An as-of point: a height and the main chain's block hash there.
pub(crate) type AsOf = (u32, [u8; 32]);

/// The as-of point for rows made up to `upto` (None near genesis: every row is looked up).
pub(crate) fn asof_at<R: Rd>(r: &R, c: u16, upto: u32) -> Result<Option<AsOf>> {
    let a = upto.saturating_sub(ASOF_DEPTH);
    if a == 0 {
        return Ok(None);
    }
    Ok(r.get(HEIGHT, &k_height(c, a))?.map(|v| (a, v[..32].try_into().unwrap())))
}

fn on_main<R: Rd>(r: &R, c: u16, h: u32, hash: &[u8; 32]) -> Result<bool> {
    Ok(r.get(HEIGHT, &k_height(c, h))?.is_some_and(|v| v[..32] == hash[..]))
}

/// In this snapshot: the main chain goes through `m`, and the coin table is complete at a
/// height at or above it (so a coin read from it is unspent at `m` on that chain).
pub(crate) fn asof_holds<R: Rd>(r: &R, c: u16, m: &AsOf) -> Result<bool> {
    if !on_main(r, c, m.0, &m.1)? {
        return Ok(false);
    }
    let Some(at) = r.get(STATE, &k_state(c, "coins_at"))?.map(|v| decode_tip(&v)) else { return Ok(false) };
    Ok(at.height >= m.0 && on_main(r, c, at.height, &at.hash.0)?)
}

impl ChainDb {
    /// Whether step 4 may skip lookups: None = on unless ARCADE_ADDR_COIN_FAST=0.
    pub fn set_addr_coin_fast(&self, on: Option<bool>) {
        self.addr_coin_fast.store(match on { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn addr_coin_fast_on(&self) -> bool {
        match self.addr_coin_fast.load(std::sync::atomic::Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => std::env::var("ARCADE_ADDR_COIN_FAST").map(|v| v != "0").unwrap_or(true),
        }
    }
}

/// The coins spent above the lowest as-of point, kept up with the tip while step 4 runs.
pub(crate) struct Watch<'a> {
    db: &'a ChainDb,
    params: &'a ChainParams,
    /// Every as-of point a row relies on.
    marks: Vec<AsOf>,
    /// The lowest of them: the set holds the spends of the main chain's blocks above it.
    from: u32,
    /// Coins (block number, position, vout: the coin key without its chain prefix) spent above `from`.
    keys: HashSet<[u8; 12]>,
    /// Blocks whose spends are in `keys` (each with its ancestors down to `from + 1`).
    seen: HashSet<[u8; 32]>,
    /// Transactions of the blocks read whole (their coins are above `from`).
    made: HashSet<[u8; 32]>,
    /// Why the shortcut is off for the rest of the build.
    pub broken: Option<String>,
    /// Rows written through the watch, and of those, looked up in the coin table.
    pub rows: u64,
    pub checked: u64,
    /// Blocks taken in: by undo record, read whole; inputs' transactions found in the tx index.
    pub by_undo: u64,
    pub by_read: u64,
    pub found: u64,
}

impl<'a> Watch<'a> {
    pub(crate) fn new(db: &'a ChainDb, params: &'a ChainParams, mut marks: Vec<AsOf>) -> Option<Watch<'a>> {
        marks.sort_unstable();
        marks.dedup();
        let from = marks.first()?.0;
        Some(Watch {
            db,
            params,
            marks,
            from,
            keys: HashSet::new(),
            seen: HashSet::new(),
            made: HashSet::new(),
            broken: None,
            rows: 0,
            checked: 0,
            by_undo: 0,
            by_read: 0,
            found: 0,
        })
    }

    pub(crate) fn from(&self) -> u32 {
        self.from
    }

    fn marks_hold<R: Rd>(&self, r: &R) -> Result<bool> {
        let c = self.params.chain_no;
        for m in &self.marks {
            if !on_main(r, c, m.0, &m.1)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether the row's coin must be looked up: its as-of `a` unknown, the coin made above it,
    /// or spent above the lowest as-of point.
    pub(crate) fn needs_lookup(&self, coin: &[u8], height: u32, a: Option<u32>) -> bool {
        match a {
            None => true,
            Some(a) => height > a || coin.get(2..14).and_then(|k| <[u8; 12]>::try_from(k).ok()).is_none_or(|k| self.keys.contains(&k)),
        }
    }

    /// Takes in the main chain's blocks above `from` not yet seen. False: rows can't rely on
    /// the set now (the chain changed at an as-of point, or the shortcut is off).
    pub(crate) fn refresh(&mut self) -> Result<bool> {
        if self.broken.is_some() {
            return Ok(false);
        }
        let c = self.params.chain_no;
        let todo = self.db.store(c).read(|r| {
            if !self.marks_hold(r)? {
                return Ok(None);
            }
            let Some(tip) = r.get(STATE, &k_state(c, "tip"))?.map(|v| decode_tip(&v)) else { return Ok(None) };
            let mut out = Vec::new();
            let mut h = tip.height;
            while h > self.from {
                let Some(v) = r.get(HEIGHT, &k_height(c, h))? else { return Ok(None) };
                let hash: [u8; 32] = v[..32].try_into().unwrap();
                if self.seen.contains(&hash) {
                    break;
                }
                out.push((hash, be_u32(&v, 32)));
                h -= 1;
            }
            out.reverse();
            Ok(Some(out))
        })?;
        let Some(todo) = todo else { return Ok(false) };
        if !todo.is_empty() {
            // Anything that keeps a block's spends from being known (an error too) turns the
            // shortcut off: every row is looked up, as before.
            match self.take_in(&todo) {
                Ok(Ok(())) => self.seen.extend(todo.iter().map(|(h, _)| *h)),
                Ok(Err(why)) => self.broken = Some(why),
                Err(e) => self.broken = Some(e.to_string()),
            }
        }
        if self.broken.is_some() {
            return Ok(false);
        }
        Ok(true)
    }

    /// The spends of `blocks` (ancestors first) into `keys`. Err(why) when one can't be known.
    fn take_in(&mut self, blocks: &[([u8; 32], u32)]) -> Result<std::result::Result<(), String>> {
        let c = self.params.chain_no;
        let format = self.params.format;
        // Undo records first (every coin the block deleted from the coin table); the blocks
        // without one are read: each input's transaction id and vout.
        let mut need: HashMap<[u8; 32], Vec<u32>> = HashMap::new();
        let got = self.db.store(c).read(|r| {
            for (_, b) in blocks {
                let there = crate::undo::each_part(r, c, *b, |ops| {
                    for op in ops {
                        if let UndoOp::Restore { table, key, old: Some(_) } = op {
                            if table == OUTPUTS && key.len() == 14 {
                                self.keys.insert(key[2..14].try_into().unwrap());
                            }
                        }
                    }
                    Ok(())
                })?;
                if there {
                    self.by_undo += 1;
                    continue;
                }
                let rows = r.scan_prefix(BLOCK_TX, &k_block(c, *b))?;
                if rows.is_empty() {
                    return Ok(Err(format!("block {b} has no transactions stored")));
                }
                for (_, raw) in rows {
                    if is_pruned(&raw) {
                        return Ok(Err(format!("block {b} is pruned")));
                    }
                    let Ok(tx) = Tx::parse_with(&raw, &format) else { return Ok(Err(format!("block {b}: a transaction doesn't parse"))) };
                    self.made.insert(tx.txid.0);
                    if tx.is_coinbase() {
                        continue;
                    }
                    for i in &tx.inputs {
                        need.entry(i.prevout.txid.0).or_default().push(i.prevout.vout);
                    }
                }
                self.by_read += 1;
            }
            Ok(Ok(()))
        })?;
        if got.is_err() {
            return Ok(got);
        }
        // A transaction of the window: its coins are above the as-of points (looked up anyway).
        // (A txid repeated while an earlier copy still has coins is invalid since BIP30.)
        need.retain(|t, _| !self.made.contains(t));
        if need.is_empty() {
            return Ok(Ok(()));
        }
        // The rest through the tx index, every candidate (a 12-byte prefix may have several), on
        // several threads (one random read each on a hard drive).
        let need: Vec<([u8; 32], Vec<u32>)> = need.into_iter().collect();
        let threads = crate::cpushare::threads(crate::cpushare::all_cores().min(8));
        let per = need.len().div_ceil(threads);
        let db = self.db;
        let parts: Vec<Result<std::result::Result<Vec<[u8; 12]>, String>>> = std::thread::scope(|sc| {
            let hs: Vec<_> = need
                .chunks(per)
                .map(|part| {
                    sc.spawn(move || {
                        db.store(c).read(|r| {
                            let mut out = Vec::new();
                            for (txid, vouts) in part {
                                let t12: [u8; 12] = txid[..12].try_into().unwrap();
                                let mut cands: Vec<[u8; 8]> = r.scan(TXS, &k_txs(c, &t12))?.into_iter().filter_map(|(_, bp)| bp.get(..8).and_then(|x| x.try_into().ok())).collect();
                                for (b, p) in crate::txruns::find(r, r.store_id(), c, &t12)? {
                                    let mut bp = [0u8; 8];
                                    bp[..4].copy_from_slice(&b.to_be_bytes());
                                    bp[4..].copy_from_slice(&p.to_be_bytes());
                                    cands.push(bp);
                                }
                                if cands.is_empty() {
                                    return Ok(Err(format!("transaction {} is not in the tx index", arcade_chain::Hash256(*txid))));
                                }
                                for bp in &cands {
                                    for v in vouts {
                                        let mut k = [0u8; 12];
                                        k[..8].copy_from_slice(bp);
                                        k[8..].copy_from_slice(&v.to_be_bytes());
                                        out.push(k);
                                    }
                                }
                            }
                            Ok(Ok(out))
                        })
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(arcade_store::StoreError::Other("coin watch thread panicked".into())))).collect()
        });
        for p in parts {
            match p? {
                Ok(keys) => self.keys.extend(keys),
                Err(why) => return Ok(Err(why)),
            }
        }
        self.found += need.len() as u64;
        Ok(Ok(()))
    }

    /// In the write's own transaction: rows may rely on the set (see the module notes).
    pub(crate) fn vouches<R: Rd>(&self, r: &R) -> Result<bool> {
        if self.broken.is_some() || !self.marks_hold(r)? {
            return Ok(false);
        }
        let c = self.params.chain_no;
        let Some(tip) = r.get(STATE, &k_state(c, "tip"))?.map(|v| decode_tip(&v)) else { return Ok(false) };
        if tip.height > self.from && !self.seen.contains(&tip.hash.0) {
            return Ok(false);
        }
        let Some(at) = r.get(STATE, &k_state(c, "coins_at"))?.map(|v| decode_tip(&v)) else { return Ok(false) };
        let top = self.marks.iter().map(|m| m.0).max().unwrap_or(0);
        Ok(at.height >= top && on_main(r, c, at.height, &at.hash.0)?)
    }
}
