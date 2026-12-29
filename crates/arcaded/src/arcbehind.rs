//! Left behind (docs/ARCADECHAIN.md §14.21): the ARCADE chain has gone on under a rules version this arcade's version
//! doesn't have at that height. It can take none of those blocks, and the ones it writes and takes instead are a branch
//! of its own. While that is so the copy here isn't caught up: it isn't lent, and nothing on it counts as paid
//! (`arcade_chaindb::ChainDb::hold_money`); the operator is told in words.
//!
//! What says so are the blocks themselves, never a peer's word alone. A block counts when it follows on one this arcade
//! has, says a newer version than the schedule here gives its height, isn't dated ahead of the clock, and is signed by
//! a writer with draw weight here. Once such writers hold more than half of all the draw weight, each as it stands now,
//! the network has gone on without it. An arcade that hasn't got such blocks (few links, or still catching up) goes on
//! as before. Left behind holds over a restart, as the others' weight on the branch here goes with their audits; an
//! update that changes the rules there ends it (the blocks written here meanwhile are then refused at the start), and
//! so do those writers coming back to this branch. One that came back counts again only for blocks made after an hour
//! away from here: until then it is on both.
//!
//! The word to update comes before that height (crate::arcsvc `update_needed`). The writer goes on as before: the branch
//! here may be the one the others come back to.

use arcade_arc::block::{Header, Key};
use arcade_arc::params::Net;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// Whether `h` says a newer rules version than this arcade's schedule gives its height.
pub fn newer(net: &Net, h: &Header) -> bool {
    h.height > 0 && h.version > net.rules_at(h.height)
}

/// How long (by the blocks' times, in seconds) a writer that came back must have been away for its blocks under newer
/// rules to count again.
const AWAY_SECS: u64 = 3_600;

/// A writer that went on under newer rules.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Gone {
    /// The time of its newest block there.
    time: u64,
    /// Its draw weight here: as it stands, and from the moment the arcade was left behind as it was then.
    weight: u64,
    /// Its lowest block there, and the version that one says.
    height: u64,
    version: u32,
}

/// Who went on under newer rules, and whether that is the network.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Behind {
    left: bool,
    writers: BTreeMap<Key, Gone>,
    /// All the draw weight here (as it was when the arcade was left behind).
    total: u64,
    /// The version the schedule here gave the lowest of those blocks when the arcade was left behind.
    had: u32,
    /// Writers that came back: the time of their newest block here.
    back: BTreeMap<Key, u64>,
}

impl Behind {
    pub fn left(&self) -> bool {
        self.left
    }

    /// The writers [`Behind::saw`] needs the weight of, besides the block's own.
    pub fn writers(&self) -> Vec<Key> {
        self.writers.keys().copied().collect()
    }

    /// A block under newer rules, checked by the caller ([`newer`], its signature, its time, the block before it).
    /// `weights` has the draw weight here of its writer and of [`Behind::writers`], as of now; `total` is everybody's.
    pub fn saw(&mut self, net: &Net, h: &Header, weights: &BTreeMap<Key, u64>, total: u64) {
        if self.back.get(&h.writer).is_some_and(|t| h.time <= t.saturating_add(AWAY_SECS)) {
            return;
        }
        if self.left {
            // Who and how much stays as it was: weight on the branch here goes with its audits.
            if let Some(w) = self.writers.get_mut(&h.writer) {
                w.time = w.time.max(h.time);
            }
            return;
        }
        let w = self.writers.entry(h.writer).or_insert(Gone { time: h.time, weight: 0, height: h.height, version: h.version });
        w.time = w.time.max(h.time);
        if h.height < w.height {
            (w.height, w.version) = (h.height, h.version);
        }
        // All of them as they stand now: weight that moved from one key to another counts once.
        for (k, w) in &mut self.writers {
            w.weight = weights.get(k).copied().unwrap_or(w.weight);
        }
        self.writers.retain(|_, w| w.weight > 0);
        self.total = total;
        self.judge();
        self.had = self.from().map_or(0, |f| net.rules_at(f.0));
    }

    /// `writer` wrote a block of the branch here at `time`: later than its blocks under newer rules, it is back.
    pub fn back(&mut self, writer: &Key, time: u64) {
        if self.writers.get(writer).is_some_and(|w| time > w.time) {
            self.writers.remove(writer);
            self.back.insert(*writer, time);
            self.judge();
        } else if let Some(t) = self.back.get_mut(writer) {
            *t = time.max(*t);
        }
    }

