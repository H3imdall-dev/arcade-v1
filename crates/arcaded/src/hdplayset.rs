//! HDPlay's switch (docs/HDPLAY.md "Switching it off"). HDPlay rides on the ord index with the maps index and is on
//! wherever maps are; an operator may turn it off (`hdplay.set`, or ARCADE_HDPLAY=0). Off, the ord index runs without
//! its rider, its rows and journals here go, explorer.hdplay* questions go to an arcade keeping it, and nothing of it
//! is sealed, offered or earned here. Read once at start: a change takes effect when the arcade starts again. Turned on
//! again, it is taken up as any arcade that starts late takes it up (from the tip, the rest filled in behind it), and
//! is kept and served, not sealed, until the ord index is built again.
use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde_json::{json, Value};
use std::sync::OnceLock;

const KEY: &[u8] = b"hdplay";

fn cfg(node: &Node) -> Value {
    node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(json!({}))
}

fn env_off() -> bool {
    std::env::var("ARCADE_HDPLAY").is_ok_and(|v| v == "0")
}

/// The setting: on unless turned off (what the next start runs with).
pub fn on(node: &Node) -> bool {
    !env_off() && cfg(node)["on"] != false
}

static RUNNING: OnceLock<bool> = OnceLock::new();

/// Whether HDPlay runs here now: the setting as this arcade started with it.
pub fn running(node: &Node) -> bool {
    *RUNNING.get_or_init(|| on(node))
}

pub fn status(node: &Node) -> Value {
    let (on, running) = (on(node), running(node));
    json!({"on": on, "running": running, "env_off": env_off(), "restart_needed": on != running})
}

/// `hdplay.set {on}`: from the next start.
pub fn set(node: &Node, req: &Value) -> Result<Value, String> {
    let on = req["on"].as_bool().ok_or("give on: true or false")?;
    let mut c = cfg(node);
    c["on"] = json!(on);
    node.app.store.write(|w| w.put(arcade_app::META, KEY, c.to_string().as_bytes())).map_err(|e| e.to_string())?;
    let _ = node.app.event("chains", &format!("HDPlay switched {} (from the next start)", if on { "on" } else { "off" }));
    Ok(status(node))
}

/// A chain's index list as announced to the mesh, with "hdplay" when HDPlay is kept here whole: it runs here, with the
/// maps, and nothing of a game from before this arcade kept it is missing (arcade_ledger::hdplay::filled). Arcades that
/// take it up late send hdplay questions to those.
pub fn announce(node: &Node, p: &ChainParams, mut ix: Vec<String>) -> Vec<String> {
    if ix.iter().any(|i| i == "maps") && arcade_ledger::hdplay::from(p).is_some() && running(node) && arcade_ledger::hdplay::filled(&node.chain, p.chain_no) {
        ix.push("hdplay".to_string());
    }
    ix
}

/// Switched off, at start: what HDPlay left here goes (its sealed segments, journals and rows), so that on again it
/// starts clean. Rows go a batch at a time; nothing here when it never ran.
pub fn clear_when_off(node: &Node, p: &ChainParams) {
    if running(node) || arcade_ledger::hdplay::from(p).is_none() {
        return;
    }
    let c = p.chain_no;
    let family = arcade_chaindb::journal::HDPLAY;
    let mut gone = 0u64;
    if node.chain.journal_from(c, family).ok().flatten().is_some() {
        let seals = crate::arcseal::remove_family(node, p.key, family);
        match node.chain.forget_journals(c, family) {
            Ok(rows) => gone += rows,
            Err(e) => eprintln!("hdplay {}: forgetting its journals: {e}", p.key),
        }
        let _ = node.app.event("chains", &format!("{}: HDPlay is switched off here: its {seals} sealed segments and journals are gone", p.name));
    }
    let tables: Vec<String> = arcade_ledger::hdplay::TABLES.iter().map(|t| t.to_string()).collect();
    loop {
        match node.chain.clear_rows_batch(c, &tables, 50_000) {
            Ok(0) => break,
            Ok(n) => gone += n as u64,
            Err(e) => {
                eprintln!("hdplay {}: clearing its rows: {e}", p.key);
                break;
            }
        }
    }
    if gone > 0 {
        let _ = node.app.event("chains", &format!("{}: HDPlay is switched off here: {gone} of its rows are gone", p.name));
    }
}
