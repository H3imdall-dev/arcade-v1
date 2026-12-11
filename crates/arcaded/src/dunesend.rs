//! Sending dunes from this arcade's wallet (`dunes.send`, docs/DUNES.md).
//!
//! The layout of dunes-cli's `sendDuneMulti`: output 0 the dunestone (`OP_RETURN "D"`, value 0), output 1 this
//! wallet's own address (POSTAGE), which the dunestone's pointer names, so every dune the inputs bring that isn't sent
//! (the rest of this one, any other dune on the same coins) comes back there; then one output per recipient
//! (POSTAGE each), each named by an edict for its amount; the DOGE change last. The coins holding the dune go first;
//! clean coins (crate::swaps::coins: no inscription, no dunes) pay the fee.
//!
//! Before anything is signed for sending, the dunestone built is read back with the index's own parser, and the
//! transaction's allocation worked out with the index's own rules (arcade_ledger::dunes::apply) over the coins it
//! spends: it must not be a cenotaph, nothing may burn, and every recipient must get exactly its amount.
//!
//! From the wallet's key 0 on Dogecoin, kept here with its Dunes index read past every coin spent.
//!
//! Review of PR 105 (2026-12-07): the dunestone must fit what Dogecoin nodes relay ([`MAX_OP_RETURN_RELAY`]; a send
//! to 20 recipients was signed, called sent, and relayed by nobody); the outputs' scripts are checked too, not only
//! their amounts ([`check_layout`]); a coin frozen in coin control is not spent; a coin left out is named with why
//! ([`LeftOut`]); and a retry with the same `client_ref` answers the first send (crate::receipts).

use crate::node::Node;
use crate::swaps::{build, coins, p2pkh_of, pool_spender, wallet_key};
use arcade_chain::params::ChainParams;
use arcade_chain::OutPoint;
use arcade_ledger::dunes;
use arcade_wallet::tx::{TxOutSpec, Utxo};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// What each dune output carries in DOGE (dunes-cli's 100,000 sat, 0.001 DOGE: Dogecoin's hard dust limit). The
/// Dogecoin family's soft-dust fee (0.01 per output under 0.01) is added by the builder.
pub const POSTAGE: u64 = 100_000;
/// Most recipients in one send, whatever their amounts (fewer fit when the amounts are long: [`fits`]).
pub const MOST: usize = 20;
/// The biggest OP_RETURN output script Dogecoin nodes relay (Dogecoin Core 1.14 policy, `MAX_OP_RETURN_RELAY`: the
/// whole scriptPubKey, the OP_RETURN and push opcodes included). A transaction whose dunestone is bigger is taken by
/// this arcade's own pool and by no peer.
pub const MAX_OP_RETURN_RELAY: usize = 83;

/// How many of `edicts`, from the first, fit a dunestone Dogecoin nodes relay (with the pointer [`send`] writes).
pub fn fits(edicts: &[(u128, u128, u32)]) -> usize {
    (0..=edicts.len()).rev().find(|k| dunes::transfer_script(&edicts[..*k], Some(1)).len() <= MAX_OP_RETURN_RELAY).unwrap_or(0)
}

/// Why a send's dunestone can't go out (None: it can): its script is over what nodes relay.
pub fn too_big(edicts: &[(u128, u128, u32)]) -> Option<String> {
    let len = dunes::transfer_script(edicts, Some(1)).len();
    if len <= MAX_OP_RETURN_RELAY {
        return None;
    }
    let n = fits(edicts);
    Some(format!(
        "a send to these {} recipients needs a dunestone of {len} bytes, and Dogecoin nodes relay at most {MAX_OP_RETURN_RELAY}: it would never reach a block. With these amounts the first {n} fit in one send; send the others in another. Nothing sent",
        edicts.len()
    ))
}

/// Why one of the wallet's coins holding the dune is not spent by a send.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LeftOut {
    Waiting,
    Unread,
    Frozen,
    Inscription,
    MaybeInscription,
}

impl LeftOut {
    pub fn why(self) -> &'static str {
        match self {
            LeftOut::Waiting => "a waiting transaction already spends it",
            LeftOut::Unread => "the Dunes index hasn't read its block yet",
            LeftOut::Frozen => "frozen in coin control (unfreeze it to send its dunes)",
            LeftOut::Inscription => "held back: carries an inscription",
            LeftOut::MaybeInscription => "held back: may carry an inscription (nobody could check it)",
        }
    }
}

/// The coins left out, counted by reason, for an error: " (left out: 2 coin(s) held back: carries an inscription; ...)".
pub fn left_out_text(left: &[(OutPoint, u128, LeftOut)]) -> String {
    let mut parts = Vec::new();
    for r in [LeftOut::Waiting, LeftOut::Unread, LeftOut::Frozen, LeftOut::Inscription, LeftOut::MaybeInscription] {
        let n = left.iter().filter(|l| l.2 == r).count();
        if n > 0 {
            parts.push(format!("{n} coin(s) {}", r.why()));
        }
    }
    if parts.is_empty() { String::new() } else { format!(" (left out: {})", parts.join("; ")) }
}

