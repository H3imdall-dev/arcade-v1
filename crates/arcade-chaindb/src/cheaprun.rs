//! Blocks that carry almost none of their chain's usual work wait a while before they are connected, so that the chain's
//! heavier blocks, where there are any, are heard of first.
//!
//! A block waits when the [`RUN`] blocks up to it carry less than 1/[`SHARE`] of the work the [`SPAN`] blocks before
//! those did, block for block, and nothing built on it since makes up for it (a chain whose heaviest miners paused goes
//! on with their next block). Its header is kept, and a heavier branch is taken the moment one is there.
//!
//! A chain that really lost that much of its miners' work goes on after a day: [`WAIT`] seconds after this arcade first
//! held the run, by its own clock (kept across restarts, STATE "cheap_runs"), and once it was asking for blocks for
//! [`STEADY`] seconds of them since it started. Then the run is connected, and from there on its blocks are measured
//! against its own. History waits only if the chain never came back from such a loss, and not under a checkpoint its
//! headers reach.
//!
//! Chains whose rules allow minimum-difficulty blocks (test chains) make such runs as a matter of course and are left
//! alone. So is a branch that reaches a staked chain's staked blocks: each counts the same there, and the last mined
//! blocks before them may have been few.

use crate::db::{ChainDb, HeaderRec};
use crate::schema::{k_state, STATE};
use arcade_chain::hash::Hash256;
use arcade_chain::params::ChainParams;
use arcade_store::Result;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// How many blocks in a row are weighed: fewer than any reorg may take back.
pub const RUN: u32 = crate::sync::UNVERIFIED_REORG_DEPTH - 10;
/// The blocks before them they are compared with.
pub const SPAN: u32 = 1000;
/// A run carrying less than 1/SHARE of what the blocks before it did is held. (On DigiByte, 90 blocks that happen to be
/// without one of its heaviest algorithm still carry 1/80 and aren't.)
pub const SHARE: u64 = 100;
/// How long a run is held (seconds since it was first held here), and how much of that this process was asking for
/// blocks: the time between two looks at the run, each counted up to LOOK (a computer asleep asks nobody).
pub const WAIT: u64 = 24 * 3600;
pub const STEADY: u64 = 3600;
const LOOK: u64 = 300;
/// Blocks of a run let go after which it is measured against itself.
const OWN_SPAN: u32 = 10;
/// Runs remembered for a chain: past that the one held longest ago goes.
const RUNS: usize = 16;
/// STATE: the runs held on a chain: per run the first block held, when that was (u64 BE), and 1 once it was let go.
const HELD: &str = "cheap_runs";

const _: () = assert!(RUN < crate::db::UNDO_DEPTH && RUN < crate::sync::UNVERIFIED_REORG_DEPTH);

/// A run held here: its first block, since when, and whether it was let go.
#[derive(Clone, Copy, PartialEq)]
struct Held {
    first: Hash256,
    since: u64,
    gone: bool,
}

/// The runs held by this process (chain, first block): when each was last looked at, and for how long it was in all.
static SEEN: Mutex<BTreeMap<(u16, [u8; 32]), (u64, u64)>> = Mutex::new(BTreeMap::new());

impl ChainDb {
    fn held_runs(&self, c: u16) -> Result<Vec<Held>> {
        let v = self.store(c).read(|r| r.get(STATE, &k_state(c, HELD)))?.unwrap_or_default();
        Ok(v.chunks_exact(41)
            .map(|x| Held { first: Hash256(x[..32].try_into().unwrap()), since: u64::from_be_bytes(x[32..40].try_into().unwrap()), gone: x[40] == 1 })
            .collect())
    }

    fn put_held_runs(&self, c: u16, runs: &[Held]) -> Result<()> {
        let v: Vec<u8> = runs.iter().flat_map(|h| [&h.first.0[..], &h.since.to_be_bytes(), &[h.gone as u8]].concat()).collect();
        self.wstore(c)?.write(|w| w.put(STATE, &k_state(c, HELD), &v))
    }

