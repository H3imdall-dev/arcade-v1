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
//! Off by default for a new arcade. An arcade that already raced before this switch existed (it has written blocks or
//! holds sealed copies) keeps it on when it updates; the choice is written once, the first time it is asked.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::node::Node;

/// The META key of the switch: "1" on, "0" off; missing until the first time it is asked.
const SETTING: &[u8] = b"arc_race";

/// How long the tip may wait before an arcade with the switch off races after all: ten blocks' time.
pub fn stall_after() -> Duration {
    let secs = std::env::var("ARCADE_ARC_RACE_STALL_S").ok().and_then(|v| v.parse().ok()).unwrap_or(10 * arcade_arc::params::BLOCK_SECONDS);
    Duration::from_secs(secs)
}

/// Whether this arcade raced before the switch existed: it wrote a block, or it holds a sealed copy, on any ARCADE net.
fn raced_before(home: &std::path::Path) -> bool {
    let nonempty = |d: std::path::PathBuf| std::fs::read_dir(d).is_ok_and(|mut r| r.next().is_some());
    std::fs::read_dir(home.join("arc")).is_ok_and(|nets| {
        nets.flatten().any(|n| nonempty(n.path().join("wrote-blocks")) || nonempty(n.path().join("sealed")))
    })
}

/// The switch. The first time it is asked with nothing stored, the default is decided and written: on for an arcade
/// that raced before (see the module notes), off for a new one.
pub fn on(node: &Node) -> bool {
    match node.app.store.read(|r| r.get(arcade_app::META, SETTING)).ok().flatten() {
        Some(v) => v == b"1",
        None => {
            let on = raced_before(&node.home);
            let _ = node.app.store.write(|w| w.put(arcade_app::META, SETTING, if on { b"1" } else { b"0" }));
            on
        }
    }
}

/// Whether this arcade may run a proof of time of its own now: the switch is on, or the tip has waited
/// [`stall_after`] (`since`: when the tip came).
pub fn may_prove(node: &Node, since: Instant) -> bool {
    on(node) || since.elapsed() >= stall_after()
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
            "This arcade runs no proofs of time of its own: storage pay goes on; it writes a block only with a time keeper's proof, or when the chain has had no block for the stall time."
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

    /// A new arcade has raced nowhere; one with a written block or a sealed copy on any net has.
    #[test]
    fn the_default_follows_what_the_arcade_did_before() {
        let h = home("new");
        assert!(!raced_before(&h), "nothing at all: a new arcade");
        std::fs::create_dir_all(h.join("arc/arctest/wrote-blocks")).unwrap();
        std::fs::create_dir_all(h.join("arc/arctest/sealed")).unwrap();
        assert!(!raced_before(&h), "empty folders are not a race");
        std::fs::write(h.join("arc/arctest/wrote-blocks/ab"), b"x").unwrap();
        assert!(raced_before(&h), "a written block");
        let h2 = home("sealed");
        std::fs::create_dir_all(h2.join("arc/arc/sealed/cd")).unwrap();
        assert!(raced_before(&h2), "a sealed copy on another net");
        let _ = std::fs::remove_dir_all(&h);
        let _ = std::fs::remove_dir_all(&h2);
    }

    #[test]
    fn the_stall_guard_is_ten_blocks() {
        if std::env::var("ARCADE_ARC_RACE_STALL_S").is_err() {
            assert_eq!(stall_after(), Duration::from_secs(1500));
        }
    }
}
