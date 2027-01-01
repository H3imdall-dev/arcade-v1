//! ABLA, Bitcoin Cash's adaptive block size limit (CHIP-2023-04, on mainnet since May 2024): a port of Bitcoin Cash
//! Node 4d080a730's consensus/abla.{h,cpp} (MIT), step for step, with the same 128-bit fixed-point products.
//!
//! Each block from a chain's activation on has a [`State`]: its own size, the "control block size" ε and the
//! "elastic buffer" β. The limit of the block after it is ε + β of the state that block's size moves to.
//!
//! The state also keeps its block's target interval, as CHIP-2025-03 (faster blocks, [`crate::fastblocks`]) has it
//! (its reference implementation abla_ticks.cpp): the size a block responds with is read per 600 seconds, the rates
//! are scaled by the interval, and the limit is ε + β times the next block's interval over 600. At 600 seconds every
//! one of those steps is the identity (x·600/600, x·600/(g·600) = x/g), so on every network today this is Bitcoin
//! Cash Node's ABLA exactly; its 40 test vector files (testdata/bchn/abla_test_vectors) pass through it.

use crate::fastblocks::{self, Schedule};

/// 2^7: the fixed point of ζ (1.5 is kept as 192).
pub const B7: u64 = 1 << 7;
pub const MIN_ZETA_XB7: u64 = 129;
pub const MAX_ZETA_XB7: u64 = 256;
pub const MIN_GAMMA_RECIPROCAL: u64 = 9484;
pub const MAX_GAMMA_RECIPROCAL: u64 = 151_744;
pub const MIN_DELTA: u64 = 0;
pub const MAX_DELTA: u64 = 32;
pub const MIN_THETA_RECIPROCAL: u64 = 9484;
pub const MAX_THETA_RECIPROCAL: u64 = 151_744;
/// MAX_CONSENSUS_BLOCK_SIZE (consensus.h): the limit is capped at 2 GB (unless `disable_2gb_cap`).
pub const MAX_CONSENSUS_BLOCK_SIZE: u64 = 2_000_000_000;
/// DEFAULT_CONSENSUS_BLOCK_SIZE: 32 MB, mainnet's floor.
pub const DEFAULT_CONSENSUS_BLOCK_SIZE: u64 = 32_000_000;
/// The base block interval the rates and sizes are counted in (seconds).
pub const BASE_INTERVAL: u64 = 600;
/// The serialized size of an empty transaction (MIN_TRANSACTION_SIZE): a block of n transactions is refused at once
/// when n of these would not fit (CheckBlockSize).
pub const MIN_TRANSACTION_SIZE: u64 = 10;

/// x * y / z with a 128-bit product (abla.cpp muldiv). z is never 0 and the result fits 64 bits for a valid
/// configuration and state, as there.
fn muldiv(x: u64, y: u64, z: u64) -> u64 {
    assert!(z != 0, "ABLA muldiv by zero");
    let r = (x as u128 * y as u128) / z as u128;
    assert!(r <= u64::MAX as u128, "ABLA muldiv overflow");
    r as u64
}

/// abla::Config.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Initial control block size, also its floor.
    pub epsilon0: u64,
    /// Initial elastic buffer size, also its floor.
    pub beta0: u64,
    /// 1/γ: the control function's forget factor.
    pub gamma_reciprocal: u64,
    /// ζ·2^7: the control function's asymmetry factor.
    pub zeta_xb7: u64,
    /// 1/θ: the elastic buffer's decay rate.
    pub theta_reciprocal: u64,
    /// δ: the elastic buffer's gear factor.
    pub delta: u64,
    pub epsilon_max: u64,
    pub beta_max: u64,
}

impl Config {
    /// SetMax: ε and β maxima such that no step can overflow 64 bits.
    pub fn set_max(&mut self) {
        let max_safe = u64::MAX / self.zeta_xb7 * B7;
        let num = self.delta * ((self.zeta_xb7 - B7) * self.theta_reciprocal / self.gamma_reciprocal);
        let den = (self.zeta_xb7 - B7) * self.theta_reciprocal / self.gamma_reciprocal + B7;
        self.epsilon_max = max_safe / (num + den) * den;
        self.beta_max = max_safe - self.epsilon_max;
    }

