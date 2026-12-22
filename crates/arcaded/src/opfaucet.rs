//! Operator faucets (2026-12-22): an arcade's operator offers coins of any chain this arcade keeps, main or test, to
//! other arcade users, with limits the operator sets per chain.
//!
//! **Who may claim.** An arcade user: the claim comes over a mesh link from an arcade whose operator has a proven
//! @handle (crate::handlegate: its `op me` proof, checked every minute). The limits count per @handle, so one person
//! with several arcades claims once, and per address and per node too.
//!
//! **The operator's settings** (`faucet.op_set`, Options → Faucets), one set per chain:
//!   on        offered or not (off until turned on)
//!   amount    what one claim pays (satoshis of the chain's coin)
//!   every     how long one user waits between claims (seconds: one hour unless set, 1 minute to 30 days)
//!   per_day   claims one user may make in a UTC day (0: only `every` limits them)
//!   day_cap   claims paid in all in a UTC day (100 unless set)
//!   keep      what the wallet keeps for itself on that chain: no claim is paid below it
//!   note      a short line shown with the offer
//!
//! **The offer** goes out in the arcade's signed hold (crate::shares::hold_frame), per chain: `fc: {a, e, u, l, n}`
//! (amount, every, per_day, claims left today, note), so every arcade on the mesh can list it. It is only offered
//! while the chain here is at its tip, not borrowed, and the wallet can pay a claim.
//!
//! **A claim** is a mesh question `sh q {what: "fc", net, arg: address}` to the faucet's arcade (crate::shares::answer),
//! answered with `{txid, amount, next}` or why not (`next`: when this user may claim again). The paying arcade checks
//! everything itself: its settings, the asker's proven handle, the limits, its coins. Payments leave coins that carry
//! inscriptions alone (crate::coinsend sends through crate::ordsafe).

use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde_json::{json, Map, Value};
use std::sync::Mutex;

/// Default wait between one user's claims: an hour.
pub const EVERY: u64 = 3_600;
const EVERY_MIN: u64 = 60;
const EVERY_MAX: u64 = 30 * 86_400;
/// Default and largest number of claims paid in a day.
pub const DAY_CAP: u64 = 100;
const DAY_CAP_MAX: u64 = 10_000;
const PER_DAY_MAX: u64 = 1_000;
const NOTE_MAX: usize = 140;
/// The most an amount or reserve may be: 100 billion coins (Dogecoin's supply is below it).
const MAX_SAT: u64 = 100_000_000_000 * 100_000_000;
/// Claims kept in the log per chain (newest), and for how long.
const LOG_MAX: usize = 5_000;
const LOG_DAYS: u64 = 31;
/// At most this many blocks behind the headers to pay or offer.
const MAX_LAG: u32 = 2;

/// One claim paid at a time on this arcade (the next sees the coins the last one spent).
static PAYING: Mutex<()> = Mutex::new(());

fn cfg_all(node: &Node) -> Map<String, Value> {
    node.app.store.read(|r| r.get(arcade_app::META, b"op_faucets")).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn save_cfg(node: &Node, all: &Map<String, Value>) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, b"op_faucets", &serde_json::to_vec(all).unwrap())).map_err(|e| e.to_string())
}

/// A chain's settings, with the defaults filled in.
#[derive(Clone, Debug, PartialEq)]
pub struct Cfg {
    pub on: bool,
    pub amount: u64,
    pub every: u64,
    pub per_day: u64,
    pub day_cap: u64,
    pub keep: u64,
    pub note: String,
}

impl Cfg {
    fn of(v: &Value) -> Cfg {
        Cfg {
            on: v["on"].as_bool().unwrap_or(false),
            amount: v["amount"].as_u64().unwrap_or(0),
            every: v["every"].as_u64().filter(|e| (EVERY_MIN..=EVERY_MAX).contains(e)).unwrap_or(EVERY),
            per_day: v["per_day"].as_u64().filter(|n| *n <= PER_DAY_MAX).unwrap_or(0),
            day_cap: v["day_cap"].as_u64().filter(|n| (1..=DAY_CAP_MAX).contains(n)).unwrap_or(DAY_CAP),
            keep: v["keep"].as_u64().unwrap_or(0),
            note: v["note"].as_str().unwrap_or("").to_string(),
        }
    }
    fn json(&self) -> Value {
        json!({"on": self.on, "amount": self.amount, "every": self.every, "per_day": self.per_day, "day_cap": self.day_cap, "keep": self.keep, "note": self.note})
    }
}