/// Why the transaction built is not laid out as a send must be (None: it is): output 0 the dunestone with no value,
/// output 1 this wallet's own script (where the pointer sends every dune not named), outputs 2.. the recipients'
/// scripts in order, each with POSTAGE, and at most one more output, the DOGE change back to this wallet. The
/// amounts were checked per output number only: a builder that put the outputs in another order, or a recipient's
/// script on output 1, would have passed.
pub fn check_layout(tx: &arcade_chain::Tx, stone: &[u8], own: &[u8], recipients: &[Vec<u8>]) -> Option<String> {
    let o = &tx.outputs;
    if o.len() < 2 + recipients.len() || o.len() > 3 + recipients.len() {
        return Some("the transaction built doesn't have a send's outputs: nothing sent".into());
    }
    if o[0].script_pubkey != stone || o[0].value != 0 {
        return Some("the transaction built doesn't carry the dunestone first: nothing sent".into());
    }
    if o[1].script_pubkey != own || o[1].value != POSTAGE {
        return Some("the transaction built doesn't return the rest to this wallet's address on output 1: nothing sent".into());
    }
    for (i, s) in recipients.iter().enumerate() {
        if o[2 + i].script_pubkey != *s || o[2 + i].value != POSTAGE {
            return Some(format!("the transaction built doesn't pay recipient {} on output {}: nothing sent", i + 1, 2 + i));
        }
    }
    if o.get(2 + recipients.len()).is_some_and(|c| c.script_pubkey != own) {
        return Some("the transaction built sends its change somewhere else than this wallet: nothing sent".into());
    }
    None
}

/// "12.5" in a dune of `div` decimals as base units.
pub fn parse_units(s: &str, div: u8) -> Result<u128, String> {
    let s = s.trim();
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if int.is_empty() && frac.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{s} is not an amount"));
    }
    let frac = frac.trim_end_matches('0');
    if frac.len() > div as usize {
        return Err(format!("{s} has more decimals than this dune's {div}"));
    }
    let scale = 10u128.checked_pow(div as u32).ok_or("too many decimals")?;
    let i: u128 = if int.is_empty() { 0 } else { int.parse().map_err(|_| format!("{s} is too big"))? };
    let f: u128 = if frac.is_empty() { 0 } else { frac.parse::<u128>().map_err(|_| format!("{s} is not an amount"))? * 10u128.pow((div as usize - frac.len()) as u32) };
    i.checked_mul(scale).and_then(|x| x.checked_add(f)).ok_or_else(|| format!("{s} is too big"))
}

/// Base units as text with the dune's decimals.
pub fn units_text(n: u128, div: u8) -> String {
    if div == 0 {
        return n.to_string();
    }
    let scale = 10u128.pow(div as u32);
    let frac = format!("{:0w$}", n % scale, w = div as usize);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() { (n / scale).to_string() } else { format!("{}.{frac}", n / scale) }
}

/// Why the allocation of a send built is not what was asked (None: it is). `recipients`: the amount each output from 2
/// on must get; output 1 takes the rest; nothing else may hold or burn dunes.
pub fn check_outcome(o: &dunes::Outcome, id: u128, recipients: &[u128]) -> Option<String> {
    if o.cenotaph {
        return Some("the dunestone built reads as a cenotaph (its dunes would burn): nothing sent".into());
    }
    if !o.burned.is_empty() {
        return Some("the transaction built would burn dunes: nothing sent".into());
    }
    for (i, want) in recipients.iter().enumerate() {
        let got = o.allocated.get(2 + i).cloned().unwrap_or_default();
        let mut exact = BTreeMap::new();
        exact.insert(id, *want);
        if got != exact {
            return Some(format!("recipient {} would get {:?} instead of {want}: nothing sent", i + 1, got));
        }
    }
    if o.allocated.iter().enumerate().any(|(v, m)| !m.is_empty() && v != 1 && !(2..2 + recipients.len()).contains(&v)) {
        return Some("dunes would land on an output that isn't the change or a recipient: nothing sent".into());
    }
    None
}

/// The amounts of a send, added up: an error, not a wrapped sum, when they are more than a dune can ever hold.
pub fn total_of(amounts: &[u128]) -> Result<u128, String> {
    amounts.iter().try_fold(0u128, |a, n| a.checked_add(*n)).ok_or_else(|| "these amounts add up to more than any dune's supply can be: check them".to_string())
}

