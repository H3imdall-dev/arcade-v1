//! Absolute ASERT difficulty (aserti3-2d, the integer form Bitcoin Cash made), as WojakCore
//! 1.21.4.0 has it (pow.cpp CalculateASERT, GetNextWorkRequiredASERT). A block's target follows
//! from one anchor block, the last before the rule, and how far the chain is ahead of or behind
//! its schedule since:
//!
//!   target = anchor target * 2^((parent time - time of the anchor's parent
//!                                - spacing * (parent height - anchor height + 1)) / half life)
//!
//! Every step mirrors the C++: division toward zero, an arithmetic shift, 256-bit wrapping.

use crate::kotia_pos::wrapping_mul_u64;
use crate::pow::{bits_from_target, target_from_bits, U256};

/// A chain's ASERT rule ([`crate::params::ChainParams::asert`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asert {
    /// The first height under the rule (above 1); the block before it is the anchor.
    pub from: u32,
    /// Seconds between blocks.
    pub spacing: i64,
    /// Seconds behind schedule that double the target.
    pub half_life: i64,
}

/// What the rule needs of the anchor block on a header's own branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub bits: u32,
    /// The time of the block before the anchor.
    pub parent_time: u32,
}

impl Asert {
    pub fn anchor_height(&self) -> u32 {
        self.from - 1
    }

    /// The bits of the block at `height` (at least `from`), whose parent has time `parent_time`.
    pub fn next_bits(&self, pow_limit_bits: u32, anchor: Anchor, height: u32, parent_time: u32) -> u32 {
        let limit = target_from_bits(pow_limit_bits).expect("a valid powLimit");
        let reference = match target_from_bits(anchor.bits) {
            Some(t) if !t.is_zero() && t <= limit => t,
            _ => return pow_limit_bits,
        };
        let time_diff = parent_time as i64 - anchor.parent_time as i64;
        bits_from_target(self.target(reference, time_diff, height as i64 - self.from as i64, limit))
    }

    /// [`Self::next_bits`] under a tick schedule (CHIP-2025-03 GetNextASERTWorkRequired, [`crate::fastblocks`]): the
    /// schedule counted from the anchor's tick (its height × the spacing) to the parent's, and the target scaled by
    /// the spacing over the block's own interval. Off, it is [`Self::next_bits`].
    pub fn next_bits_ticks(&self, pow_limit_bits: u32, anchor: Anchor, height: u32, parent_time: u32, sched: &crate::fastblocks::Schedule) -> u32 {
        let limit = target_from_bits(pow_limit_bits).expect("a valid powLimit");
        let reference = match target_from_bits(anchor.bits) {
            Some(t) if !t.is_zero() && t <= limit => t,
            _ => return pow_limit_bits,
        };
        let time_diff = parent_time as i64 - anchor.parent_time as i64;
        // T(parent) - anchor tick, never below 0 here (the rule starts above the anchor).
        let tick_delta = sched.tick(height - 1) as i64 - self.anchor_height() as i64 * self.spacing;
        bits_from_target(self.target_ticks(reference, time_diff, tick_delta, sched.interval(height) as i64, limit))
    }

    /// CalculateASERT of asert_ticks.cpp: the exponent from `tick_delta` (the parent's tick less the anchor's) plus the
    /// anchor's own interval (the spacing), then the target times spacing / `next_ideal` (an exact divisor), powLimit
    /// where that passes it.
    pub(crate) fn target_ticks(&self, reference: U256, time_diff: i64, tick_delta: i64, next_ideal: i64, limit: U256) -> U256 {
        assert!(tick_delta >= 0 && next_ideal > 0 && self.spacing % next_ideal == 0, "ASERT: a non-conforming schedule");
        let exponent = (time_diff - (tick_delta + self.spacing)) * 65536 / self.half_life;
        let shifts = (exponent >> 16) - 16;
        let frac = exponent as u16 as u64;
        let factor = 65536 + ((195_766_423_245_049 * frac + 971_821_376 * frac * frac + 5_127 * frac * frac * frac + (1 << 47)) >> 48);
        let t = wrapping_mul_u64(reference, factor);
        let by = shifts.unsigned_abs().min(256) as u32;
        let mut t = if shifts <= 0 {
            t.shr(by)
        } else {
            let up = t.shl(by);
            if up.shr(by) == t { up } else { limit }
        };
        if next_ideal != self.spacing {
            let k = (self.spacing / next_ideal) as u64;
            t = if t > limit.div_u64(k) { limit } else { wrapping_mul_u64(t, k) };
        }
        if t.is_zero() { U256([1, 0, 0, 0]) } else { t.min(limit) }
    }

