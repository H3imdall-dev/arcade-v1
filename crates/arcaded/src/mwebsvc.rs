//! Litecoin MWEB (MimbleWimble Extension Blocks) for this arcade's operator: a switch per chain
//! (Options → Chains), off by default, that the operator turns on only after accepting a short
//! notice (once per notice version, for every chain).
//!
//! Every arcade on an MWEB chain reads and checks extension blocks whatever the switch says (they
//! are part of the chain: `arcade_chain::mweb`). The switch is for the private side: MWEB
//! addresses, balances, sends, peg-ins and peg-outs in this arcade's wallet (crate::mwebwallet),
//! and the MWEB pool figures of the chain; wallet code asks `is_on(chain)` before it offers any
//! MWEB feature on that chain. Kept in the arcade's settings (META "mweb"), across restarts and
//! updates; no release turns it on. (Before the switch was per chain it was one for every chain:
//! an arcade that had it on keeps it on for every MWEB chain.)

use crate::node::Node;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Mutex;

/// The chains whose MWEB the operator turned on (empty while the current notice isn't accepted).
static ON: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static ACCEPTED: Mutex<Option<(u32, u64)>> = Mutex::new(None);

const KEY: &[u8] = b"mweb";

/// The notice the operator accepts; its version rises when the words change in meaning, and an
/// arcade that accepted an older one is off again until the operator accepts the new one.
// 2: the wallet sends, pegs in and pegs out (#435); 1 only showed the pool's figures, so an arcade that
// accepted it is off again until the operator accepts what MWEB now does.
pub const NOTICE_VERSION: u32 = 2;
pub const NOTICE: &str = "MWEB is a privacy feature of Litecoin: it hides amounts and addresses on the chain. \
With it on, this arcade's wallet can receive, send, peg in and peg out real coins through MWEB; that code is new. \
Rules on privacy features differ by country, and some exchanges or services treat MWEB coins differently. \
You are responsible for checking that using it is allowed where you live and for how you use it. \
ARCADE's developers give no legal advice and no warranty; the software is provided as is.";

/// The chains with MWEB (and MWEB addresses): what the switch is per.
pub fn mweb_chains() -> impl Iterator<Item = &'static arcade_chain::params::ChainParams> {
    arcade_chain::params::ALL_CHAINS.iter().copied().filter(|p| p.format.mweb && arcade_wallet::mweb::hrp_for(p.key).is_some())
}

fn save(node: &Node) {
    let acc = *ACCEPTED.lock().unwrap();
    let chains: Vec<String> = ON.lock().unwrap().iter().cloned().collect();
    let v = json!({"chains": chains, "accepted": acc.map(|(v, at)| json!({"notice": v, "at": at}))});
    let _ = node.app.store.write(|w| w.put(arcade_app::META, KEY, v.to_string().as_bytes()));
}

/// At start: the switch as it was, on only if the notice accepted is the current one.
pub fn load(node: &Node) {
    let v = node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
    let acc = v["accepted"]["notice"].as_u64().zip(v["accepted"]["at"].as_u64()).map(|(n, at)| (n as u32, at));
    *ACCEPTED.lock().unwrap() = acc;
    *ON.lock().unwrap() = saved_chains(&v);
}

/// The chains on in a saved setting: none unless the current notice was accepted; every MWEB
/// chain for a setting from before the switch was per chain ({"on": true}).
fn saved_chains(v: &Value) -> BTreeSet<String> {
    if v["accepted"]["notice"].as_u64() != Some(NOTICE_VERSION as u64) {
        return BTreeSet::new();
    }
    if v["on"] == true {
        return mweb_chains().map(|p| p.key.to_string()).collect();
    }
    v["chains"].as_array().into_iter().flatten().filter_map(|c| c.as_str()).filter(|c| mweb_chains().any(|p| p.key == *c)).map(String::from).collect()
}

/// Whether the operator turned MWEB on for this chain (and accepted the current notice). Wallet
/// features that use MWEB check this first.
pub fn is_on(chain: &str) -> bool {
    ON.lock().unwrap().contains(chain)
}

/// Whether MWEB is on for any chain.
pub fn any_on() -> bool {
    !ON.lock().unwrap().is_empty()
}

fn notice_accepted() -> bool {
    ACCEPTED.lock().unwrap().is_some_and(|(n, _)| n == NOTICE_VERSION)
}