    /// Whether the run whose first block is `first` was held long enough at `now`; noted either way.
    fn waited_out(&self, c: u16, runs: &mut Vec<Held>, first: Hash256, now: u64) -> Result<bool> {
        let seen = {
            let mut m = SEEN.lock().unwrap();
            let s = m.entry((c, first.0)).or_insert((now, 0));
            *s = (now, s.1 + now.saturating_sub(s.0).min(LOOK));
            s.1
        };
        let at = match runs.iter().position(|h| h.first == first) {
            Some(i) if runs[i].since <= now => i,
            old => {
                match old {
                    Some(i) => runs[i].since = now,
                    None => {
                        if runs.len() >= RUNS {
                            runs.remove(0);
                        }
                        runs.push(Held { first, since: now, gone: false });
                    }
                }
                self.put_held_runs(c, runs)?;
                return Ok(false);
            }
        };
        if now - runs[at].since < WAIT || seen < STEADY {
            return Ok(false);
        }
        runs[at].gone = true;
        self.put_held_runs(c, runs)?;
        Ok(true)
    }

    /// How many of `path` (the hashes just above the connected block at `fork`, in order) may be connected at `now`, of
    /// the first `most`.
    pub(crate) fn past_cheap_runs(&self, params: &ChainParams, fork: u32, path: &[Hash256], most: usize, now: u64) -> Result<usize> {
        let most = path.len().min(most);
        if params.min_difficulty_blocks {
            return Ok(most);
        }
        let c = params.chain_no;
        // The hash at `height` on this branch: in `path`, or connected at or under the fork.
        let hash_at = |height: u32| -> Result<Option<Hash256>> {
            match height.checked_sub(fork + 1) {
                Some(i) => Ok(path.get(i as usize).copied()),
                None => self.hash_at(c, height),
            }
        };
        let at = |height: u32| -> Result<Option<HeaderRec>> {
            match hash_at(height)? {
                Some(h) => self.header(c, &h),
                None => Ok(None),
            }
        };
        let Some(best) = path.last().map(|h| self.header(c, h)).transpose()?.flatten() else { return Ok(most) };
        if params.staked_from().is_some_and(|f| best.height >= f) {
            return Ok(most);
        }
        // Up to the highest checkpoint this branch goes through, it is the chain's own.
        let mut passed = 0;
        for (h, x) in params.checkpoints.iter().chain(params.init_checkpoint.iter()).filter(|x| x.0 > fork) {
            if hash_at(*h)?.is_some_and(|b| b.to_hex() == *x) {
                passed = passed.max(*h);
            }
        }
        // The last run let go on this branch: its first block's height.
        let mut runs = self.held_runs(c)?;
        let mut own = None;
        for r in runs.iter().filter(|r| r.gone) {
            if let Some(rec) = self.header(c, &r.first)? {
                if hash_at(rec.height)? == Some(r.first) {
                    own = own.max(Some(rec.height));
                }
            }
        }
        for i in 0..most {
            let height = fork + 1 + i as u32;
            if height <= passed {
                continue;
            }
            let Some(start) = height.checked_sub(RUN).filter(|s| *s >= SPAN) else { continue };
            // What the run is measured against: the SPAN blocks before it, or as many as there are of a run let go.
            let span = match own.filter(|h| *h <= height) {
                Some(h) if height - h < OWN_SPAN => continue,
                Some(h) => SPAN.min(height - h),
                None => SPAN,
            };
            let (Some(from), Some(before)) = (at(start)?, at(start - span)?) else { continue };
            let Some(usual) = from.work.checked_sub(before.work) else { continue };
            // work / blocks < usual / span / SHARE (work that overflows the left side is not little).
            let cheap = |to: &HeaderRec| {
                let work = to.work.checked_sub(from.work).and_then(|w| w.mul_u64(SHARE * span as u64));
                let usual = usual.mul_u64((to.height - from.height) as u64);
                work.zip(usual).is_some_and(|(w, u)| w < u)
            };
            // (The best header first: it is heavy enough all through the chain's history.)
            if !cheap(&best) {
                continue;
            }
            let Some(rec) = at(height)? else { continue };
            if cheap(&rec) {
                // (Once it waited, all of it goes on: its first blocks can be much heavier than its last.)
                return Ok(if self.waited_out(c, &mut runs, path[i], now)? { most } else { i });
            }
        }
        Ok(most)
    }

