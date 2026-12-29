//! Operator faucets (2026-12-22): an arcade's operator offers coins of any chain this arcade keeps, main or test, to
//! other arcade users, with limits the operator sets per chain.
//!
//! **Who may claim.** An arcade user: the claim comes over a mesh link from an arcade whose operator has a proven
//! @handle (crate::handlegate: its `op me` proof, checked every minute). The limits count per @handle, per address and
//! per node. A @handle costs little, so one person may hold several and claim with each: `day_cap` is what bounds a day.
//!
//! **The operator's settings** (`faucet.op_set`, Options → Faucets), one set per chain:
//!   on        offered or not (off until turned on)
//!   amount    what one claim pays (satoshis of the chain's coin)
//!   every     how long one user waits between claims (seconds: one hour unless set, 1 minute to 30 days)
//!   per_day   claims one user may make in a UTC day (0: only `every` limits them)
//!   day_cap   claims paid in all in a UTC day (100 unless set)
//!   keep      what the wallet keeps for itself on that chain: no claim is paid below it
//!   note      a short line shown with the offer
//!   account   (kept by itself) the account in use when it was turned on: claims are paid from that one only
//!
//! **The offer** goes out in the arcade's signed hold (crate::shares::hold_frame), per chain: `fc: {a, e, u, l, n}`
//! (amount, every, per_day, claims left today, note), so every arcade on the mesh can list it. It is only offered
//! while the chain here is at its tip, not borrowed, and the wallet can pay a claim.
//!
//! **A claim** is a mesh question `sh q {what: "fc", net, arg: address}` to the faucet's arcade (crate::shares::answer),
//! answered with `{txid, amount, next}` or why not (`next`: when this user may claim again). The paying arcade checks
//! everything itself: its settings, the asker's proven handle, the limits, its coins. Payments leave coins that carry
//! inscriptions alone (crate::coinsend sends through crate::ordsafe).
//!
//! **What the claiming side is told is the faucet's word**: its name shows only while its @handle is proven here, and
//! a claim counts as sent once the transaction it named is seen here paying the address.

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
const DAY_CAP_MAX: u64 = LOG_MAX as u64;
const PER_DAY_MAX: u64 = 1_000;
const NOTE_MAX: usize = 140;
/// The most an amount or reserve may be: 100 billion coins (Dogecoin's supply is below it).
const MAX_SAT: u64 = 100_000_000_000 * 100_000_000;
/// Claims kept in the log per chain, and for how long. One a limit still needs is never dropped for room: with the log
/// full of those, the faucet pays no more until the oldest is past ([`make_room`]).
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
    /// The account that turned it on and pays; None in settings from before faucets named one.
    pub account: Option<String>,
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
            account: v["account"].as_str().map(str::to_string),
        }
    }
    fn json(&self) -> Value {
        json!({"on": self.on, "amount": self.amount, "every": self.every, "per_day": self.per_day, "day_cap": self.day_cap, "keep": self.keep, "note": self.note, "account": self.account})
    }
}

pub fn cfg(node: &Node, key: &str) -> Cfg {
    Cfg::of(&cfg_all(node).get(key).cloned().unwrap_or(json!({})))
}