pub fn cfg(node: &Node, key: &str) -> Cfg {
    Cfg::of(&cfg_all(node).get(key).cloned().unwrap_or(json!({})))
}

/// Main-network coins have a price: the window says so before one is offered.
pub fn is_test(p: &ChainParams) -> bool {
    p.net == "test" || p.key.ends_with("test") || p.net.ends_with("test") || p.key.contains("regtest")
}

/// A whole number from the API: an integer, or a string of one.
fn num(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// The chains this arcade keeps itself (home and installed), as its operator could offer.
fn kept_chains(node: &Node) -> Vec<&'static ChainParams> {
    let mut all: Vec<&'static ChainParams> = vec![node.params];
    all.extend(node.extra.lock().unwrap().values().map(|r| r.params));
    all.retain(|p| !crate::borrow::is_borrowed(p.key));
    all
}

/// `faucet.op_set {chain, on?, amount?, every?, per_day?, day_cap?, keep?, note?}` (Admin).
pub fn set(node: &Node, req: &Value) -> Result<Value, String> {
    let key = req["chain"].as_str().map(str::trim).filter(|k| !k.is_empty()).ok_or("chain: which coin's faucet (dgbtest, doge, ...)")?;
    let p = node.chain_params(key).ok_or_else(|| format!("{key} is not installed here: a faucet pays from this arcade's own copy of the chain"))?;
    if crate::borrow::is_borrowed(p.key) {
        return Err(format!("{} is borrowed here: a faucet pays from this arcade's own copy of the chain", p.name));
    }
    let mut all = cfg_all(node);
    let mut c = all.get(p.key).cloned().unwrap_or(json!({}));
    if let Some(a) = req.get("amount").filter(|v| !v.is_null()) {
        let a = num(a).filter(|a| *a > 0 && *a <= MAX_SAT).ok_or("amount: satoshis of the coin one claim pays (100000000 is 1 coin)")?;
        c["amount"] = json!(a);
    }
    if let Some(e) = req.get("every").filter(|v| !v.is_null()) {
        let e = num(e).filter(|e| (EVERY_MIN..=EVERY_MAX).contains(e)).ok_or(format!("every: seconds one user waits between claims, {EVERY_MIN} to {EVERY_MAX}"))?;
        c["every"] = json!(e);
    }
    if let Some(n) = req.get("per_day").filter(|v| !v.is_null()) {
        c["per_day"] = json!(num(n).filter(|n| *n <= PER_DAY_MAX).ok_or(format!("per_day: claims one user may make in a day, 0 (no cap but `every`) to {PER_DAY_MAX}"))?);
    }
    if let Some(n) = req.get("day_cap").filter(|v| !v.is_null()) {
        c["day_cap"] = json!(num(n).filter(|n| (1..=DAY_CAP_MAX).contains(n)).ok_or(format!("day_cap: claims paid in all in a day, 1 to {DAY_CAP_MAX}"))?);
    }
    if let Some(k) = req.get("keep").filter(|v| !v.is_null()) {
        c["keep"] = json!(num(k).filter(|k| *k <= MAX_SAT).ok_or("keep: satoshis the wallet keeps for itself on this chain")?);
    }
    if let Some(n) = req.get("note").filter(|v| !v.is_null()) {
        let n = n.as_str().unwrap_or("").trim();
        if n.chars().count() > NOTE_MAX {
            return Err(format!("note: at most {NOTE_MAX} characters"));
        }
        c["note"] = json!(n);
    }
    if let Some(on) = req["on"].as_bool() {
        c["on"] = json!(on);
    }
    let parsed = Cfg::of(&c);
    if parsed.on && parsed.amount == 0 {
        return Err("set an amount before turning the faucet on".into());
    }
    if parsed.on && !node.app.has_wallet().unwrap_or(false) {
        return Err("this arcade has no wallet to pay claims from".into());
    }
    all.insert(p.key.to_string(), c);
    save_cfg(node, &all)?;
    let _ = node.app.event(
        "faucet",
        &format!(
            "{} faucet {}: {} {} a claim, one per user every {}{}, at most {} a day in all, keeping {} {}",
            p.name,
            if parsed.on { "on" } else { "off" },
            coins(parsed.amount),
            unit(p),
            wait_text(parsed.every),
            if parsed.per_day > 0 { format!(" and {} a day", parsed.per_day) } else { String::new() },
            parsed.day_cap,
            coins(parsed.keep),
            unit(p)
        ),
    );
    Ok(json!({"chain": p.key, "settings": parsed.json(), "test": is_test(p)}))
}