/// `mweb.set {chain?, on, accept?}`: one chain's MWEB (every MWEB chain without `chain`). Off at
/// any time; on once the current notice is accepted: `accept` equal to its version the first time
/// (the operator read and accepted it), then for any chain without asking again.
pub fn set(node: &Node, req: &Value) -> Result<Value, String> {
    let on = match &req["on"] {
        Value::Bool(b) => *b,
        Value::String(s) if s == "true" || s == "1" => true,
        Value::String(s) if s == "false" || s == "0" => false,
        _ => return Err("on required (true or false)".into()),
    };
    let keys: Vec<String> = match req.get("chain").and_then(|c| c.as_str()).filter(|c| !c.is_empty()) {
        Some(c) => match mweb_chains().find(|p| p.key == c) {
            Some(p) => vec![p.key.to_string()],
            None => return Err(format!("{c}: not a chain with MWEB (Litecoin)")),
        },
        None => mweb_chains().map(|p| p.key.to_string()).collect(),
    };
    if on {
        let accept = req["accept"].as_u64().or_else(|| req["accept"].as_str().and_then(|s| s.parse().ok()));
        if accept == Some(NOTICE_VERSION as u64) {
            *ACCEPTED.lock().unwrap() = Some((NOTICE_VERSION, arcade_app::now()));
        } else if !notice_accepted() {
            return Err(format!("turning MWEB on needs the notice accepted: accept: {NOTICE_VERSION} (see mweb.status)"));
        }
    }
    {
        let mut set = ON.lock().unwrap();
        for k in keys {
            if on {
                set.insert(k);
            } else {
                set.remove(&k);
            }
        }
    }
    save(node);
    Ok(status(node))
}

/// The MWEB pool of an installed MWEB chain at its tip: what the tip's HogEx holds (its first
/// output), the extension block's height and counts. None when the chain isn't here or its
/// tip has no extension block.
fn pool(node: &Node, p: &arcade_chain::params::ChainParams) -> Option<Value> {
    let tip = node.chain.tip(p.chain_no).ok().flatten()?;
    let raw = node.chain.block_raw(p.chain_no, &tip.hash).ok().flatten()?;
    let b = arcade_chain::Block::parse_with(&raw, &p.format).ok()?;
    let hogex = b.txs.last().filter(|t| t.hogex)?;
    let mw = arcade_chain::mweb::MwebBlock::parse_extra(&b.extra).ok().flatten()?;
    Some(json!({
        "chain": p.key, "name": p.name, "height": tip.height,
        "pool": hogex.outputs.first().map(|o| o.value),
        "kernels": mw.kernels.len(), "outputs": mw.outputs.len(), "inputs": mw.inputs.len(),
        "pegin": mw.pegin_total() as u64, "pegout": mw.pegout_total() as u64, "fees": mw.total_fee() as u64,
    }))
}

/// `mweb.status`: the switch per chain, the notice (and whether its current version was
/// accepted), what the switch covers, and the MWEB pool of each installed chain it is on for.
pub fn status(node: &Node) -> Value {
    let acc = *ACCEPTED.lock().unwrap();
    let pools: Vec<Value> = crate::chains::all().filter(|p| p.format.mweb && is_on(p.key)).filter_map(|p| pool(node, p)).collect();
    let chains: Vec<Value> = mweb_chains().map(|p| json!({"chain": p.key, "name": p.name, "on": is_on(p.key)})).collect();
    json!({
        "on": any_on(),
        "chains": chains,
        "notice": NOTICE,
        "notice_version": NOTICE_VERSION,
        "accepted_at": acc.filter(|(n, _)| *n == NOTICE_VERSION).map(|(_, at)| at),
        "always": "Extension blocks are read and checked on every Litecoin chain whatever this says: they are part of the chain.",
        "covers": ["MWEB pool figures here", "MWEB addresses, balances and coins in the wallet", "MWEB sends, peg-ins (LTC into MWEB) and peg-outs (MWEB back to LTC) from the wallet"],
        "pools": pools,
    })
}

/// A chain installed here that keeps its blocks (full or chain mode, not borrowed): the kind
/// whose MWEB roots are checked here.
fn kept_here(node: &Node, p: &arcade_chain::params::ChainParams) -> bool {
    let keeps = |m: &str| matches!(m, "full" | "chain");
    let installed = if p.chain_no == node.params.chain_no { keeps(&node.home_mode) } else { node.extra.lock().unwrap().get(p.key).is_some_and(|r| keeps(&r.mode)) };
    installed && !crate::borrow::is_borrowed(p.key)
}

