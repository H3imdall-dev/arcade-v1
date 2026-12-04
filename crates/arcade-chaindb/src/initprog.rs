//! Where an init build is, in numbers (docs/INITSYNC.md, "Progress"): the step it is in and how
//! far through that step, for the status bar. Kept in memory only: a build that restarts starts
//! its unfinished step again and reports afresh.
use std::collections::HashMap;
use std::sync::Mutex;

/// The build's steps in the order they run. `join` and `rules` (the rules check with the joined
/// coins) only run when the coin set passed its memory budget.
pub const STEPS: [&str; 6] = ["main", "pass", "txs", "join", "rules", "coins"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct At {
    /// One of [`STEPS`].
    pub step: &'static str,
    /// Done and total of the step, in `unit`s (`of` 0: the total is not known).
    pub at: u64,
    pub of: u64,
    pub unit: &'static str,
    /// Blocks left to the sorted runs when the coin set passed its memory budget, of the
    /// build's blocks: (left, all).
    pub spill: Option<(u64, u64)>,
}

static NOW: Mutex<Option<HashMap<u16, At>>> = Mutex::new(None);

/// The build of chain `c` is at `at` of `of` in `step`.
pub fn set(c: u16, step: &'static str, at: u64, of: u64, unit: &'static str) {
    let mut g = NOW.lock().unwrap();
    let e = g.get_or_insert_with(HashMap::new).entry(c).or_default();
    (e.step, e.at, e.of, e.unit) = (step, at.min(of.max(at)), of, unit);
}

/// Further along in the step already set (no change when the build is in another step).
pub fn at(c: u16, step: &str, at: u64) {
    if let Some(e) = NOW.lock().unwrap().as_mut().and_then(|m| m.get_mut(&c)).filter(|e| e.step == step) {
        e.at = if e.of > 0 { at.min(e.of) } else { at };
    }
}

/// The coin set passed its memory budget with `left` of the build's `all` blocks to go.
pub fn spill(c: u16, left: u64, all: u64) {
    NOW.lock().unwrap().get_or_insert_with(HashMap::new).entry(c).or_default().spill = Some((left.min(all), all));
}

pub fn get(c: u16) -> Option<At> {
    NOW.lock().unwrap().as_ref().and_then(|m| m.get(&c).cloned()).filter(|a| !a.step.is_empty())
}

pub fn clear(c: u16) {
    if let Some(m) = NOW.lock().unwrap().as_mut() {
        m.remove(&c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_set_moved_and_cleared() {
        let c = 61_001;
        assert_eq!(get(c), None);
        set(c, "pass", 10, 100, "blocks");
        at(c, "pass", 250);
        assert_eq!(get(c).map(|a| (a.step, a.at, a.of)), Some(("pass", 100, 100)), "never past its total");
        at(c, "txs", 5);
        assert_eq!(get(c).unwrap().at, 100, "another step's count is not taken");
        spill(c, 30, 100);
        set(c, "txs", 7, 0, "rows");
        assert_eq!(get(c), Some(At { step: "txs", at: 7, of: 0, unit: "rows", spill: Some((30, 100)) }), "the spill stays with the build");
        clear(c);
        assert_eq!(get(c), None);
    }
}