    fn judge(&mut self) {
        let went: u128 = self.writers.values().map(|w| w.weight as u128).sum();
        self.left = went * 2 > self.total as u128;
    }

    /// The lowest block seen under newer rules: its height and version.
    fn from(&self) -> Option<(u64, u32)> {
        self.writers.values().map(|w| (w.height, w.version)).min()
    }

    /// What the operator is told, while left behind.
    pub fn notice(&self) -> Option<String> {
        let (from, version) = self.from().filter(|_| self.left)?;
        Some(format!(
            "this arcade is LEFT BEHIND on ARCADE: from block {from} on, the chain follows rules version {version}, which this version of the arcade doesn't have there. The blocks here from then on are a branch of its own: payments and swaps on it don't count and it isn't lent. Update this arcade"
        ))
    }

    fn to_json(&self) -> Value {
        json!({"had": self.had, "total": self.total,
               "writers": self.writers.iter().map(|(k, w)| json!([hex::encode(k), w.time, w.weight, w.height, w.version])).collect::<Vec<_>>()})
    }

    fn of_json(v: &Value) -> Option<Behind> {
        let writer = |w: &Value| {
            let gone = Gone { time: w[1].as_u64()?, weight: w[2].as_u64()?, height: w[3].as_u64()?, version: w[4].as_u64()?.try_into().ok()? };
            Some((hex::decode(w[0].as_str()?).ok()?.try_into().ok()?, gone))
        };
        let mut b = Behind {
            writers: v["writers"].as_array()?.iter().map(writer).collect::<Option<_>>()?,
            total: v["total"].as_u64()?,
            had: v["had"].as_u64()?.try_into().ok()?,
            ..Default::default()
        };
        b.judge();
        Some(b)
    }

    /// As the last run left it in `dir` (the chain's folder); nothing once this version has other rules there than the
    /// one that was left behind: the blocks it wrote there are refused now, and the network's come again.
    pub fn load(dir: &Path, net: &Net) -> Behind {
        let kept = std::fs::read(dir.join(FILE)).ok().and_then(|b| Behind::of_json(&serde_json::from_slice(&b).ok()?));
        kept.filter(|b| b.from().is_some_and(|f| net.rules_at(f.0) == b.had)).unwrap_or_default()
    }

    /// Kept in `dir` while left behind, gone when not.
    pub fn save(&self, dir: &Path) {
        let file = dir.join(FILE);
        if self.left {
            if let Err(e) = std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&file, self.to_json().to_string())) {
                eprintln!("arc: couldn't note that this arcade is left behind: {e}");
            }
        } else {
            let _ = std::fs::remove_file(file);
        }
    }
}

