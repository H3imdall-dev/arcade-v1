//! Faster blocks for Bitcoin Cash: CHIP-2025-03 (v1.3.1, "Accepted", last edited 2026-12-05; gitlab.com/0353F40E/fablous,
//! its readme and implementation-cpp/src: block_ticks, subsidy_ticks, asert_ticks, abla_ticks, timelock_ticks, ftl).
//! One-minute blocks from the May 2027 upgrade: off on mainnet and testnet4 ([`Schedule::OFF`]; turning it on is
//! setting that network's `last_slow` height), on for chipnet, which has had them since 2026-11-15 (block 332,451 on:
//! Bitcoin Cash Node 29.2.1 peers serve them; v1 synced and checked chipnet through them, see [`CHIP`]).
//!
//! The CHIP counts the chain in "ticks", seconds of target time: every block up to the activation height H_a adds 600,
//! every later one 60, and T(h) is the tick of block h, its own included (T(0) = 0). The rules that counted blocks
//! count ticks instead, so each one keeps its meaning in time:
//! - the subsidy: 50 BCH halving every 210,000 "chunks" of 600 ticks, each block paid by its share of 600 seconds;
//! - ASERT: the schedule is in ticks, and a target is scaled by 600 over the block's interval (asert.rs target_ticks);
//! - testnets' min-difficulty blocks after twice the block's own interval (1,200 s, then 120 s);
//! - ABLA: rates and sizes per 600 seconds, the limit scaled by the interval (abla.rs; 3.2 MB at 60 s);
//! - coinbase maturity 60,000 ticks (1,000 one-minute blocks); height lock times and BIP68 height locks in units of 600
//!   ticks; a coinbase always final after H_a;
//! - the future time limit 12 minutes instead of 2 hours, read from the node's own clock.
//!
//! H_a is a height here. The CHIP finds it on the chain (the last block before the first whose parent's median time
//! past reaches the activation time, chipnet 1794744000, mainnet 1810382400) and has nodes hard-code it once final;
//! v1 takes the hard-coded height. Left out (not followed by v1, or not specified to the byte): the MTP discovery of
//! H_a, the BIP34 coinbase-collision rule (named txids at mainnet 1,983,702, a forbidden coinbase shape from
//! max(H_a + 1, 3,708,179)), Bitcoin Cash Node's parking and finalization depths, mining and relay policy.

/// The base interval and the interval after activation (seconds, ticks per block).
pub const BASE_INTERVAL: u64 = 600;
pub const FAST_INTERVAL: u64 = 60;
/// COINBASE_MATURITY_TICKS: 60,000 (100 blocks of 600, 1,000 of 60).
pub const COINBASE_MATURITY_TICKS: u64 = 60_000;
/// LOCK_UNIT_TICKS: a height lock of n counts n × 600 ticks.
pub const LOCK_UNIT_TICKS: u64 = 600;
/// CHUNKS_PER_ERA_BCH: halvings every 210,000 chunks of 600 ticks.
pub const CHUNKS_PER_ERA: u64 = 210_000;
pub const MAX_HALVINGS: u64 = 64;
/// LOCKTIME_THRESHOLD: lock times under it are heights.
pub const LOCKTIME_THRESHOLD: u32 = 500_000_000;
/// The future time limits before and after (seconds).
pub const FTL_BEFORE: u64 = 2 * 60 * 60;
pub const FTL_AFTER: u64 = 12 * 60;

/// A network's block-interval schedule: 600 seconds through `last_slow` (H_a), 60 after. None: 600 for ever.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Schedule {
    pub last_slow: Option<u32>,
}

/// The schedule of each Bitcoin Cash network. Mainnet and testnet4 expect it from the May 2027 upgrade (MTP
/// 1810382400): off until their H_a is known.
pub const MAIN: Schedule = Schedule::OFF;
pub const TEST4: Schedule = Schedule::OFF;
/// Chipnet: on since its activation time 1794744000 (2026-11-15 12:00 UTC). Block 332,450 is the last of 600 ticks:
/// the first whose median time past reaches that time (332,449's is under it), so 332,451 is the first one-minute
/// block, the first whose ASERT bits are ten times the target (as its peers serve them).
pub const CHIP: Schedule = Schedule { last_slow: Some(332_450) };