    /// IsValid: the reason when not.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.epsilon0 > self.epsilon_max {
            return Err("Error, initial control block size limit sanity check failed (epsilonMax)");
        }
        if self.beta0 > self.beta_max {
            return Err("Error, initial elastic buffer size sanity check failed (betaMax)");
        }
        if !(MIN_ZETA_XB7..=MAX_ZETA_XB7).contains(&self.zeta_xb7) {
            return Err("Error, zeta sanity check failed");
        }
        if !(MIN_GAMMA_RECIPROCAL..=MAX_GAMMA_RECIPROCAL).contains(&self.gamma_reciprocal) {
            return Err("Error, gammaReciprocal sanity check failed");
        }
        if self.delta.wrapping_add(1) <= MIN_DELTA || self.delta > MAX_DELTA {
            return Err("Error, delta sanity check failed");
        }
        if !(MIN_THETA_RECIPROCAL..=MAX_THETA_RECIPROCAL).contains(&self.theta_reciprocal) {
            return Err("Error, thetaReciprocal sanity check failed");
        }
        if self.epsilon0 < muldiv(self.gamma_reciprocal, B7, self.zeta_xb7 - B7) {
            return Err("Error, epsilon0 sanity check failed. Too low relative to gamma and zeta.");
        }
        Ok(())
    }

    pub fn is_valid(&self) -> bool {
        self.check().is_ok()
    }

    /// IsFixedSize: the algorithm never moves (testnet3 and testnet4).
    pub fn is_fixed_size(&self) -> bool {
        self.epsilon0 == self.epsilon_max && self.beta0 == self.beta_max
    }

    /// MakeDefault: the ABLA spec's configuration for a floor of `default_size` (ε0 = β0 = half of it), its maxima
    /// set so nothing overflows, or pinned to the floor (`fixed`).
    pub fn make_default(default_size: u64, fixed: bool) -> Config {
        let mut c = Config {
            epsilon0: default_size / 2,
            beta0: default_size / 2,
            gamma_reciprocal: 37_938,
            zeta_xb7: 192,
            theta_reciprocal: 37_938,
            delta: 10,
            epsilon_max: 0,
            beta_max: 0,
        };
        if fixed {
            c.epsilon_max = c.epsilon0;
            c.beta_max = c.beta0;
        } else {
            c.set_max();
        }
        c
    }
}

/// abla::State of one block: its size, ε and β, and (CHIP-2025-03) its target interval in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub block_size: u64,
    pub control: u64,
    pub elastic: u64,
    pub interval: u64,
}

impl State {
    /// The state of the first block (State(config, blkSize)): ε0 and β0.
    pub fn first(config: &Config, block_size: u64, interval: u64) -> State {
        State { block_size, control: config.epsilon0, elastic: config.beta0, interval }
    }

    /// State::FromTuple, at 600 seconds.
    pub fn from_tuple(block_size: u64, control: u64, elastic: u64) -> State {
        State { block_size, control, elastic, interval: BASE_INTERVAL }
    }

    /// GetBlockSizeLimit: (ε + β) for this block, scaled to its interval, capped at 2 GB unless `disable_2gb_cap`.
    pub fn limit(&self, disable_2gb_cap: bool) -> u64 {
        let l = muldiv(self.control + self.elastic, self.interval, BASE_INTERVAL);
        if disable_2gb_cap { l } else { l.min(MAX_CONSENSUS_BLOCK_SIZE) }
    }

    /// GetNextBlockSizeLimit: the limit of the next block, of interval `next_interval`.
    pub fn next_limit(&self, config: &Config, next_interval: u64, disable_2gb_cap: bool) -> u64 {
        self.next(config, 0, next_interval).limit(disable_2gb_cap)
    }