fn unit(p: &ChainParams) -> String {
    crate::explorer::unit(p).to_string()
}

fn coins(sat: u64) -> String {
    let s = format!("{:.8}", sat as f64 / 1e8);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn wait_text(s: u64) -> String {
    match s {
        s if s % 86_400 == 0 => format!("{} day{}", s / 86_400, if s == 86_400 { "" } else { "s" }),
        s if s % 3_600 == 0 => format!("{} hour{}", s / 3_600, if s == 3_600 { "" } else { "s" }),
        s => format!("{} minute{}", s.div_ceil(60), if s <= 60 { "" } else { "s" }),
    }
}

// ---- the log of claims paid (per chain) ----

/// A claim paid: when, the user's @handle, their node, the address, the amount and the transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct Paid {
    pub at: u64,
    pub tag: String,
    pub node: String,
    pub addr: String,
    pub amount: u64,
    pub txid: String,
}

fn log_key(key: &str) -> Vec<u8> {
    format!("op_faucet_log:{key}").into_bytes()
}

fn read_log(node: &Node, key: &str) -> Vec<Paid> {
    let v: Vec<Value> = node.app.store.read(|r| r.get(arcade_app::META, &log_key(key))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default();
    v.iter()
        .filter_map(|r| {
            Some(Paid {
                at: r[0].as_u64()?,
                tag: r[1].as_str()?.to_string(),
                node: r[2].as_str()?.to_string(),
                addr: r[3].as_str()?.to_string(),
                amount: r[4].as_u64()?,
                txid: r[5].as_str()?.to_string(),
            })
        })
        .collect()
}

fn write_log(node: &Node, key: &str, log: &[Paid]) {
    let v: Vec<Value> = log.iter().map(|p| json!([p.at, p.tag, p.node, p.addr, p.amount, p.txid])).collect();
    let _ = node.app.store.write(|w| w.put(arcade_app::META, &log_key(key), &serde_json::to_vec(&v).unwrap()));
}

fn prune(log: &mut Vec<Paid>, now: u64) {
    log.retain(|p| p.at + LOG_DAYS * 86_400 > now);
    if log.len() > LOG_MAX {
        let cut = log.len() - LOG_MAX;
        log.drain(..cut);
    }
}

fn same_day(a: u64, b: u64) -> bool {
    a / 86_400 == b / 86_400
}

/// Whether a claim by `tag` (from `node_id`, to `addr`) may be paid now under `c`, given the log: Ok, or
/// Err((why, when they may claim again; 0 when not about time)).
pub fn may_claim(c: &Cfg, log: &[Paid], tag: &str, node_id: &str, addr: &str, now: u64) -> Result<(), (String, u64)> {
    let tag = tag.to_lowercase();
    let today: Vec<&Paid> = log.iter().filter(|p| same_day(p.at, now)).collect();
    if today.len() as u64 >= c.day_cap {
        let tomorrow = (now / 86_400 + 1) * 86_400;
        return Err((format!("this faucet paid its {} claims for today", c.day_cap), tomorrow));
    }
    // The newest claim by the same user, node or address.
    let last = log.iter().filter(|p| p.tag.to_lowercase() == tag || p.node == node_id || p.addr == addr).map(|p| p.at).max();
    if let Some(at) = last {
        if at + c.every > now {
            return Err((format!("one claim every {} per user, node and address", wait_text(c.every)), at + c.every));
        }
    }
    if c.per_day > 0 {
        let mine = today.iter().filter(|p| p.tag.to_lowercase() == tag || p.node == node_id).count() as u64;
        if mine >= c.per_day {
            let tomorrow = (now / 86_400 + 1) * 86_400;
            return Err((format!("{} claim{} a day per user", c.per_day, if c.per_day == 1 { "" } else { "s" }), tomorrow));
        }
    }
    Ok(())
}

// ---- the paying side ----

/// The chain here, read from its own copy at its tip (or why not).
fn current(node: &Node, p: &ChainParams) -> Result<(), String> {
    if crate::borrow::is_borrowed(p.key) {
        return Err(format!("{} is borrowed on this arcade right now", p.name));
    }
    let c = p.chain_no;
    if node.chain.init_active(c) {
        return Err(format!("{} is still being installed on this arcade", p.name));
    }
    let tip = node.chain.tip(c).ok().flatten().map_or(0, |t| t.height);
    let best = node.chain.best_header(c).ok().flatten().and_then(|h| node.chain.header(c, &h).ok().flatten()).map_or(0, |r| r.height);
    if tip == 0 || crate::drivepace::lag_of(tip, best) > MAX_LAG {
        return Err(format!("this arcade's {} is catching up ({tip} of {best})", p.name));
    }
    Ok(())
}

/// What the wallet can spend on `p` (every address type; inscribed and frozen coins left out as a send leaves them),
/// read at most every 30 s for the hold and the windows (a big wallet's coins take a moment); `fresh`: read now.
fn spendable_cached(node: &Node, p: &ChainParams, fresh: bool) -> u64 {
    static C: Mutex<Option<std::collections::HashMap<String, (u64, u64)>>> = Mutex::new(None);
    let now = arcade_app::now();
    let k = format!("{}:{}", node.id_hex(), p.key);
    if !fresh {
        if let Some((at, v)) = C.lock().unwrap().get_or_insert_with(Default::default).get(&k) {
            if *at + 30 > now {
                return *v;
            }
        }
    }
    let v = spendable(node, p);
    C.lock().unwrap().get_or_insert_with(Default::default).insert(k, (now, v));
    v
}

fn spendable(node: &Node, p: &ChainParams) -> u64 {
    crate::coinctl::coins(node, Some(p.key), None, None, true)
        .ok()
        .and_then(|v| v["coins"].as_array().map(|a| a.iter().filter(|c| c["spendable"] == true).filter_map(|c| c["value"].as_u64()).sum()))
        .unwrap_or(0)
}

/// Claims this faucet can still pay today, as far as its settings and coins go (0: none). `fee` guessed per claim.
fn left_today(node: &Node, p: &ChainParams, c: &Cfg, now: u64) -> u64 {
    if !c.on || c.amount == 0 {
        return 0;
    }
    let paid = read_log(node, p.key).iter().filter(|x| same_day(x.at, now)).count() as u64;
    let by_cap = c.day_cap.saturating_sub(paid);
    let fee = fee_guess(p);
    let spare = spendable_cached(node, p, false).saturating_sub(c.keep);
    by_cap.min(spare / (c.amount + fee))
}

/// A generous fee for one plain payment (what a claim must leave room for besides the amount).
fn fee_guess(p: &ChainParams) -> u64 {
    crate::coinsend::ceiling_per_kb(p).max(100_000) / 2
}

/// A claim from linked arcade `peer` for `addr` on `p` (the `fc` question): `{txid, amount, next}` or why not.
pub fn answer(node: &Node, peer: &str, p: &'static ChainParams, addr: &str) -> Result<Value, String> {
    let c = cfg(node, p.key);
    if !c.on || c.amount == 0 {
        return Err(format!("this arcade offers no {} faucet", p.name));
    }
    let tag = crate::handlegate::proven(peer).ok_or("faucet claims are for arcade users: the claiming arcade's operator needs a published @handle (claim yours in the Wallet)")?;
    let addr = addr.trim();
    if addr.is_empty() || addr.len() > 120 {
        return Err("name the address to pay".into());
    }
    current(node, p)?;
    let _one = PAYING.lock().unwrap_or_else(|e| e.into_inner());
    let now = arcade_app::now();
    let mut log = read_log(node, p.key);
    prune(&mut log, now);
    if let Err((why, next)) = may_claim(&c, &log, &tag, peer, addr, now) {
        return Err(if next > 0 { format!("{why}: next claim {}", next_text(next, now)) } else { why });
    }
    // Built first, not sent: the fee is known, and the coins left must still cover what the operator keeps.
    let built = crate::coinsend::send(node, Some(p.key), addr, c.amount, None, None, true, false, &[])?;
    let fee = built["fee"].as_u64().unwrap_or(0);
    let have = spendable_cached(node, p, true);
    if have < c.amount + fee + c.keep {
        return Err(format!("this {} faucet is empty for now", p.name));
    }
    let sent = crate::coinsend::send(node, Some(p.key), addr, c.amount, None, None, true, true, &[])?;
    let txid = sent["txid"].as_str().unwrap_or("").to_string();
    if txid.is_empty() {
        return Err("the payment wasn't sent".into());
    }
    log.push(Paid { at: now, tag: tag.clone(), node: peer.to_string(), addr: addr.to_string(), amount: c.amount, txid: txid.clone() });
    write_log(node, p.key, &log);
    let _ = node.app.event("faucet", &format!("{} faucet: paid @{tag} {} {} at {addr} in {txid}", p.name, coins(c.amount), unit(p)));
    Ok(json!({"txid": txid, "amount": c.amount, "chain": p.key, "next": now + c.every, "tag": tag}))
}

fn next_text(at: u64, now: u64) -> String {
    let s = at.saturating_sub(now);
    if s < 90 {
        "in a minute".into()
    } else if s < 5_400 {
        format!("in {} minutes", s.div_ceil(60))
    } else if s < 2 * 86_400 {
        format!("in {} hours", s.div_ceil(3_600))
    } else {
        format!("in {} days", s.div_ceil(86_400))
    }
}

/// The `fc` part of this arcade's hold for chain `p`: its offer while it can pay one (None: no offer).
pub fn hold_part(node: &Node, p: &ChainParams) -> Option<Value> {
    let c = cfg(node, p.key);
    if !c.on || c.amount == 0 || current(node, p).is_err() || !node.app.has_wallet().unwrap_or(false) {
        return None;
    }
    let left = left_today(node, p, &c, arcade_app::now());
    Some(json!({"a": c.amount, "e": c.every, "u": c.per_day, "l": left, "n": c.note}))
}

/// Another arcade's `fc` hold part as kept: its fields only, each in its form and size.
pub fn clean(v: &Value) -> Option<Value> {
    let a = v["a"].as_u64().filter(|a| *a > 0)?;
    let e = v["e"].as_u64().filter(|e| (EVERY_MIN..=EVERY_MAX).contains(e))?;
    let u = v["u"].as_u64().filter(|u| *u <= PER_DAY_MAX).unwrap_or(0);
    let l = v["l"].as_u64().filter(|l| *l <= DAY_CAP_MAX).unwrap_or(0);
    let n: String = v["n"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(NOTE_MAX).collect();
    Some(json!({"a": a, "e": e, "u": u, "l": l, "n": n}))
}

// ---- the claiming side ----

fn mine_key() -> &'static [u8] {
    b"my_faucet_claims"
}

fn my_claims(node: &Node) -> Map<String, Value> {
    node.app.store.read(|r| r.get(arcade_app::META, mine_key())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn note_mine(node: &Node, k: &str, v: Value) {
    let mut m = my_claims(node);
    m.insert(k.to_string(), v);
    // (Kept small: the newest 200.)
    if m.len() > 200 {
        let mut by_at: Vec<(u64, String)> = m.iter().map(|(k, v)| (v["at"].as_u64().unwrap_or(0), k.clone())).collect();
        by_at.sort();
        for (_, k) in by_at.into_iter().take(m.len() - 200) {
            m.remove(&k);
        }
    }
    let _ = node.app.store.write(|w| w.put(arcade_app::META, mine_key(), &serde_json::to_vec(&m).unwrap()));
}

fn label(id: &str) -> String {
    crate::meshview::tag_of(id).map(|t| format!("@{t}")).unwrap_or_else(|| format!("arcade {}", &id[..id.len().min(8)]))
}

/// `faucet.offers {chain?}` (Read): the faucets on the mesh (and this arcade's own), per chain, with this user's last
/// claim from each and when they may claim again.
pub fn offers(node: &Node, req: &Value) -> Result<Value, String> {
    let only = req["chain"].as_str().map(str::trim).filter(|k| !k.is_empty());
    let only_p = match only {
        Some(k) => Some(crate::chains::find(k).ok_or_else(|| format!("unknown chain {k}"))?),
        None => None,
    };
    let now = arcade_app::now();
    let me = node.id_hex();
    let mine = my_claims(node);
    let mut rows = Vec::new();
    let holds: Vec<(String, u64, Value)> = node.holds.lock().unwrap().iter().filter(|(_, (at, _))| *at + 600 >= now).map(|(id, (at, v))| (id.clone(), *at, v.clone())).collect();
    for (id, _, v) in holds {
        let Some(chains) = v.as_object() else { continue };
        for (net, ch) in chains {
            let Some(fc) = ch.get("fc").filter(|f| f.is_object()) else { continue };
            let Some(p) = arcade_chain::params::by_net(net) else { continue };
            if only_p.is_some_and(|o| o.key != p.key) {
                continue;
            }
            let last = mine.get(&format!("{id}:{}", p.key)).cloned().unwrap_or(Value::Null);
            let next = last["next"].as_u64().filter(|n| *n > now);
            rows.push(json!({
                "node": id, "by": label(&id), "chain": p.key, "name": p.name, "unit": unit(p), "test": is_test(p),
                "amount": fc["a"], "every": fc["e"], "per_day": fc["u"], "left": fc["l"], "note": fc["n"],
                "linked": crate::shares::is_linked(node, &id), "last": last, "next": next,
            }));
        }
    }
    // This arcade's own (not claimable from here: shown so its operator sees what the mesh sees).
    for p in kept_chains(node) {
        if only_p.is_some_and(|o| o.key != p.key) {
            continue;
        }
        if let Some(fc) = hold_part(node, p) {
            rows.push(json!({"node": me, "by": "this arcade", "own": true, "chain": p.key, "name": p.name, "unit": unit(p), "test": is_test(p),
                "amount": fc["a"], "every": fc["e"], "per_day": fc["u"], "left": fc["l"], "note": fc["n"]}));
        }
    }
    rows.sort_by(|a, b| {
        (a["own"] == true, a["chain"].as_str(), b["left"].as_u64()).cmp(&(b["own"] == true, b["chain"].as_str(), a["left"].as_u64()))
    });
    Ok(json!({"offers": rows, "have_handle": crate::handlegate::have_handle(node), "handle_note": crate::handlegate::NEED}))
}

/// `faucet.claim {chain, node, address?}` (Wallet): claim from that arcade's faucet, to `address` or this wallet's
/// Legacy address on the chain (any wallet can receive there).
pub fn claim(node: &Node, req: &Value) -> Result<Value, String> {
    let key = req["chain"].as_str().map(str::trim).filter(|k| !k.is_empty()).ok_or("chain: which coin")?;
    let p = crate::chains::find(key).ok_or_else(|| format!("unknown chain {key}"))?;
    let id = req["node"].as_str().map(str::trim).filter(|n| crate::udpsvc::is_hex(n, 64)).ok_or("node: the faucet arcade's node id")?;
    if id == node.id_hex() {
        return Err("that's this arcade's own faucet".into());
    }
    if !crate::handlegate::have_handle(node) {
        return Err("faucets pay arcade users: claim your @handle in the Wallet first".into());
    }
    let addr = match req["address"].as_str().map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => a.to_string(),
        None => node.app.tag_key(p, 0).map_err(|e| format!("no wallet address on {}: {e}", p.name))?.0.address,
    };
    if !crate::shares::is_linked(node, id) {
        crate::udpsvc::want(id);
        return Err(format!("linking to {}'s arcade first: try again in a minute", label(id)));
    }
    let q = json!({"net": p.net, "what": "fc", "arg": addr});
    let r = crate::shares::ask_linked(id, q)?;
    let now = arcade_app::now();
    let txid = r["txid"].as_str().unwrap_or("").to_string();
    let amount = r["amount"].as_u64().unwrap_or(0);
    let next = r["next"].as_u64().unwrap_or(now);
    note_mine(node, &format!("{id}:{}", p.key), json!({"at": now, "txid": txid, "amount": amount, "address": addr, "next": next}));
    let _ = node.app.event("faucet", &format!("claimed {} {} from {}'s {} faucet at {addr} in {txid}", coins(amount), unit(p), label(id), p.name));
    Ok(json!({"txid": txid, "amount": amount, "address": addr, "chain": p.key, "next": next, "from": label(id)}))
}

/// `faucet.op {chain?}` (Read): this arcade's faucet settings per chain it keeps, what it can pay, and its latest claims.
pub fn op(node: &Node, req: &Value) -> Result<Value, String> {
    let only = req["chain"].as_str().map(str::trim).filter(|k| !k.is_empty());
    let now = arcade_app::now();
    let mut rows = Vec::new();
    for p in kept_chains(node) {
        if only.is_some_and(|o| o != p.key) {
            continue;
        }
        let c = cfg(node, p.key);
        let mut log = read_log(node, p.key);
        prune(&mut log, now);
        let today = log.iter().filter(|x| same_day(x.at, now)).count();
        let recent: Vec<Value> = log.iter().rev().take(20).map(|x| json!({"at": x.at, "tag": x.tag, "address": x.addr, "amount": x.amount, "txid": x.txid})).collect();
        rows.push(json!({
            "chain": p.key, "name": p.name, "unit": unit(p), "test": is_test(p), "settings": c.json(),
            "ready": current(node, p).err().map_or(json!(true), |e| json!(e)),
            "spendable": spendable_cached(node, p, false), "left_today": left_today(node, p, &c, now), "paid_today": today, "recent": recent,
            "offered": hold_part(node, p).is_some(),
        }));
    }
    Ok(json!({"chains": rows, "have_wallet": node.app.has_wallet().unwrap_or(false), "defaults": {"every": EVERY, "day_cap": DAY_CAP}}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paid(at: u64, tag: &str, node: &str, addr: &str) -> Paid {
        Paid { at, tag: tag.into(), node: node.into(), addr: addr.into(), amount: 1, txid: "t".into() }
    }

    fn cfg_hourly() -> Cfg {
        Cfg::of(&json!({"on": true, "amount": 100}))
    }

    #[test]
    fn defaults_are_hourly_and_off() {
        let c = Cfg::of(&json!({}));
        assert!(!c.on);
        assert_eq!((c.every, c.day_cap, c.per_day, c.keep), (EVERY, DAY_CAP, 0, 0));
        // Out-of-range values fall back to the defaults.
        let c = Cfg::of(&json!({"every": 5, "day_cap": 0, "per_day": 5000}));
        assert_eq!((c.every, c.day_cap, c.per_day), (EVERY, DAY_CAP, 0));
    }

    #[test]
    fn once_an_hour_per_user_node_and_address() {
        let c = cfg_hourly();
        let now = 1_000_000;
        let log = vec![paid(now - 100, "Alice", "n1", "a1")];
        // Same handle (any case), other node and address: waits.
        let e = may_claim(&c, &log, "alice", "n2", "a2", now).unwrap_err();
        assert_eq!(e.1, now - 100 + EVERY);
        // Same node, other handle; same address, other handle: waits too.
        assert!(may_claim(&c, &log, "bob", "n1", "a2", now).is_err());
        assert!(may_claim(&c, &log, "bob", "n2", "a1", now).is_err());
        // Someone else entirely: paid.
        assert!(may_claim(&c, &log, "bob", "n2", "a2", now).is_ok());
        // An hour later: alice again.
        assert!(may_claim(&c, &log, "alice", "n1", "a1", now - 100 + EVERY).is_ok());
    }

    #[test]
    fn day_caps() {
        let mut c = cfg_hourly();
        c.every = 60;
        c.per_day = 2;
        let day = 86_400 * 100;
        let log = vec![paid(day + 10, "alice", "n1", "a1"), paid(day + 200, "alice", "n1", "a2")];
        let e = may_claim(&c, &log, "alice", "n1", "a3", day + 1_000).unwrap_err();
        assert_eq!(e.1, day + 86_400);
        // The next day the count starts again.
        assert!(may_claim(&c, &log, "alice", "n1", "a3", day + 86_400 + 5).is_ok());
        // The faucet's own cap for everyone.
        c.per_day = 0;
        c.day_cap = 2;
        assert!(may_claim(&c, &log, "bob", "n2", "b1", day + 1_000).unwrap_err().0.contains("for today"));
    }

    #[test]
    fn hold_part_cleaned() {
        let v = clean(&json!({"a": 5, "e": 3600, "u": 0, "l": 7, "n": "hi\u{7}", "x": "dropped"})).unwrap();
        assert_eq!(v, json!({"a": 5, "e": 3600, "u": 0, "l": 7, "n": "hi"}));
        assert!(clean(&json!({"a": 0, "e": 3600})).is_none());
        assert!(clean(&json!({"a": 5, "e": 1})).is_none());
    }

    #[test]
    fn wait_texts() {
        assert_eq!(wait_text(3_600), "1 hour");
        assert_eq!(wait_text(7_200), "2 hours");
        assert_eq!(wait_text(1_800), "30 minutes");
        assert_eq!(wait_text(86_400), "1 day");
        assert_eq!(coins(150_000_000), "1.5");
        assert_eq!(coins(100_000_000), "1");
    }
}