/// The CHIP's activation time of each network (median time past): what its H_a is found by.
pub fn activation_time(key: &str) -> Option<u32> {
    match key {
        "bch" | "bchtest" => Some(1_810_382_400),
        "bchchip" => Some(1_794_744_000),
        _ => None,
    }
}

/// The schedule by chain key (off for every chain that isn't Bitcoin Cash).
pub fn schedule(key: &str) -> Schedule {
    match key {
        "bch" => MAIN,
        "bchtest" => TEST4,
        "bchchip" => CHIP,
        _ => Schedule::OFF,
    }
}

impl Schedule {
    pub const OFF: Schedule = Schedule { last_slow: None };

    /// Whether the block at `height` is under the 2027 rules (it is after H_a).
    pub fn active_at(&self, height: u32) -> bool {
        self.last_slow.is_some_and(|a| height > a)
    }

    /// GetBlockIntervalTime: the ticks block `height` adds (600 for block 0, which adds none).
    pub fn interval(&self, height: u32) -> u64 {
        if self.active_at(height) { FAST_INTERVAL } else { BASE_INTERVAL }
    }

    /// HeightToTick: T(height), block `height`'s own ticks included.
    pub fn tick(&self, height: u32) -> u64 {
        match self.last_slow {
            Some(a) if height > a => a as u64 * BASE_INTERVAL + (height - a) as u64 * FAST_INTERVAL,
            _ => height as u64 * BASE_INTERVAL,
        }
    }

    /// GetBlockSubsidyTicks: ((50 × COIN) >> halvings) × τ / 600, halvings = chunk / 210,000, chunk = ⌈T / 600⌉; the
    /// shift before the scaling. Off, this is Bitcoin's subsidy at the same height.
    pub fn subsidy(&self, height: u32) -> u64 {
        let chunk = self.tick(height).div_ceil(BASE_INTERVAL);
        let halvings = chunk / CHUNKS_PER_ERA;
        if halvings >= MAX_HALVINGS {
            return 0;
        }
        ((50 * crate::bitcoin::COIN) >> halvings) * self.interval(height) / BASE_INTERVAL
    }

    /// CoinbaseMatureTicks: a coinbase output of block `coin` may be spent in block `at` when T(at) − T(coin) ≥ 60,000.
    pub fn coinbase_mature(&self, coin: u32, at: u32) -> bool {
        let (tb, tc) = (self.tick(at), self.tick(coin));
        tb >= tc && tb - tc >= COINBASE_MATURITY_TICKS
    }

    /// IsFinalTxTicks, height mode: a lock time `lock` (under [`LOCKTIME_THRESHOLD`], not 0) is past in block `at`
    /// when T(at) > 600 × lock. (Lock time 0, time locks and all-final sequences are as before.)
    pub fn height_lock_past(&self, lock: u32, at: u32) -> bool {
        self.tick(at) > LOCK_UNIT_TICKS * lock as u64
    }

    /// SequenceMatureTicks, height mode: an input with relative lock `n` (blocks) spending a coin of block `coin` is
    /// mature in block `at` when T(at) − T(coin) ≥ 600 × n.
    pub fn height_sequence_mature(&self, n: u32, coin: u32, at: u32) -> bool {
        let (tb, tf) = (self.tick(at), self.tick(coin));
        tb >= tf && tb - tf >= LOCK_UNIT_TICKS * n as u64
    }

    /// A testnet's min-difficulty block: more than twice the block's own interval after its parent.
    pub fn min_difficulty_gap(&self, height: u32) -> i64 {
        2 * self.interval(height) as i64
    }