/// Why faucet `c` pays nothing now though it is on: another account than its own is in use (None: it may pay). Settings
/// from before faucets named their account are the only account's, and with several nobody can tell whose they are.
fn not_its_account(node: &Node, c: &Cfg) -> Option<String> {
    let of = match &c.account {
        Some(id) => id.clone(),
        None if crate::accountsvc::ids(node).is_empty() => String::new(),
        None => return Some("it doesn't say which account pays its claims: use the account that should, and turn it on again".into()),
    };
    if of == node.app.active_account() {
        return None;
    }
    let who = if of.is_empty() { "this arcade's own wallet".to_string() } else { format!("account {of}") };
    Some(format!("its claims are paid by {who}, and another account is in use now: switch to that one, or turn the faucet off and on again to pay from this one"))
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

/// Whether `faucet.op_set` with `req` may come over an API key: always for test coins; for coins with a price only what
/// can't pay anyone more (turning the faucet off, its note).
pub fn key_may_set(node: &Node, req: &Value) -> bool {
    let p = req["chain"].as_str().and_then(|k| node.chain_params(k.trim()));
    let given = |k: &str| req.get(k).is_some_and(|v| !v.is_null());
    p.is_some_and(is_test) || !(given("on") && req["on"] != false || ["amount", "every", "per_day", "day_cap", "keep"].into_iter().any(given))
}

/// `faucet.op_set {chain, on?, amount?, every?, per_day?, day_cap?, keep?, note?}` (Admin; [`key_may_set`] over an API key).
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
        let was = cfg(node, p.key);
        if on && was.on && was.account.is_some() {
            // Saved again from another account: that doesn't change who pays.
            if let Some(why) = not_its_account(node, &was) {
                return Err(format!("nothing was changed: {why}"));
            }
        }
        if on {
            c["account"] = json!(node.app.active_account());
        }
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

fn write_log(node: &Node, key: &str, log: &[Paid]) -> Result<(), String> {
    let v: Vec<Value> = log.iter().map(|p| json!([p.at, p.tag, p.node, p.addr, p.amount, p.txid])).collect();
    node.app.store.write(|w| w.put(arcade_app::META, &log_key(key), &serde_json::to_vec(&v).unwrap())).map_err(|e| e.to_string())
}

/// Drop what is too old, then the oldest claims no limit of `c` needs any more, so one more fits in the log. Err (when
/// there is room again): every claim in it still counts for one.
fn make_room(log: &mut Vec<Paid>, c: &Cfg, now: u64) -> Result<(), u64> {
    log.retain(|p| p.at + LOG_DAYS * 86_400 > now);
    let needed_to = |p: &Paid| (p.at + c.every).max((p.at / 86_400 + 1) * 86_400);
    while log.len() >= LOG_MAX {
        match log.iter().position(|p| needed_to(p) <= now) {
            Some(i) => {
                log.remove(i);
            }
            None => return Err(log.iter().map(needed_to).min().unwrap_or(now)),
        }
    }
    Ok(())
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
    let k = format!("{}:{}:{}", node.id_hex(), p.key, node.app.active_account());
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
    if not_its_account(node, &c).is_some() {
        return Err(format!("this arcade's {} faucet is paused", p.name));
    }
    let tag = crate::handlegate::proven(peer).ok_or("faucet claims are for arcade users: the claiming arcade's operator needs a published @handle (claim yours in the Wallet)")?;
    // An address, not a @name: and one address in one form, whatever way it was written (the limit per address).
    let addr = Some(addr.trim()).filter(|a| a.len() <= 120).and_then(|a| arcade_ledger::address::script_for_address(p, a));
    let addr = &addr.and_then(|s| arcade_ledger::address::wallet_address_of(&s, p)).ok_or_else(|| format!("name the {} address to pay", p.name))?;
    current(node, p)?;
    let _one = PAYING.lock().unwrap_or_else(|e| e.into_inner());
    // Again: the account in use may have changed while this claim waited for the one before it.
    if not_its_account(node, &cfg(node, p.key)).is_some() {
        return Err(format!("this arcade's {} faucet is paused", p.name));
    }
    let now = arcade_app::now();
    let mut log = read_log(node, p.key);
    if let Err((why, next)) = may_claim(&c, &log, &tag, peer, addr, now) {
        return Err(if next > 0 { format!("{why}: next claim {}", next_text(next, now)) } else { why });
    }
    if let Err(next) = make_room(&mut log, &c, now) {
        return Err(format!("this faucet paid as many claims as it can keep count of: next claim {}", next_text(next, now)));
    }
    // Built first, not sent: the fee is known, and the coins left must still cover what the operator keeps.
    let built = crate::coinsend::send(node, Some(p.key), addr, c.amount, None, None, true, false, &[])?;
    // Nobody reads this payment's warning before it goes: one that says a coin couldn't be checked for an inscription, or
    // that arcades disagree about it, isn't sent.
    if unchecked(&built["caution"]) {
        return Err(format!("this {} faucet can't pay right now: it couldn't check that its coins carry no inscription", p.name));
    }
    let coins_checked = spends(p, &built).ok_or("the payment couldn't be read back")?;
    let fee = built["fee"].as_u64().unwrap_or(0);
    let have = spendable_cached(node, p, true);
    if have < c.amount + fee + c.keep {
        return Err(format!("this {} faucet is empty for now", p.name));
    }
    // Written down before it is paid: a claim that can't be written down isn't paid (the limits would forget it).
    log.push(Paid { at: now, tag: tag.clone(), node: peer.to_string(), addr: addr.to_string(), amount: c.amount, txid: String::new() });
    write_log(node, p.key, &log)?;
    // Exactly the coins checked above: a coin that came in since isn't spent in their place.
    let sent = crate::coinsend::send(node, Some(p.key), addr, c.amount, None, None, true, true, &coins_checked);
    let txid = sent.as_ref().ok().and_then(|s| s["txid"].as_str()).unwrap_or("").to_string();
    if txid.is_empty() {
        log.pop();
        let _ = write_log(node, p.key, &log);
        return Err(sent.err().unwrap_or_else(|| "the payment wasn't sent".into()));
    }
    if let Some(l) = log.last_mut() {
        l.txid = txid.clone();
    }
    let _ = write_log(node, p.key, &log);
    let _ = node.app.event("faucet", &format!("{} faucet: paid @{tag} {} {} at {addr} in {txid}", p.name, coins(c.amount), unit(p)));
    Ok(json!({"txid": txid, "amount": c.amount, "chain": p.key, "next": now + c.every, "tag": tag}))
}

/// Whether a send's caution is one its owner should read first (grey: not checked; red: arcades disagree).
fn unchecked(caution: &Value) -> bool {
    matches!(caution["level"].as_str(), Some("grey" | "red"))
}

/// The coins a built payment spends (None: it can't be read, or spends none).
fn spends(p: &ChainParams, built: &Value) -> Option<Vec<arcade_chain::OutPoint>> {
    let raw = hex::decode(built["hex"].as_str()?).ok()?;
    let tx = arcade_chain::Tx::parse_with(&raw, &p.format).ok()?;
    Some(tx.inputs.iter().map(|i| i.prevout).collect::<Vec<_>>()).filter(|v| !v.is_empty())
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
    if !c.on || c.amount == 0 || not_its_account(node, &c).is_some() || current(node, p).is_err() || !node.app.has_wallet().unwrap_or(false) {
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

/// The faucet's operator: its @handle once proven here (what an arcade merely says of itself is anybody's to say).
fn label(id: &str) -> String {
    crate::handlegate::proven(id).map(|t| format!("@{t}")).unwrap_or_else(|| format!("arcade {}", &id[..id.len().min(8)]))
}

/// What transaction `t` pays `script`, in all.
fn pays(t: &arcade_chain::Tx, script: &[u8]) -> u64 {
    t.outputs.iter().filter(|o| o.script_pubkey == script).map(|o| o.value).sum()
}

/// What a claim's transaction, as this arcade sees it on the chain or waiting for a block, pays `addr` (None: not seen).
fn seen_paying(node: &Node, p: &ChainParams, txid: &str, addr: &str) -> Option<u64> {
    let script = arcade_ledger::address::script_for_address(p, addr)?;
    let t = crate::swaps::tx_of(node, p, &arcade_chain::Hash256::from_hex(txid).ok()?)?;
    Some(pays(&t, &script)).filter(|v| *v > 0)
}

/// How long a claim's transaction is looked for.
const LOOK_FOR: u64 = 86_400;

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
    let mut mine = my_claims(node);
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
            let k = format!("{id}:{}", p.key);
            let mut last = mine.get(&k).cloned().unwrap_or(Value::Null);
            // A claim whose transaction wasn't seen yet: look again (the chain asked about only).
            if only_p.is_some() && last.is_object() && last["seen"].is_null() && last["at"].as_u64().is_some_and(|at| now < at + LOOK_FOR) {
                if let Some(v) = seen_paying(node, p, last["txid"].as_str().unwrap_or(""), last["address"].as_str().unwrap_or("")) {
                    last["seen"] = json!(v);
                    note_mine(node, &k, last.clone());
                    mine.insert(k, last.clone());
                }
            }
            let next = last["next"].as_u64().filter(|n| *n > now);
            rows.push(json!({
                "node": id, "by": label(&id), "proven": crate::handlegate::proven(&id).is_some(), "chain": p.key, "name": p.name, "unit": unit(p), "test": is_test(p),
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
/// Legacy address on the chain (any wallet can receive there). The answer is the faucet's word; `seen`: what its
/// transaction pays the address, once this arcade sees it (null until then: faucet.offers looks again).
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
    let txid = r["txid"].as_str().filter(|t| crate::udpsvc::is_hex(t, 64)).ok_or_else(|| format!("{} named no transaction", label(id)))?.to_string();
    let amount = r["amount"].as_u64().unwrap_or(0).min(MAX_SAT);
    let next = r["next"].as_u64().unwrap_or(now).clamp(now, now + EVERY_MAX);
    let seen = seen_paying(node, p, &txid, &addr);
    note_mine(node, &format!("{id}:{}", p.key), json!({"at": now, "txid": txid, "amount": amount, "address": addr, "next": next, "seen": seen}));
    let _ = node.app.event("faucet", &match seen {
        Some(v) => format!("claimed {} {} from {}'s {} faucet at {addr} in {txid}", coins(v), unit(p), label(id), p.name),
        None => format!("claimed from {}'s {} faucet at {addr}: it says it sent {} {} in {txid} (not seen here yet)", label(id), p.name, coins(amount), unit(p)),
    });
    Ok(json!({"txid": txid, "amount": amount, "address": addr, "chain": p.key, "next": next, "from": label(id), "seen": seen}))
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
        let log = read_log(node, p.key);
        let today = log.iter().filter(|x| same_day(x.at, now)).count();
        let recent: Vec<Value> = log.iter().rev().take(20).map(|x| json!({"at": x.at, "tag": x.tag, "address": x.addr, "amount": x.amount, "txid": x.txid})).collect();
        rows.push(json!({
            "chain": p.key, "name": p.name, "unit": unit(p), "test": is_test(p), "settings": c.json(),
            "ready": not_its_account(node, &c).filter(|_| c.on).or_else(|| current(node, p).err()).map_or(json!(true), |e| json!(e)),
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

    /// Claims are paid by the account that turned the faucet on: with another in use it pauses, and says why. Settings
    /// from before that go on when there is one account, and wait to be turned on again when there are several.
    #[test]
    fn a_faucet_pays_from_the_account_that_turned_it_on() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        let app = &node.app;
        app.create_wallet(None).unwrap();
        let key = t.p.key;
        let mut all = Map::new();
        all.insert(key.into(), json!({"on": true, "amount": 100}));
        save_cfg(node, &all).unwrap();
        assert_eq!(not_its_account(node, &cfg(node, key)), None, "one account: its own");
        app.set_active_account("b").unwrap();
        app.create_wallet(Some("legal winner thank year wave sausage worth useful legal winner thank yellow")).unwrap();
        app.set_active_account("").unwrap();
        app.store.write(|w| w.put(arcade_app::META, b"accounts", json!([{"id": "b"}]).to_string().as_bytes())).unwrap();
        assert!(not_its_account(node, &cfg(node, key)).unwrap().contains("turn it on again"));
        let on = json!({"chain": key, "on": true, "amount": 100});
        set(node, &on).unwrap();
        assert_eq!(cfg(node, key).account.as_deref(), Some(""));
        assert!(!answer(node, "peer", t.p, "x").unwrap_err().contains("paused"));
        app.set_active_account("b").unwrap();
        assert!(answer(node, "peer", t.p, "x").unwrap_err().contains("paused"));
        assert!(op(node, &json!({"chain": key})).unwrap()["chains"][0]["ready"].as_str().unwrap().contains("this arcade's own wallet"));
        // Saving it from there changes nothing; off and on again does.
        assert!(set(node, &on).unwrap_err().contains("nothing was changed"));
        assert_eq!(cfg(node, key).account.as_deref(), Some(""));
        set(node, &json!({"chain": key, "on": false})).unwrap();
        set(node, &on).unwrap();
        assert_eq!((cfg(node, key).account.as_deref(), not_its_account(node, &cfg(node, key))), (Some("b"), None));
    }

    #[test]
    fn a_payment_nobody_could_check_is_not_sent() {
        for (level, stop) in [("grey", true), ("red", true), ("yellow", false)] {
            assert_eq!(unchecked(&json!({"level": level, "note": ""})), stop);
        }
        assert!(!unchecked(&Value::Null));
    }

    /// The payment sent is held to the coins of the one that was checked.
    #[test]
    fn the_checked_coins_are_read_back() {
        let p = crate::chains::find("doge").unwrap();
        // Version, one input (coin 1111..:2, no script), one output (5 to OP_TRUE), lock time.
        let raw = format!("0100000001{}0200000000ffffffff0105000000000000000151{}", "11".repeat(32), "00000000");
        let got = spends(p, &json!({"hex": raw})).unwrap();
        assert_eq!(got, vec![arcade_chain::OutPoint { txid: arcade_chain::Hash256([0x11; 32]), vout: 2 }]);
        assert!(spends(p, &json!({"hex": "00"})).is_none() && spends(p, &json!({})).is_none());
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

    /// The log keeps every claim a limit still needs: with it full of those, no more is paid.
    #[test]
    fn a_full_log_forgets_no_limit() {
        let mut c = cfg_hourly();
        let day = 86_400 * 100;
        let full = |at: u64| -> Vec<Paid> { (0..LOG_MAX).map(|i| paid(at + i as u64, &format!("u{i}"), &format!("n{i}"), &format!("a{i}"))).collect() };
        // All of today: the day's cap must see each one.
        let mut log = full(day);
        assert_eq!(make_room(&mut log, &c, day + 50_000), Err(day + 86_400));
        assert_eq!(log.len(), LOG_MAX);
        c.day_cap = DAY_CAP_MAX;
        assert!(may_claim(&c, &log, "new", "n", "a", day + 50_000).is_err());
        // The next day the oldest makes room.
        assert_eq!(make_room(&mut log, &c, day + 90_000), Ok(()));
        assert_eq!(log.len(), LOG_MAX - 1);
        // A week between claims: a claim of three days ago is still needed.
        c.every = 7 * 86_400;
        let mut log = full(day);
        assert_eq!(make_room(&mut log, &c, day + 3 * 86_400), Err(day + 7 * 86_400));
        // Room to spare: nothing is dropped but what is a month old.
        let mut log = vec![paid(day, "a", "n", "x"), paid(day + 40 * 86_400, "b", "m", "y")];
        assert_eq!(make_room(&mut log, &c, day + 40 * 86_400), Ok(()));
        assert_eq!(log.len(), 1);
        assert_eq!(Cfg::of(&json!({"day_cap": DAY_CAP_MAX + 1})).day_cap, DAY_CAP);
    }

    /// A faucet shows under a @handle only once it is proven, whatever its `op me` said.
    #[test]
    fn an_unproven_handle_is_not_shown() {
        let id = "fa".repeat(32);
        crate::meshview::on_op_me(&id, &json!({"tag": "wellknown"}));
        assert_eq!(label(&id), "arcade fafafafa");
        crate::handlegate::set_proven(&id, "radish");
        assert_eq!(label(&id), "@radish");
        crate::meshview::forget(&id);
    }

    #[test]
    fn a_claim_is_seen_by_what_it_pays() {
        use arcade_chain::{Hash256, Tx, TxOut};
        let out = |value: u64, s: u8| TxOut { value, script_pubkey: vec![s] };
        let t = Tx { version: 1, time: None, lock_time: 0, txid: Hash256([1; 32]), raw: vec![], hogex: false, inputs: vec![], outputs: vec![out(5, 1), out(7, 2), out(6, 1)] };
        assert_eq!(pays(&t, &[1]), 11);
        assert_eq!(pays(&t, &[3]), 0);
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