    /// As if the runs held on chain `c` had been held `secs` longer (`steady`: and this process had been asking all that time).
    #[cfg(test)]
    pub(crate) fn age_held_runs(&self, c: u16, secs: u64, steady: bool) {
        let mut runs = self.held_runs(c).unwrap();
        for r in &mut runs {
            r.since -= secs;
            if let Some(s) = SEEN.lock().unwrap().get_mut(&(c, r.first.0)).filter(|_| steady) {
                s.1 += secs;
            }
        }
        self.put_held_runs(c, &runs).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::STATUS_HEADER;
    use arcade_chain::params::{KOTIA_MAIN, WOJAKCOIN_MAIN};
    use arcade_chain::pow::{PowAlgo, PowRule, U256};
    use arcade_chain::Header;

    const NOW: u64 = 1_800_000_000;

    /// Headers above height 0 carrying `works`, with nothing connected; the hashes, in order.
    fn headers(db: &ChainDb, p: &ChainParams, tag: u8, works: &[u64]) -> Vec<Hash256> {
        let mut all = U256::ZERO;
        let mut recs = Vec::new();
        for (i, w) in works.iter().enumerate() {
            let mut n = [0u8; 32];
            n[..8].copy_from_slice(&w.to_le_bytes());
            all = all.checked_add(U256::from_le_bytes(&n)).unwrap();
            let mut hash = [tag; 32];
            hash[..4].copy_from_slice(&(i as u32).to_be_bytes());
            let header = Header { version: 1, prev: Hash256::ZERO, merkle_root: Hash256::ZERO, time: 0, bits: 0, nonce: 0 };
            recs.push((Hash256(hash), HeaderRec { b: 0, height: i as u32 + 1, status: STATUS_HEADER, work: all, header, auxpow: vec![] }));
        }
        db.put_headers(p.chain_no, &recs).unwrap();
        recs.into_iter().map(|r| r.0).collect()
    }

    fn open() -> (tempfile::TempDir, ChainDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        (dir, db)
    }

    /// A small chain that lost its large pools, its blocks getting easier one by one: it waits once, not again and again.
    /// The hour counts the time blocks were asked for, not a night the computer slept.
    #[test]
    fn a_chain_that_got_easier_step_by_step_waits_once() {
        let p = &WOJAKCOIN_MAIN;
        let (_d, db) = open();
        let mut works = vec![1u64 << 40; (SPAN + RUN + 10) as usize];
        while works.len() < 2_800 {
            works.push((works.last().unwrap() * 2 / 3).max(1 << 14));
        }
        let path = headers(&db, p, 0xa1, &works);
        let take = |now: u64| db.past_cheap_runs(p, 0, &path, path.len(), now).unwrap();
        let first = take(NOW);
        assert!(first > (SPAN + RUN + 10) as usize && first < (SPAN + 2 * RUN + 20) as usize, "{first}");
        // Ten minutes, then asleep for two days.
        for s in 1..=40 {
            assert_eq!(take(NOW + 15 * s), first);
        }
        let woke = NOW + 2 * 86_400;
        for s in 0..45 {
            assert_eq!(take(woke + 60 * s), first, "{s} minutes after");
        }
        assert_eq!(take(woke + 60 * 45), path.len(), "an hour in all");
    }

    /// A chain that goes over from mined blocks to staked ones, with few mined ones at the end, doesn't wait there.
    #[test]
    fn the_last_mined_blocks_before_staked_ones_do_not_wait() {
        let from = SPAN + RUN + 400;
        let p = |last_pow_height| ChainParams { pow: PowRule::PowThenStake { algo: PowAlgo::Scrypt, last_pow_height }, ..KOTIA_MAIN.clone() };
        let (_d, db) = open();
        let works: Vec<u64> = (0..from + 200).map(|i| if i < SPAN + RUN + 10 { 1 << 30 } else { 1 << 20 }).collect();
        let path = headers(&db, &KOTIA_MAIN, 0xb2, &works);
        assert_eq!(db.past_cheap_runs(&p(from), 0, &path, path.len(), NOW).unwrap(), path.len());
        assert!(db.past_cheap_runs(&p(1_000_000), 0, &path, path.len(), NOW).unwrap() < path.len(), "all of them mined: they wait");
    }
}
