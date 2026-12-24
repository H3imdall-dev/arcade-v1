//! The block race switch (docs/proposals/ARCADE-CPU.md part 3; docs/ARCADECHAIN.md §6.2, §14.23).
//!
//! Every arcade with storage weight draws for every ARCADE block, and a writer runs its own proof of time for its draw
//! (up to `PROOF_THREADS` cores, at normal priority while it is for the tip), plus a draw seed's proof once per epoch.
//! Most of those proofs lose: measured 2026-12-19 on an 8-core arcade, two full cores all the time, and about 11
//! "stopped a proof of time ... tip moved on" an hour. Storage pay (49 of each block's 50, and the fees) comes from
//! passing audits, not from writing; the writer's share is 1 ARCADE.
//!
//! With the switch **off** this arcade runs no proof of time of its own:
//! - its draws are still made and, when one could win, announced to the time keepers; a keeper's proof for our count
//!   still writes our block (that costs no CPU here), so the writer's share can still come;
//! - its replicas, audits and storage pay are untouched;
//! - **stall guard**: when the tip has waited [`stall_after`] (10 blocks' time, 25 minutes) it races after all, block
//!   proof and draw seed alike, so a network where most arcades turned it off still moves.
//!
//! What makes a block valid doesn't change: only when this arcade bothers to run a proof. So no rules version.
//!
//! Default (Martin 2026-12-19, ARCADE-CPU.md part 3: "Write ARCADE blocks" off for Low): until the operator sets the
//! switch, it follows the CPU level (crate::cpu): off at low, on at balanced and full. Nothing is stored until the
//! operator sets it, so moving the CPU level later moves the default with it.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::node::Node;

/// The META key of the switch: "1" on, "0" off; missing until the operator sets it.
const SETTING: &[u8] = b"arc_race";

/// How long the tip may wait before an arcade with the switch off races after all: ten blocks' time.
pub fn stall_after() -> Duration {
    let secs = std::env::var("ARCADE_ARC_RACE_STALL_S").ok().and_then(|v| v.parse().ok()).unwrap_or(10 * arcade_arc::params::BLOCK_SECONDS);
    Duration::from_secs(secs)
}

/// The default while the operator hasn't set the switch: off at the low CPU level, on above it.
fn default_for(level: crate::cpu::Level) -> bool {
    level != crate::cpu::Level::Low
}

/// The switch: the operator's choice, or the default for the CPU level in force.
pub fn on(node: &Node) -> bool {
    match node.app.store.read(|r| r.get(arcade_app::META, SETTING)).ok().flatten() {
        Some(v) => v == b"1",
        None => default_for(crate::cpu::level()),
    }
}

/// Whether this arcade may run a proof of time of its own now: the switch is on, or the tip has waited
/// [`stall_after`] (`since`: when the tip came).
pub fn may_prove(node: &Node, since: Instant) -> bool {
    on(node) || since.elapsed() >= stall_after()
}

/// Whether the next epoch's draw seed's proof is begun now: with the race on, once this copy is as far as the others or
/// its tip is recent (`tip_age`); and in any case once the tip has waited [`stall_after`] (`waited`). A copy running
/// through old blocks after a start has neither, and begins none for the epochs it passes.
pub fn seed_due(race: bool, caught_up: bool, tip_age: Duration, waited: Duration) -> bool {
    waited >= stall_after() || (race && (caught_up || tip_age < stall_after()))
}

/// `arc.race {on?}`: turn this arcade's block race on or off (it applies from the next tip); its state.
pub fn api(node: &Node, req: &Value) -> Result<Value, String> {
    if let Some(on) = req["on"].as_bool() {
        node.app.store.write(|w| w.put(arcade_app::META, SETTING, if on { b"1" } else { b"0" })).map_err(|e| e.to_string())?;
    }
    Ok(status(node))
}

pub fn status(node: &Node) -> Value {
    let on = on(node);
    json!({
        "on": on,
        "stall_after_s": stall_after().as_secs(),
        "note": if on {
            "This arcade races for ARCADE blocks with its own proofs of time (up to two cores while a block is open)."
        } else {
            "This arcade runs no proofs of time of its own (the default at the low CPU level): storage pay goes on; it writes a block only with a time keeper's proof, or when the chain has had no block for the stall time."
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("arcrace-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Off at the low CPU level only.
    #[test]
    fn the_default_follows_the_cpu_level() {
        use crate::cpu::Level;
        assert!(!default_for(Level::Low));
        assert!(default_for(Level::Balanced));
        assert!(default_for(Level::Full));
    }

    /// The draw seed's proof waits for nobody's word once the tip is recent or has waited; a copy still running through
    /// old blocks begins none.
    #[test]
    fn the_draw_seed_waits_for_no_word_of_others() {
        let (new, old, stalled) = (Duration::from_secs(60), Duration::from_secs(90 * 86_400), stall_after());
        assert!(seed_due(true, true, old, new));
        assert!(seed_due(true, false, new, new), "a recent tip, whatever others tell");
        assert!(!seed_due(true, false, old, new), "catching up after a start");
        assert!(seed_due(true, false, old, stalled) && seed_due(false, false, old, stalled));
        assert!(!seed_due(false, true, new, new), "race off: left to those that race until the tip has waited");
    }

    #[test]
    fn the_stall_guard_is_ten_blocks() {
        if std::env::var("ARCADE_ARC_RACE_STALL_S").is_err() {
            assert_eq!(stall_after(), Duration::from_secs(1500));
        }
    }
}