/// `dunes.send {dune, to, amount, recipients?: [{to, amount}], all?, chain?, send?, client_ref?}`: built and shown
/// with its fee; broadcast with `send: true` (asked again with the same client_ref, the first send's answer comes
/// back and nothing is signed twice: crate::receipts).
pub fn send_req(node: &Node, req: &Value) -> Result<Value, String> {
    let s = |k: &str| req[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(String::from);
    let mut to: Vec<(String, String)> = Vec::new();
    if let Some(list) = req["recipients"].as_array() {
        for r in list {
            let a = r["to"].as_str().ok_or("each recipient needs to (an address)")?.trim().to_string();
            let n = r["amount"].as_str().map(String::from).or_else(|| r["amount"].as_u64().map(|x| x.to_string())).ok_or("each recipient needs an amount")?;
            to.push((a, n));
        }
    } else if let Some(a) = s("to") {
        to.push((a, s("amount").or_else(|| req["amount"].as_u64().map(|x| x.to_string())).unwrap_or_default()));
    }
    send(node, s("chain").as_deref(), &s("dune").ok_or("dune required (its id BLOCK:TX or name)")?, &to, req["all"] == true, req["send"] == true)
}

pub fn send(node: &Node, chain: Option<&str>, dune: &str, to: &[(String, String)], all: bool, go: bool) -> Result<Value, String> {
    let p: &'static ChainParams = crate::chains::find(chain.unwrap_or("doge")).ok_or("unknown chain")?;
    send_on(node, p, dune, to, all, go)
}

/// [`send`] on chain `p`.
pub fn send_on(node: &Node, p: &'static ChainParams, dune: &str, to: &[(String, String)], all: bool, go: bool) -> Result<Value, String> {
    if p.net != "doge" {
        return Err("dunes are a Dogecoin protocol".into());
    }
    if crate::borrow::is_borrowed(p.key) || !crate::chains::kept(node, p) {
        return Err(format!("dunes are sent from a {} kept here with its Dunes index (add it in Chains & Coins)", p.name));
    }
    // (As crate::ordsafe finds it: the home chain's index list is kept apart from the other chains'. With Dogecoin as
    // the home chain the send was refused, "the Dunes index is not on Dogecoin".)
    let Some(read) = crate::ordsafe::local_dunes(node, p) else {
        return Err(format!("the Dunes index is not on {}; add it in Chains & Coins", p.name));
    };
    let read_to = read.ok_or("the Dunes index hasn't read any block yet")?;
    let c = p.chain_no;
    let id = dunes::resolve(&node.chain, c, dune).ok_or_else(|| format!("no dune {dune}"))?;
    let entry = dunes::entry(&node.chain, c, id).ok_or_else(|| format!("no dune {dune}"))?;
    let div = entry.divisibility;
    if to.is_empty() {
        return Err("to required (an address), or recipients".into());
    }
    // Each recipient an address of the chain or an @tag: its holder's address there (crate::coinsend::inscribe_to, by
    // the same rule as a payment: never guessed).
    let named: Vec<(String, String)> = to.iter().map(|(a, n)| Ok((crate::coinsend::inscribe_to(node, p, a)?, n.clone()))).collect::<Result<_, String>>()?;
    let to = &named[..];
    if to.len() > MOST {
        return Err(format!("at most {MOST} recipients in one send"));
    }
    if all && to.len() != 1 {
        return Err("all: true sends everything to one address".into());
    }
    let (sk, pk) = wallet_key(node, p)?;
    let own = p2pkh_of(&pk);
    let mut scripts = Vec::new();
    for (addr, _) in to {
        let script = arcade_ledger::address::script_for_address(p, addr).ok_or_else(|| format!("{addr} is not a {} address", p.name))?;
        if script == own {
            return Err("that is this wallet's own address".into());
        }
        scripts.push(script);
    }
    // This wallet's coins holding the dune, read by the index (past their block), carrying no inscription, not frozen
    // in coin control, not spent by a waiting transaction already. The others are left out, each with its reason.
    let ice = crate::coinctl::frozen(node, p);
    let mut held: Vec<(Utxo, u128)> = Vec::new();
    let mut left: Vec<(OutPoint, u128, LeftOut)> = Vec::new();
    for (_, script) in crate::coinsend::key_scripts(p, &pk) {
        for (op, value, height) in node.chain.coins_for_script(p, &script).map_err(|e| e.to_string())? {
            let bal = dunes::balances_on(&node.chain, c, &op);
            let Some(n) = bal.iter().find(|(d, _)| *d == id).map(|x| x.1) else { continue };
            if pool_spender(node, p, &op).is_some() {
                left.push((op, n, LeftOut::Waiting));
            } else if height > read_to {
                left.push((op, n, LeftOut::Unread));
            } else if ice.contains(&op) {
                left.push((op, n, LeftOut::Frozen));
            } else {
                held.push((Utxo { outpoint: op, value, script: script.clone() }, n));
            }
        }
    }
    let coins_only: Vec<Utxo> = held.iter().map(|h| h.0.clone()).collect();
    let ords = crate::ordsafe::ord_verdicts(node, p, &coins_only);
    let mut free: Vec<(Utxo, u128)> = Vec::new();
    for ((u, n), v) in held.into_iter().zip(ords) {
        if crate::ordsafe::free_to_spend(v, u.value) {
            free.push((u, n));
        } else {
            left.push((u.outpoint, n, if v == crate::ordsafe::Held::Yes { LeftOut::Inscription } else { LeftOut::MaybeInscription }));
        }
    }
    free.sort_by(|a, b| b.1.cmp(&a.1));
    let have: u128 = free.iter().fold(0u128, |a, x| a.saturating_add(x.1));
    let amounts: Vec<u128> = if all {
        vec![have]
    } else {
        to.iter().map(|(_, a)| parse_units(a, div)).collect::<Result<Vec<_>, _>>()?
    };
    let name = dunes::spaced_name(entry.dune, entry.spacers);
    if all && have == 0 {
        return Err(format!("this wallet holds no {name} it can send{}", left_out_text(&left)));
    }
    if amounts.iter().any(|a| *a == 0) {
        return Err("an amount of 0 sends nothing (and an edict of 0 sends everything): give each recipient an amount".into());
    }
    let total = total_of(&amounts)?;
    let edicts: Vec<(u128, u128, u32)> = amounts.iter().enumerate().map(|(i, a)| (id, *a, 2 + i as u32)).collect();
    // Over what Dogecoin nodes relay: said now, before any coin is picked or anything signed.
    if let Some(why) = too_big(&edicts) {
        return Err(why);
    }
    if have < total {
        return Err(format!("this wallet holds {} {name} it can send, not {}{}", units_text(have, div), units_text(total, div), left_out_text(&left)));
    }
    // The fewest coins (biggest first) that cover the amount; all of them for `all`.
    let mut first: Vec<Utxo> = Vec::new();
    let mut got = 0u128;
    for (u, n) in &free {
        if got >= total {
            break;
        }
        got = got.saturating_add(*n);
        first.push(u.clone());
    }
    let stone_script = dunes::transfer_script(&edicts, Some(1));
    let mut outs = vec![TxOutSpec { value: 0, script: stone_script.clone() }, TxOutSpec { value: POSTAGE, script: own.clone() }];
    outs.extend(scripts.iter().map(|s| TxOutSpec { value: POSTAGE, script: s.clone() }));
    let fee_coins: Vec<Utxo> = coins(node, p, &pk).into_iter().filter(|u| !first.iter().any(|f| f.outpoint == u.outpoint)).collect();
    let firsts: Vec<OutPoint> = first.iter().map(|u| u.outpoint).collect();
    let mut values: std::collections::HashMap<OutPoint, u64> = first.iter().map(|u| (u.outpoint, u.value)).collect();
    values.extend(fee_coins.iter().map(|u| (u.outpoint, u.value)));
    let tx = build(node, p, &sk, first, fee_coins, outs, &own)?;
    if tx.inputs.iter().take(firsts.len()).map(|i| i.prevout).collect::<Vec<_>>() != firsts {
        return Err("the transaction built does not spend the dune's coins first: nothing sent".into());
    }
    if let Some(why) = check_layout(&tx, &stone_script, &own, &scripts) {
        return Err(why);
    }
    // Read back what it does, by the index's own rules.
    let stone = dunes::Dunestone::from_tx(&tx).ok_or("the transaction built carries no dunestone: nothing sent")?;
    if stone.pointer != Some(1) {
        return Err("the dunestone built doesn't point the rest at this wallet's output: nothing sent".into());
    }
    let mut unallocated: BTreeMap<u128, u128> = BTreeMap::new();
    for i in &tx.inputs {
        for (d, n) in dunes::balances_on(&node.chain, c, &i.prevout) {
            *unallocated.entry(d).or_default() += n;
        }
    }
    let outcome = dunes::apply(&tx, Some(&stone), unallocated, BTreeMap::new(), None);
    if let Some(why) = check_outcome(&outcome, id, &amounts) {
        return Err(why);
    }
    let ins_value: u64 = tx.inputs.iter().filter_map(|i| values.get(&i.prevout)).sum();
    let fee = ins_value.saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    let back: Vec<Value> = outcome.allocated.get(1).cloned().unwrap_or_default().iter().map(|(d, n)| {
        let e = dunes::entry(&node.chain, c, *d);
        let dv = e.as_ref().map(|e| e.divisibility).unwrap_or(0);
        json!({"id": dunes::id_text(*d), "spaced_name": e.as_ref().map(|e| dunes::spaced_name(e.dune, e.spacers)), "amount": units_text(*n, dv), "units": n.to_string()})
    }).collect();
    let mut v = json!({
        "chain": p.key, "dune": dunes::id_text(id), "spaced_name": name, "symbol": entry.symbol.map(|x| x.to_string()), "divisibility": div,
        "recipients": to.iter().zip(&amounts).map(|((a, _), n)| json!({"to": a, "amount": units_text(*n, div), "units": n.to_string()})).collect::<Vec<_>>(),
        "coins": firsts.iter().map(|o| format!("{}:{}", o.txid.to_hex(), o.vout)).collect::<Vec<_>>(),
        "back_to_wallet": back, "postage": POSTAGE, "fee": fee, "txid": tx.txid.to_hex(), "size": tx.raw.len(),
        "left_out": left.iter().map(|(o, n, r)| json!({"coin": format!("{}:{}", o.txid.to_hex(), o.vout), "amount": units_text(*n, div), "why": r.why()})).collect::<Vec<_>>(),
    });
    if go {
        // Signed: its receipt is written before it goes out, so a retry with the same client_ref (after a timeout,
        // say) answers this send and signs nothing again (crate::receipts).
        crate::receipts::signed(node, p.key, &tx.txid);
        v["txid"] = json!(crate::swaps::send(node, p, &tx)?);
        v["sent"] = json!(true);
        let _ = node.app.event("wallet", &format!("sent {} {name} on {} to {} recipient(s) ({})", units_text(total, div), p.name, to.len(), v["txid"].as_str().unwrap_or("")));
        record(node, &v, &units_text(total, div));
    }
    Ok(v)
}

/// This wallet's dune sends (docs/DUNES.md: the wallet and a dune's Activity list them, pending then
/// confirmed), newest last, the last SENDS_KEPT.
const SENDS_KEY: &[u8] = b"dunes:sends";
const SENDS_KEPT: usize = 200;

fn load(node: &Node) -> Vec<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, SENDS_KEY)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn record(node: &Node, v: &Value, total: &str) {
    let mut list = load(node);
    list.push(json!({"chain": v["chain"], "dune": v["dune"], "spaced_name": v["spaced_name"], "symbol": v["symbol"], "txid": v["txid"],
                     "recipients": v["recipients"], "total": total, "fee": v["fee"], "at": arcade_app::now()}));
    if list.len() > SENDS_KEPT {
        let cut = list.len() - SENDS_KEPT;
        list.drain(..cut);
    }
    let _ = node.app.store.write(|w| w.put(arcade_app::META, SENDS_KEY, &serde_json::to_vec(&list).unwrap_or_default()));
}