    /// NextBlockState: the state of the next block, of `next_size` bytes and interval `next_interval`.
    pub fn next(&self, config: &Config, next_size: u64, next_interval: u64) -> State {
        assert!(self.interval >= 1 && self.interval <= BASE_INTERVAL && next_interval >= 1 && next_interval <= BASE_INTERVAL);
        let mut ret = State { block_size: next_size, control: 0, elastic: 0, interval: next_interval };
        // This block's size, clamped to its own limit (uncapped), read per 600 seconds.
        let scaled_limit = muldiv(self.control + self.elastic, self.interval, BASE_INTERVAL);
        let clamped = self.block_size.min(scaled_limit);
        // zeta * x_{n-1}
        let amplified = muldiv(config.zeta_xb7, muldiv(clamped, BASE_INTERVAL, self.interval), B7);
        // Control function.
        if amplified > self.control {
            let bytes_to_add = amplified - self.control;
            let amplified_limit = muldiv(config.zeta_xb7, self.control + self.elastic, B7);
            let bytes_max = amplified_limit - self.control;
            let scaling_offset = muldiv(muldiv(config.zeta_xb7, self.elastic, B7), bytes_to_add, bytes_max);
            ret.control = self.control + muldiv(bytes_to_add - scaling_offset, self.interval, config.gamma_reciprocal * BASE_INTERVAL);
        } else {
            let bytes_to_remove = self.control - amplified;
            ret.control = self.control - muldiv(bytes_to_remove, self.interval, config.gamma_reciprocal * BASE_INTERVAL);
            ret.control = ret.control.max(config.epsilon0);
        }
        // Elastic buffer function.
        let decay = muldiv(self.elastic, self.interval, config.theta_reciprocal * BASE_INTERVAL);
        ret.elastic = if amplified > self.control {
            self.elastic - decay + (ret.control - self.control) * config.delta
        } else {
            self.elastic - decay
        };
        ret.elastic = ret.elastic.max(config.beta0);
        ret.control = ret.control.min(config.epsilon_max);
        ret.elastic = ret.elastic.min(config.beta_max);
        assert!(ret.is_valid(config), "ABLA produced an invalid state");
        ret
    }

    /// CalcLookaheadBlockSizeLimit: an upper bound on the limit `count` blocks on, every one full, at 600 seconds
    /// (the closed form of Bitcoin Cash Node master, exact for `count` <= 1). Only for sizing what may come, never
    /// a consensus limit.
    pub fn lookahead_limit(&self, config: &Config, count: u64, disable_2gb_cap: bool) -> u64 {
        if count == 0 {
            return self.limit(disable_2gb_cap);
        }
        let cap = |l: u64| if disable_2gb_cap { l } else { l.min(MAX_CONSENSUS_BLOCK_SIZE) };
        if config.is_fixed_size() {
            return cap(self.control + self.elastic);
        }
        let s = self.next(config, self.next_limit(config, BASE_INTERVAL, disable_2gb_cap), BASE_INTERVAL);
        let eps = s.control;
        cap(bound_after_full_blocks(config, BASE_INTERVAL, eps + s.elastic, eps, count - 1))
    }

