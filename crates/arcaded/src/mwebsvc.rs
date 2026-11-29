//! Litecoin MWEB (MimbleWimble Extension Blocks) for this arcade's operator: a switch, off by
//! default, that the operator turns on only after accepting a short notice.
//!
//! Every arcade on an MWEB chain reads and checks extension blocks whatever the switch says (they
//! are part of the chain: `arcade_chain::mweb`). The switch is for the private side: MWEB
//! addresses, balances, peg-ins and peg-outs in this arcade's wallet. Those come later; until
//! then turning it on shows the MWEB pool of each installed Litecoin chain here, and wallet code
//! asks `is_on()` before it offers any MWEB feature. Kept in the arcade's settings (META "mweb"),
//! across restarts and updates; no release turns it on.

use crate::node::Node;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static ON: AtomicBool = AtomicBool::new(false);
static ACCEPTED: Mutex<Option<(u32, u64)>> = Mutex::new(None);

const KEY: &[u8] = b"mweb";

/// The notice the operator accepts; its version rises when the words change in meaning, and an
/// arcade that accepted an older one is off again until the operator accepts the new one.
pub const NOTICE_VERSION: u32 = 1;
pub const NOTICE: &str = "MWEB is a privacy feature of Litecoin: it hides amounts and addresses on the chain. \
Rules on privacy features differ by country, and some exchanges or services treat MWEB coins differently. \
You are responsible for checking that using it is allowed where you live and for how you use it. \
ARCADE's developers give no legal advice and no warranty; the software is provided as is.";

fn save(node: &Node) {
    let acc = *ACCEPTED.lock().unwrap();
    let v = json!({"on": ON.load(Ordering::Relaxed), "accepted": acc.map(|(v, at)| json!({"notice": v, "at": at}))});
    let _ = node.app.store.write(|w| w.put(arcade_app::META, KEY, v.to_string().as_bytes()));
}

/// At start: the switch as it was, on only if the notice accepted is the current one.
pub fn load(node: &Node) {
    let v = node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
    let acc = v["accepted"]["notice"].as_u64().zip(v["accepted"]["at"].as_u64()).map(|(n, at)| (n as u32, at));
    *ACCEPTED.lock().unwrap() = acc;
    ON.store(v["on"] == true && acc.is_some_and(|(n, _)| n == NOTICE_VERSION), Ordering::Relaxed);
}

/// Whether the operator turned MWEB on (and accepted the current notice). Wallet features that
/// use MWEB check this first.
pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// `mweb.set {on, accept?}`: off at any time; on only with `accept` equal to the current
/// notice's version (the operator read and accepted it).
pub fn set(node: &Node, req: &Value) -> Result<Value, String> {
    let on = match &req["on"] {
        Value::Bool(b) => *b,
        Value::String(s) if s == "true" || s == "1" => true,
        Value::String(s) if s == "false" || s == "0" => false,
        _ => return Err("on required (true or false)".into()),
    };
    if on {
        let accept = req["accept"].as_u64().or_else(|| req["accept"].as_str().and_then(|s| s.parse().ok()));
        if accept != Some(NOTICE_VERSION as u64) {
            return Err(format!("turning MWEB on needs the notice accepted: accept: {NOTICE_VERSION} (see mweb.status)"));
        }
        *ACCEPTED.lock().unwrap() = Some((NOTICE_VERSION, arcade_app::now()));
    }
    ON.store(on, Ordering::Relaxed);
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

/// `mweb.status`: the switch, the notice (and whether its current version was accepted), what
/// the switch covers, and while on the MWEB pool of each installed Litecoin chain.
pub fn status(node: &Node) -> Value {
    let on = is_on();
    let acc = *ACCEPTED.lock().unwrap();
    let pools: Vec<Value> = if on {
        crate::chains::all().filter(|p| p.format.mweb).filter_map(|p| pool(node, p)).collect()
    } else {
        Vec::new()
    };
    json!({
        "on": on,
        "notice": NOTICE,
        "notice_version": NOTICE_VERSION,
        "accepted_at": acc.filter(|(n, _)| *n == NOTICE_VERSION).map(|(_, at)| at),
        "always": "Extension blocks are read and checked on every Litecoin chain whatever this says: they are part of the chain.",
        "covers": ["MWEB pool figures here", "MWEB addresses and coins received in the wallet (view only; sending, peg-ins and peg-outs are not built yet)"],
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