const FILE: &str = "left-behind";

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_arc::params::TESTNET;

    fn block(version: u32, height: u64, writer: u8, time: u64) -> Header {
        Header {
            version, height, prev: arcade_chain::Hash256([2; 32]), time, tx_root: [0; 32], storage_root: [0; 32], difficulty: 1, writer: [writer; 32], weight: 1,
            vrf_proof: [3; 80], pot: arcade_arc::block::TimeProof { output: vec![1], proof: vec![2] }, draw_seed: None, blob_root: [0; 32], sig: [0; 64],
        }
    }

    /// The version a block may say depends on the schedule here: today's blocks are never newer, a version this arcade
    /// doesn't know or expects later is.
    #[test]
    fn only_a_version_ahead_of_the_schedule_here_is_newer() {
        let now = Net { rules: &[(11, 0), (14, 24_000)], ..TESTNET };
        for (v, h) in [(11, 23_999), (14, 24_000), (14, 900_000), (11, 24_000), (12, 25_000)] {
            assert!(!newer(&now, &block(v, h, 1, 0)), "version {v} at {h}");
        }
        assert!(newer(&now, &block(15, 30_000, 1, 0)));
        let late = Net { rules: &[(11, 0), (14, 25_000)], ..TESTNET };
        assert!(newer(&late, &block(14, 24_000, 1, 0)), "a version known here, at another height");
    }

    /// The draw weights a test's chain has, and their sum.
    fn weights(w: &[(u8, u64)]) -> (BTreeMap<Key, u64>, u64) {
        (w.iter().map(|(k, w)| ([*k; 32], *w)).collect(), w.iter().map(|x| x.1).sum())
    }

    /// More than half of the weight leaves this arcade behind; a key without weight says nothing.
    #[test]
    fn more_than_half_of_the_weight_leaves_this_arcade_behind() {
        let (w, total) = weights(&[(1, 40), (2, 11), (3, 49)]);
        let mut b = Behind::default();
        b.saw(&TESTNET, &block(15, 101, 9, 1_000), &w, total);
        assert_eq!(b.writers, BTreeMap::new(), "a key without weight says nothing");
        b.saw(&TESTNET, &block(15, 101, 1, 1_000), &w, total);
        b.saw(&TESTNET, &block(15, 103, 1, 1_300), &w, total);
        assert!(!b.left() && b.notice().is_none(), "one writer counts once, and isn't the network");
        b.saw(&TESTNET, &block(15, 102, 2, 1_150), &w, total);
        assert!(b.left());
        let said = b.notice().unwrap();
        assert!(said.contains("from block 101 on") && said.contains("rules version 15"), "{said}");
        // Their weight going on the branch here (no audits passed on it) changes nothing.
        let (gone, rest) = weights(&[(3, 49)]);
        b.saw(&TESTNET, &block(15, 101, 1, 1_000), &gone, rest);
        assert!(b.left());
        // One that writes here again is back: an older block of its isn't that.
        b.back(&[1; 32], 1_300);
        assert!(b.left());
        b.back(&[1; 32], 1_301);
        assert!(!b.left() && b.notice().is_none());
    }

    /// Weight that moves from key to key is one weight, however many keys had it.
    #[test]
    fn moved_weight_counts_once() {
        let mut b = Behind::default();
        for k in 1..=9u8 {
            let mut w = [(1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (100, 90)];
            w[k as usize - 1].1 = 10;
            let (w, total) = weights(&w);
            b.saw(&TESTNET, &block(15, 100 + k as u64, k, 1_000 * k as u64), &w, total);
            assert!(!b.left(), "{k} keys");
            assert_eq!(b.writers(), [[k; 32]]);
        }
    }

    /// A writer that tried newer rules and writes here again counts as here, whatever it goes on trying there, until it
    /// has been away from this branch for an hour.
    #[test]
    fn a_writer_that_came_back_counts_only_after_an_hour_away() {
        let (w, total) = weights(&[(1, 90), (2, 10)]);
        let mut b = Behind::default();
        b.saw(&TESTNET, &block(15, 101, 1, 1_000), &w, total);
        assert!(b.left());
        for t in [1_200, 1_500, 5_000] {
            b.back(&[1; 32], t);
            b.saw(&TESTNET, &block(15, 102, 1, t + 100), &w, total);
            assert!(!b.left(), "here at {t}");
        }
        b.saw(&TESTNET, &block(15, 102, 1, 5_000 + AWAY_SECS), &w, total);
        assert!(!b.left());
        b.saw(&TESTNET, &block(15, 102, 1, 5_001 + AWAY_SECS), &w, total);
        assert!(b.left(), "gone from here for an hour");
    }

    /// It holds over a restart, until this arcade's version has other rules there.
    #[test]
    fn left_behind_holds_over_a_restart_and_ends_with_the_update() {
        let dir = tempfile::tempdir().unwrap();
        let old = Net { rules: &[(11, 0), (14, 50)], ..TESTNET };
        assert_eq!(Behind::load(dir.path(), &old), Behind::default());
        let (w, total) = weights(&[(1, 50), (2, 40)]);
        let mut b = Behind::default();
        b.saw(&old, &block(99, 100, 1, 1_000), &w, total);
        b.save(dir.path());
        assert_eq!(Behind::load(dir.path(), &old), b);
        assert!(b.left());
        // The rules this version has from there on aren't the ones it was left behind with, whatever number a block said.
        let updated = Net { rules: &[(11, 0), (14, 50), (15, 100)], ..TESTNET };
        assert!(!Behind::load(dir.path(), &updated).left());
        b.back(&[1; 32], 2_000);
        b.save(dir.path());
        assert!(!Behind::load(dir.path(), &old).left() && !dir.path().join(FILE).exists());
    }
}