    /// IsValid relative to `config`: the reason when not.
    pub fn check(&self, config: &Config) -> Result<(), &'static str> {
        if self.control < config.epsilon0 || self.control > config.epsilon_max {
            return Err("Error, invalid controlBlockSize state. Can't be below initialization value nor above epsilonMax.");
        }
        if self.elastic < config.beta0 || self.elastic > config.beta_max {
            return Err("Error, invalid elasticBufferSize state. Can't be below initialization value nor above betaMax.");
        }
        if self.interval == 0 || self.interval > BASE_INTERVAL {
            return Err("Error, invalid block interval.");
        }
        Ok(())
    }

    pub fn is_valid(&self, config: &Config) -> bool {
        self.check(config).is_ok()
    }

    /// 32 bytes: size, ε, β and interval, each u64 little-endian.
    pub fn encode(&self) -> [u8; 32] {
        let mut o = [0u8; 32];
        for (i, v) in [self.block_size, self.control, self.elastic, self.interval].into_iter().enumerate() {
            o[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        o
    }

    pub fn decode(v: &[u8]) -> Option<State> {
        let f = |i: usize| v.get(i * 8..i * 8 + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
        Some(State { block_size: f(0)?, control: f(1)?, elastic: f(2)?, interval: f(3)? })
    }
}

/// BoundSumAfterFullBlocks (abla.cpp): a closed-form bound on ε + β after `k` more full blocks of interval `tau`.
fn bound_after_full_blocks(config: &Config, tau: u64, s0: u64, eps0: u64, k: u64) -> u64 {
    if k == 0 {
        return s0;
    }
    let g = tau * (config.zeta_xb7 - B7);
    let d = BASE_INTERVAL * B7 * config.gamma_reciprocal;
    let sat = config.epsilon_max as u128 + config.beta_max as u128;
    if k >= d / g {
        return sat as u64;
    }
    let kg = k * g;
    let inc = (1 + config.delta) as u128 * eps0 as u128 * kg as u128 / (d - kg) as u128 + k as u128 * (1 + config.delta) as u128;
    (s0 as u128 + inc).min(sat) as u64
}

/// A Bitcoin Cash network's ABLA: from which block, its floor and configuration, and the block intervals of its
/// schedule ([`crate::fastblocks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainAbla {
    /// The first block with a state: Bitcoin Cash Node's upgrade10Height (its MaintainAblaState gives a block a state
    /// once `IsUpgrade10Enabled(pindex)`, i.e. its height is at least that). The limit follows ABLA from the block
    /// after it.
    pub from: u32,
    /// nDefaultConsensusBlockSize: the limit before, and ABLA's floor.
    pub default_size: u64,
    pub config: Config,
    pub schedule: Schedule,
}

impl ChainAbla {
    /// The interval of the block at `height` (600 seconds until the network's faster blocks are on).
    pub fn interval(&self, height: u32) -> u64 {
        self.schedule.interval(height)
    }

    /// Whether the block at `height` needs its parent's state for its limit.
    pub fn needs_parent(&self, height: u32) -> bool {
        height > self.from
    }

    /// The most bytes the block at `height` may have, given its parent's state (GetNextBlockSizeLimit). None when the
    /// parent's state is needed and missing. Bitcoin Cash Node takes the larger of the floor and ABLA's limit; ABLA's
    /// is never under its floor (ε ≥ ε0, β ≥ β0), and under faster blocks the floor shrinks with the interval as ABLA's
    /// limit does (CHIP-2025-03: 3.2 MB at 60 seconds), so this is ABLA's limit alone.
    pub fn limit(&self, height: u32, parent: Option<&State>) -> Option<u64> {
        if !self.needs_parent(height) {
            return Some(self.default_size);
        }
        parent.map(|p| p.next_limit(&self.config, self.interval(height), false))
    }

    /// The state of the block at `height` of `size` bytes, from its parent's (MaintainAblaState): None below `from`,
    /// and above it when the parent's is missing.
    pub fn state(&self, height: u32, parent: Option<&State>, size: u64) -> Option<State> {
        match height.cmp(&self.from) {
            std::cmp::Ordering::Less => None,
            std::cmp::Ordering::Equal => Some(State::first(&self.config, size, self.interval(height))),
            std::cmp::Ordering::Greater => parent.map(|p| p.next(&self.config, size, self.interval(height))),
        }
    }

    /// CheckBlockSize: a block of `tx_count` transactions and `size` bytes against `limit`.
    pub fn check_size(tx_count: u64, size: u64, limit: u64) -> Result<(), String> {
        if tx_count.saturating_mul(MIN_TRANSACTION_SIZE) > limit || size > limit {
            return Err(format!("block is {size} bytes, over {limit} (bad-blk-length)"));
        }
        Ok(())
    }
}

/// The ABLA of a Bitcoin Cash network, by its key (Bitcoin Cash Node chainparams.cpp): mainnet from upgrade10Height
/// 845,890 over a 32 MB floor; testnet4 fixed at 2 MB (its upgrade10Height 200,740); chipnet growing over 2 MB from
/// 174,519.
pub fn for_key(key: &str) -> Option<ChainAbla> {
    let (from, default_size, fixed) = match key {
        "bch" => (845_890, DEFAULT_CONSENSUS_BLOCK_SIZE, false),
        "bchtest" => (200_740, 2_000_000, true),
        "bchchip" => (174_519, 2_000_000, false),
        _ => return None,
    };
    Some(ChainAbla { from, default_size, config: Config::make_default(default_size, fixed), schedule: fastblocks::schedule(key) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn num(v: &Value) -> u64 {
        match v {
            Value::String(s) => s.parse().unwrap(),
            Value::Number(n) => n.as_u64().unwrap(),
            _ => panic!("not a number: {v}"),
        }
    }

    /// The iterated lookahead (abla_basic_tests IteratedLookahead): `count` full blocks.
    fn iterated(config: &Config, start: &State, count: u64, disable: bool) -> u64 {
        let mut s = *start;
        for _ in 0..count {
            let m = s.next_limit(config, BASE_INTERVAL, disable);
            s = s.next(config, m, BASE_INTERVAL);
        }
        s.limit(disable)
    }

    /// abla_test_vectors.cpp over all of Bitcoin Cash Node's vector files.
    #[test]
    fn bitcoin_cash_node_s_vectors() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/bchn/abla_test_vectors");
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        let (mut steps, mut lookaheads) = (0, 0);
        for f in &files {
            let t: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
            let name = f.file_name().unwrap().to_string_lossy().into_owned();
            let c = &t["ABLAConfig"];
            let mut config = Config {
                epsilon0: num(&c["epsilon0"]),
                beta0: num(&c["beta0"]),
                zeta_xb7: num(&c["zeta"]),
                gamma_reciprocal: num(&c["gammaReciprocal"]),
                delta: num(&c["delta"]),
                theta_reciprocal: num(&c["thetaReciprocal"]),
                ..Default::default()
            };
            config.set_max();
            assert!(config.is_valid(), "{name}");
            let n0 = num(&c["n0"]);
            let disable = c["options"].as_str().is_some_and(|o| o.contains("-disable2GBLimit"));
            let init = &t["ABLAStateInitial"];
            let mut tn = num(&init["n"]);
            let (mut te, mut tb) = (num(&init["epsilon"]), num(&init["beta"]));
            let mut state = State::from_tuple(0, te, tb);
            assert!(state.is_valid(&config), "{name}");
            let initial_limit = num(&t["blocksizeLimitInitial"]);
            let tv = t["testVector"].as_array().unwrap();
            if tv.len() == 1 && tv[0].get("lookahead").is_some() {
                let o = &tv[0];
                let la = num(&o["lookahead"]);
                assert_eq!(initial_limit, te + tb);
                assert_eq!(state.limit(disable), initial_limit, "{name}");
                let fin = &o["ABLAStateForLookaheadBlock"];
                let final_limit = num(&o["blocksizeLimitForLookaheadBlock"]);
                assert_eq!(final_limit, num(&fin["epsilon"]) + num(&fin["beta"]));
                assert_eq!(tn + la, num(&fin["n"]));
                tn = tn.max(n0);
                if tn < num(&fin["n"]) {
                    state = State::from_tuple(initial_limit, te, tb);
                    let count = num(&fin["n"]) - tn;
                    let got = state.lookahead_limit(&config, count, disable);
                    // The closed form is the iterated value for one block, else at most 10% above it.
                    if count <= 1 {
                        assert_eq!(got, final_limit, "{name}");
                    } else {
                        assert!(got >= final_limit && got - final_limit <= final_limit / 10, "{name}: {got} vs {final_limit}");
                    }
                    assert_eq!(iterated(&config, &state, count, disable), final_limit, "{name}");
                    lookaheads += 1;
                }
                continue;
            }
            let mut n = tn;
            let mut limit = initial_limit;
            let check = |state: &mut State, n: u64, size: u64, te: u64, tb: u64, limit: u64, next: Option<u64>| {
                *state = State { block_size: size, ..*state };
                assert_eq!(limit, state.limit(disable), "{name} at {n}");
                assert_eq!((state.control, state.elastic), (te, tb), "{name} at {n}");
                if n >= n0 {
                    if let Some(next) = next {
                        assert_eq!(state.next_limit(&config, BASE_INTERVAL, disable), next, "{name} at {n}");
                    }
                    *state = state.next(&config, size, BASE_INTERVAL);
                } else if let Some(next) = next {
                    assert_eq!(initial_limit, next, "{name} at {n}");
                }
                assert!(state.is_valid(&config));
            };
            let mut size = 0;
            for o in tv {
                size = num(&o["blocksize"]);
                let next = num(&o["blocksizeLimitForNextBlock"]);
                let ns = &o["ABLAStateForNextBlock"];
                assert_eq!(n, tn);
                check(&mut state, n, size, te, tb, limit, Some(next));
                (tn, te, tb) = (num(&ns["n"]), num(&ns["epsilon"]), num(&ns["beta"]));
                limit = next;
                n += 1;
                steps += 1;
            }
            check(&mut state, n, size, te, tb, limit, None);
        }
        assert_eq!(files.len(), 40);
        assert!(steps > 3000 && lookaheads == 4, "{steps} steps, {lookaheads} lookaheads");
    }

    #[test]
    fn config_checks() {
        let c = Config::make_default(DEFAULT_CONSENSUS_BLOCK_SIZE, false);
        assert!(c.is_valid());
        assert_eq!((c.epsilon_max, c.beta_max), (2_837_960_626_724_546_304, 9_459_868_755_748_488_064));
        assert!(!Config::default().is_valid());
        let bad = |f: &dyn Fn(&mut Config), word: &str| {
            let mut b = c;
            f(&mut b);
            let e = b.check().unwrap_err();
            assert!(e.contains(word), "{e} lacks {word}");
        };
        bad(&|b| b.epsilon0 = c.epsilon_max + 1, "epsilonMax");
        bad(&|b| b.epsilon_max = c.epsilon0 - 1, "epsilonMax");
        bad(&|b| b.beta0 = c.beta_max + 1, "betaMax");
        bad(&|b| b.beta_max = c.beta0 - 1, "betaMax");
        bad(&|b| b.zeta_xb7 = MIN_ZETA_XB7 - 1, "zeta");
        bad(&|b| b.zeta_xb7 = MAX_ZETA_XB7 + 1, "zeta");
        bad(&|b| b.gamma_reciprocal = MIN_GAMMA_RECIPROCAL - 1, "gammaReciprocal");
        bad(&|b| b.gamma_reciprocal = MAX_GAMMA_RECIPROCAL + 1, "gammaReciprocal");
        bad(&|b| b.delta = MIN_DELTA.wrapping_sub(1), "delta");
        bad(&|b| b.delta = MAX_DELTA + 1, "delta");
        bad(&|b| b.theta_reciprocal = MIN_THETA_RECIPROCAL - 1, "thetaReciprocal");
        bad(&|b| b.theta_reciprocal = MAX_THETA_RECIPROCAL + 1, "thetaReciprocal");
        let mut b = c;
        b.epsilon0 = c.gamma_reciprocal * B7 / (c.zeta_xb7 - B7);
        assert!(b.is_valid());
        b.epsilon0 -= 1;
        assert!(b.check().unwrap_err().contains("epsilon0 sanity check"));
        let mut m = c;
        (m.epsilon_max, m.beta_max) = (0, 0);
        assert!(!m.is_valid());
        m.set_max();
        assert!(m.is_valid() && m.epsilon_max > u32::MAX as u64 && m.beta_max > u32::MAX as u64);
    }

    #[test]
    fn state_limits_and_checks() {
        let c = Config::make_default(DEFAULT_CONSENSUS_BLOCK_SIZE, false);
        let s = State::first(&c, 12_345, BASE_INTERVAL);
        assert!(s.is_valid(&c));
        assert_eq!((s.block_size, s.control, s.elastic), (12_345, 16_000_000, 16_000_000));
        assert_eq!(s.limit(false), 32_000_000);
        let (huge_c, huge_e) = (c.epsilon_max / 3, c.beta_max / 3);
        let big = State::from_tuple(6789, huge_c, huge_e);
        assert!(big.is_valid(&c));
        assert_eq!(big.limit(false), MAX_CONSENSUS_BLOCK_SIZE);
        assert_eq!(big.limit(true), huge_c + huge_e);
        assert!(!State::from_tuple(0, 0, 0).is_valid(&c));
        assert!(State::from_tuple(80, c.epsilon0 - 1, c.beta0).check(&c).unwrap_err().contains("controlBlockSize"));
        assert!(State::from_tuple(80, c.epsilon_max + 1, c.beta0).check(&c).unwrap_err().contains("controlBlockSize"));
        assert!(State::from_tuple(80, c.epsilon0, c.beta0 - 1).check(&c).unwrap_err().contains("elasticBufferSize"));
        assert!(State::from_tuple(80, c.epsilon0, c.beta_max + 1).check(&c).unwrap_err().contains("elasticBufferSize"));
        // A block over its own limit counts as at it (state_algo_blocksize_exceeds_max_block_size).
        for disable in [false, true] {
            let over = State::from_tuple(big.limit(disable) + 1_000_000_000, huge_c, huge_e);
            let at = State::from_tuple(big.limit(disable), huge_c, huge_e);
            assert_eq!(over.next(&c, 123, 600) == at.next(&c, 123, 600), disable);
            assert_eq!(over.next_limit(&c, 600, disable), at.next_limit(&c, 600, disable));
            for over_limit in [(huge_c + huge_e) * 2, u64::MAX] {
                let (mut a, mut b) = (State::from_tuple(over_limit, huge_c, huge_e), State::from_tuple(over_limit, huge_c, huge_e));
                for _ in 0..2048 {
                    a = a.next(&c, over_limit, 600);
                    let m = b.next_limit(&c, 600, true);
                    b = b.next(&c, m, 600);
                }
                assert_eq!(a.limit(disable), b.limit(disable));
            }
        }
        // Round trip.
        let s = State { block_size: u64::MAX, control: 5, elastic: 7, interval: 60 };
        assert_eq!(State::decode(&s.encode()), Some(s));
        assert_eq!(State::decode(&[0; 31]), None);
    }

    /// feature_fixedsize and the CHIP-2025-03 lookahead rows of abla_basic_tests.
    #[test]
    fn fixed_size_and_lookahead() {
        let normal = Config::make_default(DEFAULT_CONSENSUS_BLOCK_SIZE, false);
        let fixed = Config::make_default(DEFAULT_CONSENSUS_BLOCK_SIZE, true);
        assert!(normal.is_valid() && fixed.is_valid() && fixed.is_fixed_size() && !normal.is_fixed_size());
        let (sn, sf) = (State::first(&normal, 0, 600), State::first(&fixed, 0, 600));
        assert_eq!((sn.limit(false), sf.limit(false)), (32_000_000, 32_000_000));
        assert!(sn.lookahead_limit(&normal, 2048, false) > 32_000_000);
        assert_eq!(sf.lookahead_limit(&fixed, 2048, false), 32_000_000);
        // A fixed configuration never moves, whatever the blocks.
        let mut s = sf;
        for size in [32_000_000, 0, u64::MAX, 5] {
            s = s.next(&fixed, size, 600);
            assert_eq!(s.limit(false), 32_000_000);
        }
        let rows: &[(u64, u64, u64, u64, u64, u64)] = &[
            (32_000_000, 16_000_000, 16_000_000, 1, 32_001_889, 32_001_889),
            (32_000_000, 16_000_000, 16_000_000, 2, 32_004_219, 32_003_778),
            (32_000_000, 16_000_000, 16_000_000, 12, 32_027_529, 32_022_662),
            (0, 16_000_000, 16_000_000, 1, 32_000_000, 32_000_000),
            (12_297_829_382_473_034_368, 2_837_960_626_724_546_304, 9_459_868_755_748_488_064, 144, 12_297_829_382_473_034_368, 12_297_829_382_473_034_368),
            (12_297_829_382_473_034_368, 2_837_960_626_724_546_304, 9_459_868_755_748_488_064, 75_877, 12_297_829_382_473_034_368, 12_297_829_382_473_034_368),
            (123_456, 16_000_000, 16_000_000, 2048, 36_902_333, 35_847_033),
            (12_345_600, 16_000_000, 16_000_000, 2048, 36_902_354, 35_847_060),
            (32_000_000, 16_000_000, 16_000_000, 2048, 36_904_286, 35_848_898),
        ];
        for &(size, e, b, count, closed, exact) in rows {
            let s = State::from_tuple(size, e, b);
            assert_eq!(s.lookahead_limit(&normal, count, true), closed, "{size} {count}");
            if count < 10_000 {
                assert_eq!(iterated(&normal, &s, count, true), exact, "{size} {count}");
            }
        }
    }

    /// The per-network settings, as Bitcoin Cash Node's chainparams assert them.
    #[test]
    fn networks() {
        let m = for_key("bch").unwrap();
        let t = for_key("bchtest").unwrap();
        let c = for_key("bchchip").unwrap();
        assert!(for_key("btc").is_none());
        for n in [&m, &t, &c] {
            assert!(n.config.is_valid());
            assert_eq!(State::first(&n.config, 0, 600).limit(false), n.default_size);
            assert_eq!(n.limit(n.from, None), Some(n.default_size));
            assert_eq!(n.limit(n.from + 1, None), None);
        }
        assert!(!m.config.is_fixed_size() && t.config.is_fixed_size() && !c.config.is_fixed_size());
        assert_eq!((m.from, t.from, c.from), (845_890, 200_740, 174_519));
        // A run of full blocks lifts mainnet and chipnet, never testnet4.
        for n in [&m, &t, &c] {
            let mut s = n.state(n.from, None, n.default_size).unwrap();
            for h in n.from + 1..n.from + 1000 {
                let l = n.limit(h, Some(&s)).unwrap();
                assert!(l >= n.default_size);
                s = n.state(h, Some(&s), l).unwrap();
            }
            let l = n.limit(n.from + 1000, Some(&s)).unwrap();
            assert_eq!(l > n.default_size, !n.config.is_fixed_size(), "{l}");
            // The larger-of-floor rule Bitcoin Cash Node keeps changes nothing.
            assert_eq!(l, l.max(n.default_size));
        }
        assert_eq!(m.state(m.from - 1, None, 5), None);
        assert_eq!(ChainAbla::check_size(3, 32_000_000, 32_000_000), Ok(()));
        assert!(ChainAbla::check_size(3, 32_000_001, 32_000_000).is_err());
        assert!(ChainAbla::check_size(3_200_001, 100, 32_000_000).is_err());
    }

    /// Under faster blocks (CHIP-2025-03): at 60 seconds the limit is a tenth (3.2 MB on mainnet, 200 kB on the 2 MB
    /// networks); the state carries over at the switch; per unit of time the same bytes move the state the same way.
    #[test]
    fn faster_blocks_scale_the_limit() {
        let mut m = for_key("bch").unwrap();
        assert_eq!(m.schedule, Schedule::OFF);
        m.schedule = Schedule { last_slow: Some(m.from + 10) };
        let mut s = m.state(m.from, None, 1000).unwrap();
        for h in m.from + 1..=m.from + 10 {
            assert_eq!(m.limit(h, Some(&s)), Some(32_000_000));
            s = m.state(h, Some(&s), 1000).unwrap();
        }
        let (e, b) = (s.control, s.elastic);
        assert_eq!(m.limit(m.from + 11, Some(&s)), Some(3_200_000));
        let s2 = m.state(m.from + 11, Some(&s), 1000).unwrap();
        assert_eq!((s2.control, s2.elastic, s2.interval), (e, b, 60));
        for key in ["bchtest", "bchchip"] {
            let mut n = for_key(key).unwrap();
            n.schedule = Schedule { last_slow: Some(n.from) };
            let s = n.state(n.from, None, 0).unwrap();
            assert_eq!(n.limit(n.from + 1, Some(&s)), Some(200_000), "{key}");
        }
        // Ten full 60-second blocks move ε about as one full 600-second block does.
        let c = m.config;
        let one = State::from_tuple(32_000_000, 16_000_000, 16_000_000).next(&c, 0, 600);
        let mut ten = State { block_size: 3_200_000, control: 16_000_000, elastic: 16_000_000, interval: 60 };
        for _ in 0..10 {
            ten = ten.next(&c, 3_200_000, 60);
        }
        assert!(one.control.abs_diff(ten.control) <= 10, "{} vs {}", one.control, ten.control);
        assert!(one.control > 16_000_000);
    }
}