    /// MaxTime (ftl.h): the latest time a header at `height` may carry, by the node's own clock `now`, its parent's
    /// median time past `mtp_prev` (None: unknown here). Two hours before the 2027 rules; 12 minutes after, or one
    /// second past the median while that is still ahead of the clock.
    pub fn max_time(&self, height: u32, mtp_prev: Option<u64>, now: u64) -> u64 {
        if !self.active_at(height) {
            return now + FTL_BEFORE;
        }
        match mtp_prev {
            Some(m) if m > now + FTL_AFTER => (now + FTL_BEFORE).min(m + 1),
            _ => now + FTL_AFTER,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitcoin::{subsidy, COIN};

    #[test]
    fn off_but_on_chipnet() {
        for k in ["bch", "bchtest", "btc", "doge"] {
            assert_eq!(schedule(k), Schedule::OFF);
        }
        assert_eq!(schedule("bchchip").last_slow, Some(332_450));
    }

    /// Off, every rule is the block-counting one it replaces.
    #[test]
    fn off_is_the_old_rules() {
        let s = Schedule::OFF;
        for h in [0u32, 1, 99, 100, 209_999, 210_000, 630_000, 845_891, 13_439_999, 13_440_000, u32::MAX / 2] {
            assert_eq!(s.tick(h), h as u64 * 600);
            assert_eq!(s.interval(h), 600);
            assert_eq!(s.subsidy(h), subsidy(h, 50 * COIN, 210_000), "{h}");
            assert!(!s.active_at(h));
            assert_eq!(s.min_difficulty_gap(h), 1200);
            assert_eq!(s.max_time(h, Some(u64::MAX / 4), 1000), 1000 + 7200);
        }
        for c in [0u32, 5, 1000] {
            for d in 0..200u32 {
                assert_eq!(s.coinbase_mature(c, c + d), d >= 100);
                // Core: final when lock < height; BIP68: coin height + n − 1 < height.
                assert_eq!(s.height_lock_past(c + 1, c + d), c + 1 < c + d);
                assert_eq!(s.height_sequence_mature(7, c, c + d), (c + 7 - 1) < c + d);
            }
        }
    }

    /// On: the CHIP's example activation height, its tick formula, the subsidy and the locks counted in time.
    #[test]
    fn on_counts_ticks() {
        let a = 1_003_670u32;
        let s = Schedule { last_slow: Some(a) };
        assert!(!s.active_at(a) && s.active_at(a + 1));
        assert_eq!((s.interval(a), s.interval(a + 1)), (600, 60));
        assert_eq!(s.tick(a), a as u64 * 600);
        assert_eq!(s.tick(a + 10), a as u64 * 600 + 600);
        // The subsidy: 3.125 BCH a 10-minute block in the fourth era, 0.3125 a minute after.
        assert_eq!(s.subsidy(a), 3 * COIN + COIN / 8);
        assert_eq!(s.subsidy(a + 1), (3 * COIN + COIN / 8) / 10);
        // Era 5 starts at chunk 1,050,000: a block is in the chunk of ⌈T / 600⌉, so the nine one-minute blocks before
        // tick 630,000,000 are in it already.
        let at = |t: u64| a + ((t - a as u64 * 600) / 60) as u32;
        let fifth = at(630_000_000);
        assert_eq!(s.tick(fifth), 630_000_000);
        assert_eq!(s.subsidy(fifth - 10), (3 * COIN + COIN / 8) / 10);
        assert_eq!(s.subsidy(fifth - 9), (COIN + COIN / 2 + COIN / 16) / 10);
        // The scaled subsidy ends sooner (the CHIP: 2124, not 2140): nothing from era 29.
        assert_eq!(s.subsidy(at(28 * 126_000_000)), ((50 * COIN) >> 28) / 10);
        assert!(s.subsidy(at(28 * 126_000_000)) > 0);
        assert_eq!(s.subsidy(at(29 * 126_000_000)), 0);
        // Coinbase maturity: 1,000 one-minute blocks; 100 before; mixed across the switch.
        assert!(s.coinbase_mature(a + 1, a + 1001) && !s.coinbase_mature(a + 1, a + 1000));
        assert!(s.coinbase_mature(a - 100, a) && !s.coinbase_mature(a - 99, a));
        assert!(s.coinbase_mature(a - 50, a + 500) && !s.coinbase_mature(a - 50, a + 499));
        // Height locks in 600-tick units: lock L is past once T > 600 L.
        assert!(!s.height_lock_past(a + 1, a + 10) && s.height_lock_past(a + 1, a + 11));
        assert!(s.height_sequence_mature(1, a + 1, a + 11) && !s.height_sequence_mature(1, a + 1, a + 10));
        assert!(!s.height_sequence_mature(1, a + 2, a + 1));
        // Min difficulty after two minutes; the 12-minute future limit.
        assert_eq!((s.min_difficulty_gap(a), s.min_difficulty_gap(a + 1)), (1200, 120));
        assert_eq!(s.max_time(a, None, 1000), 8200);
        assert_eq!(s.max_time(a + 1, None, 1000), 1720);
        assert_eq!(s.max_time(a + 1, Some(1500), 1000), 1720);
        assert_eq!(s.max_time(a + 1, Some(5000), 1000), 5001);
        assert_eq!(s.max_time(a + 1, Some(100_000), 1000), 8200);
    }
}