    /// CalculateASERT: `time_diff` from the anchor's parent to the block's parent, `height_diff`
    /// from the anchor to the block's parent.
    fn target(&self, reference: U256, time_diff: i64, height_diff: i64, limit: U256) -> U256 {
        let exponent = (time_diff - self.spacing * (height_diff + 1)) * 65536 / self.half_life;
        let shifts = (exponent >> 16) - 16;
        let frac = exponent as u16 as u64;
        // 2^x for 0 <= x < 1, times 65536. (The sum stays under 2^64.)
        let factor = 65536 + ((195_766_423_245_049 * frac + 971_821_376 * frac * frac + 5_127 * frac * frac * frac + (1 << 47)) >> 48);
        let t = wrapping_mul_u64(reference, factor);
        let by = shifts.unsigned_abs().min(256) as u32;
        let t = if shifts <= 0 {
            t.shr(by)
        } else {
            let up = t.shl(by);
            if up.shr(by) == t { up } else { limit }
        };
        if t.is_zero() { U256([1, 0, 0, 0]) } else { t.min(limit) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (powLimit bits, anchor bits, time difference, height difference, bits), made by WojakCore
    /// 1.21.4.0's own CalculateASERT (spacing 120, half life 10,800) compiled on its own.
    const VECTORS: &[(u32, u32, i64, i64, u32)] = &[
        (0x1d00ffff, 0x1d00ffff, 476910, 2757, 0x1d00ffff),
        (0x1d00ffff, 0x1d00ffff, 127261, 263, 0x1d00ffff),
        (0x1d00ffff, 0x1a008c2a, 329712, 3720, 0x1813e95f),
        (0x1d00ffff, 0x1a008c2a, 146229, 673, 0x1a244cfc),
        (0x1d00ffff, 0x1a099f9a, 120, 0, 0x1a099f9a),
        (0x1d00ffff, 0x1a099f9a, 119, 0, 0x1a099f73),
        (0x1d00ffff, 0x1a099f9a, 121, 0, 0x1a099fc0),
        (0x1d00ffff, 0x1a099f9a, 0, 0, 0x1a098cbf),
        (0x1d00ffff, 0x1a099f9a, -7200, 0, 0x1a060408),
        (0x1d00ffff, 0x1a099f9a, 7200, 0, 0x1a0f28b0),
        (0x1d00ffff, 0x1a099f9a, 10920, 0, 0x1a133f34),
        (0x1d00ffff, 0x1a099f9a, -10680, 0, 0x1a04cfcd),
        (0x1d00ffff, 0x1a099f9a, 10919, 0, 0x1a133edd),
        (0x1d00ffff, 0x1a099f9a, -10681, 0, 0x1a04cfb9),
        (0x1d00ffff, 0x1a099f9a, 4000000000, 1, 0x1d00ffff),
        (0x1d00ffff, 0x1a099f9a, -4000000000, 1, 0x01010000),
        (0x1d00ffff, 0x1a099f9a, 0, 1000000, 0x01010000),
        (0x1d00ffff, 0x1a099f9a, 120000120, 1000000, 0x1a099f9a),
        (0x1d00ffff, 0x1a099f9a, 3240000, 5, 0x1d00ffff),
        (0x1d00ffff, 0x1a099f9a, 172920, 0, 0x1c099f9a),
        (0x1d00ffff, 0x1a099f9a, 123610, 312, 0x1b0968ff),
        (0x1d00ffff, 0x1a099f9a, 144294, 184, 0x1b5f1c36),
        (0x1d00ffff, 0x1b0404cb, 710963, 4859, 0x1c39276a),
        (0x1d00ffff, 0x1b0404cb, 89652, 587, 0x1b0daf9a),
        (0x1d00ffff, 0x1c7fffff, 199565, 461, 0x1d00ffff),
        (0x1d00ffff, 0x1c7fffff, -20982, 1205, 0x1b00c9dc),
        (0x1d00ffff, 0x1900ffff, 69333, 619, 0x1900b8e9),
        (0x1d00ffff, 0x1900ffff, 211595, 1442, 0x190bc88c),
        (0x1d00ffff, 0x01010000, 681773, 4745, 0x02054100),
        (0x1d00ffff, 0x01010000, 125576, 2106, 0x01010000),
        (0x1d00ffff, 0x02123400, 232989, 875, 0x040104a7),
        (0x1d00ffff, 0x02123400, 426801, 2707, 0x033108c2),
        (0x1d00ffff, 0x03123456, 456934, 4760, 0x02030500),
        (0x1d00ffff, 0x03123456, 351154, 3294, 0x03011063),
        (0x1d00ffff, 0x04123456, 189083, 1214, 0x050124d4),
        (0x1d00ffff, 0x04123456, 361533, 1810, 0x0602e804),
        (0x207fffff, 0x207fffff, 120, 0, 0x1f00ff00),
        (0x207fffff, 0x207fffff, 119, 0, 0x1e7f0004),
        (0x207fffff, 0x207fffff, 121, 0, 0x1f00feff),
        (0x207fffff, 0x207fffff, 0, 0, 0x1e3f01f5),
        (0x207fffff, 0x207fffff, -7200, 0, 0x1e3f5ff8),
        (0x207fffff, 0x207fffff, 7200, 0, 0x1e7e6cbf),
        (0x207fffff, 0x207fffff, 10920, 0, 0x1f01fe00),
        (0x207fffff, 0x207fffff, -10680, 0, 0x1e7f8000),
        (0x207fffff, 0x207fffff, 10919, 0, 0x1e7e0009),
        (0x207fffff, 0x207fffff, -10681, 0, 0x1e3f8002),
        (0x207fffff, 0x207fffff, 4000000000, 1, 0x207fffff),
        (0x207fffff, 0x207fffff, -4000000000, 1, 0x01010000),
        (0x207fffff, 0x207fffff, 0, 1000000, 0x01010000),
        (0x207fffff, 0x207fffff, 120000120, 1000000, 0x1f00ff00),
        (0x207fffff, 0x207fffff, 3240000, 5, 0x207fffff),
        (0x207fffff, 0x207fffff, 172920, 0, 0x207fffff),
        (0x207fffff, 0x207fffff, 295025, 2234, 0x1f01fa68),
        (0x207fffff, 0x207fffff, 435226, 4157, 0x1e01fbb7),
        (0x207fffff, 0x20008000, 543742, 4300, 0x1f018400),
        (0x207fffff, 0x20008000, 229994, 1188, 0x2000bf80),
        (0x207fffff, 0x1f7fffff, 132573, 645, 0x1f1ecfdd),
        (0x207fffff, 0x1f7fffff, 310063, 2353, 0x1f03a1fa),
        (0x207fffff, 0x1d00ffff, 653981, 4719, 0x1e01142e),
        (0x207fffff, 0x1d00ffff, 376155, 2657, 0x1d274818),
        (0x207fffff, 0x1a099f9a, 317407, 3558, 0x19022942),
        (0x207fffff, 0x1a099f9a, 162196, 2416, 0x1900ac5c),
    ];

    #[test]
    fn the_target_is_the_core_s() {
        let rule = Asert { from: 271_000, spacing: 120, half_life: 10_800 };
        for &(limit, bits, dt, dh, want) in VECTORS {
            let got = bits_from_target(rule.target(target_from_bits(bits).unwrap(), dt, dh, target_from_bits(limit).unwrap()));
            assert_eq!(got, want, "limit {limit:08x} anchor {bits:08x} time {dt} height {dh}: {got:08x}, not {want:08x}");
        }
    }

    /// The tick form with no faster blocks is the old one, value for value (the vectors at Bitcoin Cash's spacing too).
    #[test]
    fn ticks_off_are_the_old_rule() {
        use crate::fastblocks::Schedule;
        for rule in [Asert { from: 271_000, spacing: 120, half_life: 10_800 }, Asert { from: 661_648, spacing: 600, half_life: 172_800 }] {
            for &(limit, bits, dt, dh, _) in VECTORS {
                let (r, l) = (target_from_bits(bits).unwrap(), target_from_bits(limit).unwrap());
                assert_eq!(rule.target_ticks(r, dt, dh * rule.spacing, rule.spacing, l), rule.target(r, dt, dh, l));
            }
            // Ticks are Bitcoin Cash's 600 seconds.
            if rule.spacing != 600 {
                continue;
            }
            let a = Anchor { bits: 0x1804dafe, parent_time: 1_605_447_844 };
            for (h, pt) in [(661_648u32, 1_605_448_400u32), (700_000, 1_628_000_000), (900_000, 1_740_000_000)] {
                assert_eq!(rule.next_bits_ticks(0x1d00ffff, a, h, pt, &Schedule::OFF), rule.next_bits(0x1d00ffff, a, h, pt));
            }
        }
    }

    /// On (CHIP-2025-03): one-minute blocks on schedule get ten times the anchor's target (a tenth of its difficulty).
    #[test]
    fn ticks_on_scale_the_target() {
        use crate::fastblocks::Schedule;
        let rule = Asert { from: 661_648, spacing: 600, half_life: 172_800 };
        let a = Anchor { bits: 0x1804dafe, parent_time: 1_605_447_844 };
        let last = 700_000u32;
        let s = Schedule { last_slow: Some(last) };
        // The parent's time on schedule: the anchor's parent + the anchor's own 600 + the ticks since.
        let on = |h: u32| (a.parent_time as u64 + 600 + s.tick(h - 1) - (rule.from as u64 - 1) * 600) as u32;
        assert_eq!(rule.next_bits_ticks(0x1d00ffff, a, last, on(last), &s), a.bits);
        let ten = wrapping_mul_u64(target_from_bits(a.bits).unwrap(), 10);
        for h in [last + 1, last + 2, last + 1000] {
            assert_eq!(rule.next_bits_ticks(0x1d00ffff, a, h, on(h), &s), bits_from_target(ten), "{h}");
        }
        // Easier than powLimit after the scaling: powLimit.
        let easy = Anchor { bits: 0x1d00ffff, ..a };
        assert_eq!(rule.next_bits_ticks(0x1d00ffff, easy, last + 5, on(last + 5), &s), 0x1d00ffff);
    }

    #[test]
    fn next_bits_counts_from_the_anchor() {
        let rule = Asert { from: 271_000, spacing: 120, half_life: 10_800 };
        let a = Anchor { bits: 0x1a099f9a, parent_time: 1_800_000_000 };
        let at = |height: u32, parent_time: u32| rule.next_bits(0x1d00ffff, a, height, parent_time);
        // On schedule the anchor's own target stays, however far on.
        assert_eq!(at(271_000, a.parent_time + 120), a.bits);
        assert_eq!(at(371_000, a.parent_time + 120 * 100_001), a.bits);
        // Half a life ahead or behind schedule: half or twice the target.
        let t = target_from_bits(a.bits).unwrap();
        assert_eq!(at(271_010, a.parent_time + 120 * 11 + 10_800), bits_from_target(t.shl(1)));
        assert_eq!(at(271_100, a.parent_time + 120 * 101 - 10_800), bits_from_target(t.shr(1)));
        // Bits that are no target, or easier than powLimit: powLimit, as the Core answers.
        for bits in [0u32, 0x1d80ffff, 0xff123456, 0x1e00ffff] {
            assert_eq!(rule.next_bits(0x1d00ffff, Anchor { bits, ..a }, 271_000, a.parent_time), 0x1d00ffff);
        }
    }
}