/// The MWEB roots pass (arcade_chaindb::mwebpass) on every MWEB chain kept here, whatever the
/// switch says: each extension block's output and leafset roots, from MWEB's first block, then
/// each new block. Low priority, as the stake pass: short steps, resting by the computer share.
pub fn roots_run(node: std::sync::Arc<Node>) {
    use std::collections::HashMap;
    use std::time::Duration;
    let mut said: HashMap<u16, String> = HashMap::new();
    loop {
        let mut busy = false;
        for p in arcade_chain::params::ALL_CHAINS.iter().filter(|p| p.format.mweb && arcade_chain::mweb::first_height(p.key).is_some()) {
            if !kept_here(&node, p) {
                continue;
            }
            let c = p.chain_no;
            let began = std::time::Instant::now();
            match node.chain.mweb_step(p, 20_000, Duration::from_millis(500)) {
                Ok(s) => {
                    if !s.done() && s.bad.is_none() {
                        busy = true;
                    }
                    let note = match (&s.bad, s.done()) {
                        (Some(_), _) => s.why.clone().unwrap_or_default(),
                        (None, true) => format!("every MWEB block matches its roots, to block {}", s.tip),
                        (None, false) => String::new(),
                    };
                    if !note.is_empty() && said.get(&c) != Some(&note) {
                        let first_done = s.done() && said.get(&c).is_none_or(|n| !n.starts_with("every MWEB block"));
                        if s.bad.is_some() || first_done {
                            let _ = node.app.event("mweb", &format!("{}: {note}", p.name));
                        }
                        said.insert(c, note);
                    }
                }
                Err(e) => {
                    let note = format!("{}: MWEB roots pass: {e}", p.name);
                    if said.get(&c) != Some(&note) {
                        let _ = node.app.event("mweb", &note);
                        said.insert(c, note);
                    }
                    std::thread::sleep(Duration::from_secs(30));
                }
            }
            let least = Duration::from_millis(if crate::cpu::level() == crate::cpu::Level::Low { 300 } else { 50 });
            std::thread::sleep(crate::cpu::rest_for(began.elapsed()).max(least));
        }
        if !busy {
            std::thread::sleep(Duration::from_secs(10));
        }
    }
}

/// The status row for a chain's MWEB roots pass (None on a chain without MWEB), measured against
/// `peer`, the network's height as far as known (so a chain still installing isn't shown done).
pub fn roots_stage(node: &Node, p: &arcade_chain::params::ChainParams, peer: u64) -> Option<Value> {
    let s = node.chain.mweb_status(p).ok().filter(|s| s.mweb)?;
    let target = peer.max(s.tip as u64);
    if target < s.first as u64 {
        return Some(json!({"name": "MWEB roots", "detail": format!("from MWEB's first block, {}", s.first), "pct": 100.0, "at": null, "of": target}));
    }
    let span = target - s.first as u64 + 1;
    let at = s.at.map_or(0, |a| (a as u64 + 1).saturating_sub(s.first as u64));
    let done = s.bad.is_none() && s.at.is_some_and(|a| a as u64 >= target);
    let pct = if done { 100.0 } else { (at as f64 * 100.0 / span as f64).min(99.9) };
    let detail = if done {
        format!("every MWEB block's outputs and unspent set match its header ({} MWEB outputs so far)", s.outputs)
    } else if let Some(w) = s.why.clone() {
        w
    } else if s.tip < s.first {
        format!("waiting for the blocks from MWEB's first, {}", s.first)
    } else {
        format!("checking the MWEB blocks against their headers: block {} of {target}", s.at.unwrap_or(s.first))
    };
    let mut row = json!({"name": "MWEB roots", "detail": detail, "pct": pct, "at": s.at, "of": target});
    if let Some((h, why)) = &s.bad {
        row["problem"] = json!(format!("block {h}: {why}"));
    }
    Some(row)
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    #[test]
    fn saved_setting_per_chain() {
        let set = |v: Value| saved_chains(&v).into_iter().collect::<Vec<_>>();
        let acc = json!({"notice": NOTICE_VERSION, "at": 1});
        // Off by default; on only with the current notice accepted.
        assert!(set(Value::Null).is_empty());
        assert!(set(json!({"chains": ["ltc"]})).is_empty());
        assert!(set(json!({"chains": ["ltc"], "accepted": {"notice": 0, "at": 1}})).is_empty());
        // A setting accepted under notice 1 (pool figures only) stays off now the wallet sends.
        assert!(set(json!({"on": true, "accepted": {"notice": 1, "at": 1}})).is_empty());
        assert!(set(json!({"chains": ["ltc"], "accepted": {"notice": 1, "at": 1}})).is_empty());
        assert_eq!(set(json!({"chains": ["ltc"], "accepted": acc})), vec!["ltc"]);
        // The one switch from before: every MWEB chain. Unknown and non-MWEB keys are dropped.
        let all = set(json!({"on": true, "accepted": acc}));
        assert!(all.contains(&"ltc".to_string()) && all.contains(&"ltctest".to_string()) && !all.contains(&"doge".to_string()));
        assert_eq!(set(json!({"chains": ["ltctest", "doge", "nochain"], "accepted": acc})), vec!["ltctest"]);
    }
}