/// `dunes.sends {chain?, dune?}`: this wallet's dune sends, newest first, each with its state: "pending" (waiting in
/// the pool), "confirmed" (in a block: its height and confirmations) or "not seen" (in neither: dropped or replaced).
pub fn sends(node: &Node, req: &Value) -> Result<Value, String> {
    let want_chain = req["chain"].as_str();
    let want_dune = req["dune"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    for mut s in load(node).into_iter().rev() {
        let Some(key) = s["chain"].as_str().map(String::from) else { continue };
        if want_chain.is_some_and(|c| c != key) {
            continue;
        }
        let Some(p) = crate::chains::find(&key) else { continue };
        if let Some(d) = want_dune {
            let id = dunes::resolve(&node.chain, p.chain_no, d).map(dunes::id_text);
            if s["dune"].as_str() != Some(d) && s["dune"].as_str() != id.as_deref() {
                continue;
            }
        }
        let Some(txid) = s["txid"].as_str().and_then(|t| arcade_chain::Hash256::from_hex(t).ok()) else { continue };
        let tip = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height);
        let mined = node.chain.tx_raw(p, &txid).ok().flatten().and_then(|(_, b)| node.chain.block_at(p, b).ok().flatten().map(|b| b.1))
            .or_else(|| node.chain.tx_location(p, &txid).ok().flatten().and_then(|(b, _)| node.chain.block_at(p, b).ok().flatten().map(|b| b.1)));
        if let Some(h) = mined {
            s["state"] = json!("confirmed");
            s["height"] = json!(h);
            s["confirmations"] = json!(tip.map(|t| t.saturating_sub(h) + 1));
        } else if node.chain.mempool_tx(p.chain_no, &txid).ok().flatten().is_some() {
            s["state"] = json!("pending");
        } else {
            s["state"] = json!(if arcade_app::now().saturating_sub(s["at"].as_u64().unwrap_or(0)) < 600 { "pending" } else { "not seen" });
        }
        out.push(s);
        if out.len() >= 100 {
            break;
        }
    }
    Ok(json!(out))
}

