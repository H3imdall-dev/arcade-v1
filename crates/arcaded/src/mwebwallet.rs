//! Litecoin MWEB in the wallet, view side (docs/MWEB.md "Wallet", steps 1 and 2): the account's
//! MWEB addresses and the MWEB coins sent to them, found by rewinding every extension block's
//! outputs with the scan key (arcade_wallet::mweb). Sending, peg-ins and peg-outs (steps 3 and
//! 4) are crate::mwebsend; the scan tells it which of its transactions a block carried.
//!
//! Only on the chains whose MWEB the operator turned on (crate::mwebsvc::is_on, Options →
//! Chains): off, `mweb.wallet` says so for that chain and the scan leaves it alone. The keys come from the account's 12 words each pass (Cake
//! Wallet's m/1000'/0' and /1', so the same words show the same MWEB coins there) and stay in
//! memory: what is kept (META, per account and chain) is each coin's output id, value, subaddress
//! index and heights, and how far the scan got.
//!
//! The scan walks a kept chain's blocks (full or chain mode, not borrowed) from MWEB's first
//! block (arcade_chain::mweb::first_height) to the tip, then each new block; an input naming one
//! of our output ids marks that coin spent. A block replaced by a reorganization takes the scan
//! back and drops what it found above the fork.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_wallet::mweb::{hrp_for, Keychain, FIRST_RECEIVE, LOOKAHEAD};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How far a reorganization takes the scan back before it looks for the fork.
const REWIND: u32 = 120;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Coin {
    pub id: String,
    pub value: u64,
    pub index: u32,
    pub height: u32,
    pub spent: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct ScanState {
    /// The last block scanned and its hash.
    pub at: Option<u32>,
    pub at_hash: String,
    pub coins: Vec<Coin>,
}

/// The rescans asked for (mweb.rescan), by META key.
static RESCAN: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn keychain(node: &Node) -> Result<Keychain, String> {
    let phrase = node.app.phrase().map_err(|e| e.to_string())?;
    let seed = arcade_wallet::keys::seed_from_phrase(&phrase).map_err(|e| e.to_string())?;
    Keychain::from_seed(&seed[..]).map_err(|e| e.to_string())
}

/// META key of an account's scan on a chain: by its MWEB spend key (not the account's name).
pub(crate) fn state_key(k: &Keychain, p: &ChainParams) -> String {
    let id = arcade_ledger::address::hash160(&k.spend_pubkey().serialize());
    format!("mweb_wallet/{}/{}", hex::encode(&id[..8]), p.key)
}

pub(crate) fn load(node: &Node, key: &str) -> ScanState {
    node.app.store.read(|r| r.get(arcade_app::META, key.as_bytes())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn save(node: &Node, key: &str, s: &ScanState) {
    let _ = node.app.store.write(|w| w.put(arcade_app::META, key.as_bytes(), &serde_json::to_vec(s).unwrap()));
}

/// The Litecoin chains with MWEB addresses whose blocks are kept here and whose MWEB is on.
pub(crate) fn chains(node: &Node) -> Vec<&'static ChainParams> {
    crate::mwebsvc::mweb_chains()
        .filter(|p| crate::mwebsvc::is_on(p.key) && arcade_chain::mweb::first_height(p.key).is_some())
        .filter(|p| {
            let keeps = |m: &str| matches!(m, "full" | "chain");
            let installed = if p.chain_no == node.params.chain_no { keeps(&node.home_mode) } else { node.extra.lock().unwrap().get(p.key).is_some_and(|r| keeps(&r.mode)) };
            installed && !crate::borrow::is_borrowed(p.key)
        })
        .collect()
}

/// One scan step on a chain: up to `max` blocks or `budget` of time. Returns whether it is at the tip.
fn step(node: &Node, p: &ChainParams, k: &Keychain, table: &HashMap<[u8; 33], u32>, key: &str, max: u32, budget: Duration) -> Result<bool, String> {
    let c = p.chain_no;
    let first = arcade_chain::mweb::first_height(p.key).unwrap();
    let mut s = load(node, key);
    if RESCAN.lock().unwrap().iter().any(|r| r == key) {
        RESCAN.lock().unwrap().retain(|r| r != key);
        s = ScanState::default();
    }
    let Some(tip) = node.chain.tip(c).map_err(|e| e.to_string())? else { return Ok(false) };
    // A reorganization: the block we stopped at is no longer the chain's at that height.
    if let Some(at) = s.at {
        let here = node.chain.hash_at(c, at).map_err(|e| e.to_string())?.map(|h| h.to_hex());
        if here.as_deref() != Some(s.at_hash.as_str()) {
            let back = at.saturating_sub(REWIND).max(first.saturating_sub(1));
            s.coins.retain(|x| x.height <= back);
            for x in s.coins.iter_mut() {
                if x.spent.is_some_and(|h| h > back) {
                    x.spent = None;
                }
            }
            s.at = (back >= first).then_some(back);
            s.at_hash = s.at.and_then(|h| node.chain.hash_at(c, h).ok().flatten()).map(|h| h.to_hex()).unwrap_or_default();
        }
    }
    let began = Instant::now();
    let mut h = s.at.map_or(first, |a| a + 1);
    let mut n = 0;
    while h <= tip.height && n < max && began.elapsed() < budget {
        let Some(hash) = node.chain.hash_at(c, h).map_err(|e| e.to_string())? else { break };
        let Some(raw) = node.chain.block_raw(c, &hash).map_err(|e| e.to_string())? else { break };
        let b = arcade_chain::Block::parse_with(&raw, &p.format).map_err(|e| format!("block {h}: {e}"))?;
        if let Some(mw) = arcade_chain::mweb::MwebBlock::parse_extra(&b.extra).map_err(|e| format!("block {h}: {e}"))? {
            for out in &mw.outputs {
                if let Some(o) = k.rewind(out, table) {
                    let id = hex::encode(o.output_id);
                    if !s.coins.iter().any(|x| x.id == id) {
                        s.coins.push(Coin { id, value: o.value, index: o.index, height: h, spent: None });
                    }
                }
            }
            for i in &mw.inputs {
                let id = hex::encode(i.output_id);
                if let Some(x) = s.coins.iter_mut().find(|x| x.id == id && x.spent.is_none()) {
                    x.spent = Some(h);
                }
            }
            let kernels: Vec<[u8; 32]> = mw.kernels.iter().map(|k| k.id).collect();
            crate::mwebsend::seen_kernels(node, key, &kernels);
        }
        s.at = Some(h);
        s.at_hash = hash.to_hex();
        h += 1;
        n += 1;
    }
    save(node, key, &s);
    Ok(s.at.is_some_and(|a| a >= tip.height))
}

/// The scan thread: rests while the switch is off or there is no wallet; low priority otherwise.
pub fn run(node: Arc<Node>) {
    let mut said: HashMap<String, String> = HashMap::new();
    let mut cached: Option<(String, Keychain, HashMap<[u8; 33], u32>)> = None;
    loop {
        if !crate::mwebsvc::any_on() {
            std::thread::sleep(Duration::from_secs(15));
            continue;
        }
        let Ok(k) = keychain(&node) else {
            std::thread::sleep(Duration::from_secs(30));
            continue;
        };
        let spend = hex::encode(k.spend_pubkey().serialize());
        if cached.as_ref().map(|c| &c.0) != Some(&spend) {
            let t = k.lookahead(LOOKAHEAD);
            cached = Some((spend, k.clone(), t));
        }
        let (_, k, table) = cached.as_ref().unwrap();
        let mut busy = false;
        let now = arcade_app::now();
        for p in chains(&node) {
            let key = state_key(k, p);
            crate::mwebsend::warm(&node, std::slice::from_ref(&key));
            crate::mwebsend::resend(&node, p, &key, now);
            let began = Instant::now();
            match step(&node, p, k, table, &key, 5_000, Duration::from_millis(700)) {
                Ok(done) => busy |= !done,
                Err(e) => {
                    let note = format!("{}: MWEB wallet scan: {e}", p.name);
                    if said.get(&key) != Some(&note) {
                        let _ = node.app.event("mweb", &note);
                        said.insert(key.clone(), note);
                    }
                }
            }
            let least = Duration::from_millis(if crate::cpu::level() == crate::cpu::Level::Low { 300 } else { 50 });
            std::thread::sleep(crate::cpu::rest_for(began.elapsed()).max(least));
        }
        if !busy {
            std::thread::sleep(Duration::from_secs(5));
        }
    }
}

fn chain_view(node: &Node, p: &ChainParams, k: &Keychain) -> Value {
    let hrp = hrp_for(p.key).unwrap();
    let key = state_key(k, p);
    let s = load(node, &key);
    let pending = crate::mwebsend::pending(node, &key);
    let held: Vec<&String> = pending.iter().flat_map(|x| &x.spends).collect();
    let first = arcade_chain::mweb::first_height(p.key).unwrap();
    let tip = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height);
    // Coins a waiting send spends don't count; its change does once a block carries it.
    let unspent: Vec<&Coin> = s.coins.iter().filter(|x| x.spent.is_none() && !held.contains(&&x.id)).collect();
    let done = matches!((s.at, tip), (Some(a), Some(t)) if a >= t);
    let span = tip.map_or(0, |t| t.saturating_sub(first) + 1) as f64;
    let pct = if done { 100.0 } else if span > 0.0 { (s.at.map_or(0, |a| a + 1 - first) as f64 * 100.0 / span).min(99.9) } else { 0.0 };
    json!({
        "chain": p.key, "name": p.name,
        "address": k.address(hrp, FIRST_RECEIVE),
        "balance": unspent.iter().map(|x| x.value).sum::<u64>(),
        "coins": s.coins,
        "held": held,
        "pending": pending.iter().map(|x| json!({"txid": x.txid, "kind": x.kind, "amount": x.amount, "fee": x.fee, "to": x.to, "at": x.at})).collect::<Vec<_>>(),
        "scan": {"from": first, "at": s.at, "tip": tip, "done": done, "pct": pct},
    })
}

fn off_note(chain: Option<&str>) -> String {
    match chain.and_then(arcade_chain::params::by_key) {
        Some(p) => format!("MWEB is off for {} on this arcade (Options → Chains).", p.name),
        None => "Litecoin MWEB is off on this arcade (Options → Chains).".into(),
    }
}

/// `mweb.wallet`: the account's MWEB receive address, balance and coins on each kept Litecoin chain.
pub fn wallet(node: &Node, req: &Value) -> Result<Value, String> {
    let want = req.get("chain").and_then(|v| v.as_str());
    if want.map_or(!crate::mwebsvc::any_on(), |w| !crate::mwebsvc::is_on(w)) {
        return Ok(json!({"on": false, "chains": [], "note": off_note(want)}));
    }
    let k = keychain(node)?;
    let list: Vec<Value> = chains(node).into_iter().filter(|p| want.is_none_or(|w| w == p.key)).map(|p| chain_view(node, p, &k)).collect();
    if let Some(w) = want {
        if list.is_empty() {
            return Err(format!("{w}: not a Litecoin chain whose blocks are kept here"));
        }
    }
    Ok(json!({
        "on": true,
        "chains": list,
        "can_send": true,
    }))
}

/// `mweb.address`: the account's MWEB address at subaddress `index` (2 and up: 0 is change, 1 peg-in).
pub fn address(node: &Node, req: &Value) -> Result<Value, String> {
    let chain = req.get("chain").and_then(|v| v.as_str()).ok_or("chain is required")?;
    if !crate::mwebsvc::is_on(chain) {
        return Err(off_note(Some(chain)));
    }
    let hrp = hrp_for(chain).ok_or_else(|| format!("{chain}: no MWEB addresses"))?;
    let index = req.get("index").and_then(|v| v.as_u64()).unwrap_or(FIRST_RECEIVE as u64);
    if !(FIRST_RECEIVE as u64..LOOKAHEAD as u64).contains(&index) {
        return Err(format!("index is {FIRST_RECEIVE} to {}: the scan recognizes the first {LOOKAHEAD} subaddresses", LOOKAHEAD - 1));
    }
    let k = keychain(node)?;
    Ok(json!({"chain": chain, "index": index, "address": k.address(hrp, index as u32)}))
}

/// `mweb.rescan`: forget a chain's MWEB scan and start it again from MWEB's first block.
pub fn rescan(node: &Node, req: &Value) -> Result<Value, String> {
    let chain = req.get("chain").and_then(|v| v.as_str()).ok_or("chain is required")?;
    let p = chains(node).into_iter().find(|p| p.key == chain).ok_or_else(|| format!("{chain}: not a Litecoin chain whose blocks are kept here"))?;
    let key = state_key(&keychain(node)?, p);
    RESCAN.lock().unwrap().push(key);
    Ok(json!({"chain": chain, "rescan": true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips() {
        let s = ScanState { at: Some(7), at_hash: "ab".into(), coins: vec![Coin { id: "01".into(), value: 5, index: 2, height: 7, spent: Some(9) }] };
        let v = serde_json::to_vec(&s).unwrap();
        assert_eq!(serde_json::from_slice::<ScanState>(&v).unwrap(), s);
    }
}