#[cfg(test)]
mod sends_tests {
    use super::*;

    /// docs/DUNES.md: a send is kept and listed newest first; one in neither the pool nor a block is
    /// pending for its first 10 minutes, then "not seen"; the dune filter takes its id or name.
    #[test]
    fn sends_are_kept_and_listed() {
        let t = crate::sitesvc::tests::setup();
        let key = t.p.key;
        let v = |txid: &str| json!({"chain": key, "dune": "5084000:7", "spaced_name": "A•B", "symbol": null, "txid": txid, "recipients": [{"to": "x", "amount": "1"}], "fee": 1});
        record(&t.node, &v(&"11".repeat(32)), "1");
        record(&t.node, &v(&"22".repeat(32)), "2");
        let list = sends(&t.node, &json!({"chain": key})).unwrap();
        let list = list.as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["total"], "2", "newest first");
        assert_eq!(list[0]["state"], "pending");
        assert_eq!(sends(&t.node, &json!({"chain": key, "dune": "5084000:7"})).unwrap().as_array().unwrap().len(), 2);
        assert!(sends(&t.node, &json!({"chain": key, "dune": "1:1"})).unwrap().as_array().unwrap().is_empty());
        assert!(sends(&t.node, &json!({"chain": "nope"})).unwrap().as_array().unwrap().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::{Hash256, Tx, TxOut};

    #[test]
    fn amounts_with_decimals() {
        assert_eq!(parse_units("12.5", 2), Ok(1250));
        assert_eq!(parse_units("12", 0), Ok(12));
        assert_eq!(parse_units(".5", 1), Ok(5));
        assert_eq!(parse_units("1.50", 1), Ok(15));
        assert!(parse_units("1.234", 2).is_err());
        assert!(parse_units("1,5", 2).is_err());
        assert!(parse_units("", 2).is_err());
        assert_eq!(units_text(1250, 2), "12.5");
        assert_eq!(units_text(1200, 2), "12");
        assert_eq!(units_text(5, 3), "0.005");
        assert_eq!(units_text(7, 0), "7");
    }

    /// Review of PR 105 (2026-12-07), finding 5: Dogecoin nodes relay an OP_RETURN script of at most 83 bytes. A send
    /// to 20 recipients was built, signed and called sent, and no node passed it on.
    #[test]
    fn a_dunestone_nodes_would_not_relay_is_refused_with_how_many_fit() {
        let id = (5_100_000u128 << 16) | 3;
        let edicts = |n: usize, amount: u128| (0..n).map(|i| (id, amount, 2 + i as u32)).collect::<Vec<_>>();
        // One recipient always fits, whatever the amount.
        assert_eq!(too_big(&edicts(1, u128::MAX)), None);
        // 12.5 of a dune with 8 decimals to each of 20: too long; 10 of them fit, and the error says so.
        let e = edicts(MOST, 1_250_000_000);
        let n = fits(&e);
        assert_eq!(n, 10);
        assert!(dunes::transfer_script(&e[..n], Some(1)).len() <= MAX_OP_RETURN_RELAY);
        assert!(dunes::transfer_script(&e[..n + 1], Some(1)).len() > MAX_OP_RETURN_RELAY);
        let why = too_big(&e).expect("refused");
        assert!(why.contains("these 20 recipients") && why.contains("at most 83") && why.contains("the first 10 fit"), "{why}");
        assert_eq!(too_big(&e[..n]), None);
        // Short amounts: more fit. Long ones: fewer.
        assert_eq!(fits(&edicts(MOST, 100)), MOST);
        assert_eq!(fits(&edicts(MOST, 10u128.pow(27))), 4);
        // The script that fits reads back as built.
        let t = tx_of(dunes::transfer_script(&e[..n], Some(1)), n);
        assert_eq!(dunes::Dunestone::from_tx(&t).unwrap().edicts.len(), n);
    }

    /// Finding 7: amounts that add up past a u128 are an error, not a wrapped sum.
    #[test]
    fn amounts_that_overflow_are_refused() {
        assert_eq!(total_of(&[1, 2, 3]), Ok(6));
        assert!(total_of(&[u128::MAX, 1]).unwrap_err().contains("add up to more"));
    }

    /// Finding 7: the transaction built must pay this wallet on output 1 and each recipient, in order, from output 2.
    #[test]
    fn the_outputs_scripts_are_checked_not_only_their_amounts() {
        let (stone, own, a, b) = (vec![0x6a, 1, b'D'], vec![0x51], vec![0x52], vec![0x53]);
        let tx = |outs: Vec<(u64, &Vec<u8>)>| Tx {
            version: 1, time: None, inputs: Vec::new(), lock_time: 0, txid: Hash256([0; 32]), raw: Vec::new(), hogex: false,
            outputs: outs.into_iter().map(|(value, s)| TxOut { value, script_pubkey: s.clone() }).collect(),
        };
        let to = [a.clone(), b.clone()];
        let good = vec![(0, &stone), (POSTAGE, &own), (POSTAGE, &a), (POSTAGE, &b), (5_000_000, &own)];
        assert_eq!(check_layout(&tx(good.clone()), &stone, &own, &to), None);
        assert_eq!(check_layout(&tx(good[..4].to_vec()), &stone, &own, &to), None, "no change output");
        // The rest would go to a recipient: output 1 isn't this wallet's.
        let e = check_layout(&tx(vec![(0, &stone), (POSTAGE, &a), (POSTAGE, &own), (POSTAGE, &b)]), &stone, &own, &to).unwrap();
        assert!(e.contains("output 1"), "{e}");
        // Recipients swapped.
        let e = check_layout(&tx(vec![(0, &stone), (POSTAGE, &own), (POSTAGE, &b), (POSTAGE, &a)]), &stone, &own, &to).unwrap();
        assert!(e.contains("recipient 1"), "{e}");
        // A recipient's coin with another value, the change to a stranger, a missing or an extra output, another stone.
        assert!(check_layout(&tx(vec![(0, &stone), (POSTAGE, &own), (POSTAGE, &a), (POSTAGE + 1, &b)]), &stone, &own, &to).unwrap().contains("recipient 2"));
        assert!(check_layout(&tx(vec![(0, &stone), (POSTAGE, &own), (POSTAGE, &a), (POSTAGE, &b), (9, &a)]), &stone, &own, &to).unwrap().contains("change"));
        assert!(check_layout(&tx(good[..3].to_vec()), &stone, &own, &to).is_some());
        assert!(check_layout(&tx(vec![(0, &stone), (POSTAGE, &own), (POSTAGE, &a), (POSTAGE, &b), (9, &own), (9, &own)]), &stone, &own, &to).is_some());
        assert!(check_layout(&tx(good.clone()), &[0x6a], &own, &to).unwrap().contains("dunestone"));
    }

    /// A wallet on a home chain that is Dogecoin (as the test chain is made here), holding dune `id` on three coins:
    /// 60 on one, 30 on another, 5 on a third; two clean coins for fees. The Dunes index is in the home chain's index
    /// list and has read the tip. (the node, the chain, the dune's id text, the three coins, the wallet's script)
    fn wallet_with_dunes() -> (crate::sitesvc::tests::T, &'static ChainParams, String, [OutPoint; 3], Vec<u8>) {
        use crate::sitesvc::tests::{block, p2pkh, setup_with, tx};
        let t = setup_with(|p| p.net = "doge");
        let (node, p) = (&t.node, t.p);
        let c = p.chain_no;
        node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
        let (_, pk) = wallet_key(node, p).unwrap();
        let own = p2pkh_of(&pk);
        let fund = tx(&[(t.spend.txid, 0)], &[(POSTAGE, own.clone()), (POSTAGE, own.clone()), (POSTAGE, own.clone()), (20 * 100_000_000, own.clone()), (20 * 100_000_000, own.clone())], 0);
        let tip = node.chain.tip(c).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", br#"["addresses","messages","dunes"]"#)).unwrap();
        node.chain.add_indexer(c, std::sync::Arc::new(dunes::DunesIndexer)).unwrap();
        let id = (5_100_000u128 << 16) | 3;
        let entry = dunes::Entry {
            block: 5_100_000, burned: 0, divisibility: 0, etching: Hash256([9; 32]), terms: None, mints: 0, number: 0, premine: 95,
            dune: dunes::name_value("TESTDUNETESTDUNE").unwrap(), spacers: 0, supply: 0, symbol: None, timestamp: 0, turbo: false,
        };
        let coins = [0u32, 1, 2].map(|vout| OutPoint { txid: fund.txid, vout });
        node.chain.store(c).write(|w| {
            w.put(dunes::META, &arcade_store::KeyBuf::new().u16(c).bytes(&id.to_be_bytes()).done(), &dunes::entry_encode(&entry))?;
            for (op, n) in coins.iter().zip([60u128, 30, 5]) {
                let mut bal = BTreeMap::new();
                bal.insert(id, n);
                w.put(dunes::OUT, &dunes::out_key(c, op), &dunes::balance_encode(&bal))?;
            }
            Ok(())
        }).unwrap();
        node.chain.set_indexed_to(c, dunes::INDEX, Some(node.chain.tip(c).unwrap().unwrap().height)).unwrap();
        (t, p, dunes::id_text(id), coins, own)
    }

    /// Finding 7: with Dogecoin as the home chain the send was refused ("the Dunes index is not on Dogecoin"); a coin
    /// frozen in coin control was spent all the same; and a coin left out wasn't named. Now each coin
    /// left out is named in the answer with why.
    #[test]
    fn a_send_reads_the_home_chains_index_list_and_leaves_frozen_coins_alone() {
        let (t, p, id, coins, _) = wallet_with_dunes();
        let node = &t.node;
        let to = |n: &str| vec![(arcade_ledger::address::base58check(p.p2pkh_version, &[7; 20]), n.to_string())];
        let names = |v: &Value| v["coins"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect::<Vec<_>>();
        let name = |op: &OutPoint| format!("{}:{}", op.txid.to_hex(), op.vout);
        // The home chain's own index list is read: the send is built, from the fewest coins (the biggest first).
        let v = send_on(node, p, &id, &to("70"), false, false).unwrap();
        assert_eq!(names(&v), vec![name(&coins[0]), name(&coins[1])]);
        assert_eq!(v["back_to_wallet"][0]["amount"], "20");
        assert_eq!(v["left_out"], json!([]));
        // The 60 frozen in coin control: not spent; 35 is what can be sent, and the error says why.
        crate::coinctl::freeze(node, p.key, &[coins[0]], true).unwrap();
        let e = send_on(node, p, &id, &to("70"), false, false).unwrap_err();
        assert!(e.contains("holds 35") && e.contains("1 coin(s) frozen in coin control"), "{e}");
        let v = send_on(node, p, &id, &to("32"), false, false).unwrap();
        assert_eq!(names(&v), vec![name(&coins[1]), name(&coins[2])]);
        assert_eq!(v["left_out"], json!([{"coin": name(&coins[0]), "amount": "60", "why": "frozen in coin control (unfreeze it to send its dunes)"}]));
        crate::coinctl::freeze(node, p.key, &[coins[0]], false).unwrap();
        // Everything, to one address: every coin it can spend.
        let v = send_on(node, p, &id, &to(""), true, false).unwrap();
        assert_eq!(v["recipients"][0]["amount"], "95");
        assert_eq!(v["back_to_wallet"], json!([]));
    }

    /// Finding 3: a coin left out of a dune send is counted by its reason, a coin carrying an inscription among them
    /// (the made-up test chain's blocks are below Dogecoin's first inscription, so the words are checked here).
    #[test]
    fn coins_left_out_are_named_with_why() {
        let op = |n: u8| OutPoint { txid: Hash256([n; 32]), vout: 0 };
        assert_eq!(left_out_text(&[]), "");
        let left = [(op(1), 5, LeftOut::Inscription), (op(2), 6, LeftOut::Inscription), (op(3), 7, LeftOut::Frozen), (op(4), 8, LeftOut::Unread)];
        assert_eq!(left_out_text(&left), " (left out: 1 coin(s) the Dunes index hasn't read its block yet; 1 coin(s) frozen in coin control (unfreeze it to send its dunes); 2 coin(s) held back: carries an inscription)");
        assert!(LeftOut::MaybeInscription.why().contains("may carry an inscription"));
        assert!(LeftOut::Waiting.why().contains("waiting transaction"));
    }

    /// Finding 4: dunes.send takes client_ref. Asked again with the same one (a retry after a timeout), the first
    /// send's answer comes back and nothing is signed or sent a second time.
    #[test]
    fn a_retry_with_the_same_client_ref_does_not_send_twice() {
        let (t, p, id, _, _) = wallet_with_dunes();
        let node = &t.node;
        assert!(crate::receipts::is_send("dunes.send"), "dunes.send takes client_ref");
        let to = vec![(arcade_ledger::address::base58check(p.p2pkh_version, &[7; 20]), "10".to_string())];
        let req = json!({"cmd": "dunes.send", "send": true, "client_ref": "dune-retry-1"});
        let first = crate::receipts::run(node, "dunes.send", &req, || send_on(node, p, &id, &to, false, true)).unwrap();
        assert_eq!(first["sent"], true, "{first}");
        assert_eq!(first["receipt"]["client_ref"], "dune-retry-1");
        let pooled = |n: &Node| n.chain.mempool(p.chain_no).unwrap().len();
        assert_eq!(pooled(node), 1);
        let again = crate::receipts::run(node, "dunes.send", &req, || send_on(node, p, &id, &to, false, true)).unwrap();
        assert_eq!(again["replayed"], true, "{again}");
        assert_eq!(again["txid"], first["txid"]);
        assert_eq!(pooled(node), 1, "nothing sent a second time");
        assert_eq!(sends(node, &json!({})).unwrap().as_array().unwrap().len(), 1, "one send listed");
        // Without a client_ref a second call is a second send (from the coins the first left: a waiting send's own
        // outputs count as holding dunes until the index reads its block).
        let other = crate::receipts::run(node, "dunes.send", &json!({"cmd": "dunes.send", "send": true}), || send_on(node, p, &id, &to, false, true)).unwrap();
        assert_ne!(other["txid"], first["txid"]);
    }

    fn tx_of(script: Vec<u8>, recipients: usize) -> Tx {
        let mut outs = vec![TxOut { value: 0, script_pubkey: script }, TxOut { value: POSTAGE, script_pubkey: vec![0x51] }];
        for _ in 0..recipients {
            outs.push(TxOut { value: POSTAGE, script_pubkey: vec![0x52] });
        }
        outs.push(TxOut { value: 5_000_000, script_pubkey: vec![0x53] });
        Tx { version: 1, time: None, inputs: Vec::new(), outputs: outs, lock_time: 0, txid: Hash256([0; 32]), raw: Vec::new(), hogex: false }
    }

    /// The layout of a send, checked as `send` checks it: recipients get exactly their amounts, the rest (and any other
    /// dune on the coins) comes back to output 1, nothing burns, the DOGE change holds none.
    #[test]
    fn a_send_allocates_exactly() {
        let id = (5_100_000u128 << 16) | 3;
        let other = (5_200_000u128 << 16) | 1;
        let amounts = [40u128, 25];
        let edicts: Vec<(u128, u128, u32)> = amounts.iter().enumerate().map(|(i, a)| (id, *a, 2 + i as u32)).collect();
        let t = tx_of(dunes::transfer_script(&edicts, Some(1)), 2);
        let stone = dunes::Dunestone::from_tx(&t).unwrap();
        let mut un = BTreeMap::new();
        un.insert(id, 100);
        un.insert(other, 9);
        let o = dunes::apply(&t, Some(&stone), un.clone(), BTreeMap::new(), None);
        assert_eq!(check_outcome(&o, id, &amounts), None);
        assert_eq!(o.allocated[1].get(&id), Some(&35));
        assert_eq!(o.allocated[1].get(&other), Some(&9));
        assert!(o.allocated[4].is_empty(), "the DOGE change holds no dunes");
        // Asked for more than the coins hold: the second recipient is short, and it is caught.
        let mut short = BTreeMap::new();
        short.insert(id, 50);
        let o = dunes::apply(&t, Some(&stone), short, BTreeMap::new(), None);
        assert!(check_outcome(&o, id, &amounts).unwrap().contains("recipient 2"));
        // A cenotaph (an unknown even tag) is caught.
        let mut payload = Vec::new();
        for n in [24u128, 1] {
            dunes::varint_put(n, &mut payload);
        }
        let mut bad = vec![0x6a, 1, b'D', payload.len() as u8];
        bad.extend(payload);
        let t2 = tx_of(bad, 2);
        let s2 = dunes::Dunestone::from_tx(&t2).unwrap();
        assert!(s2.cenotaph);
        let o = dunes::apply(&t2, Some(&s2), un, BTreeMap::new(), None);
        assert!(check_outcome(&o, id, &amounts).unwrap().contains("cenotaph"));
    }
}
