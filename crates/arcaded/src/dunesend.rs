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
/// Most recipients in one send.
pub const MOST: usize = 20;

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

/// `dunes.send {dune, to, amount, recipients?: [{to, amount}], all?, chain?, send?}`: built and shown with its fee;
/// broadcast with `send: true`.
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
    if p.net != "doge" {
        return Err("dunes are a Dogecoin protocol".into());
    }
    if crate::borrow::is_borrowed(p.key) || !crate::chains::kept(node, p) {
        return Err(format!("dunes are sent from a {} kept here with its Dunes index (add it in Chains & Coins)", p.name));
    }
    let kept_ix = node.extra.lock().unwrap().get(p.key).map(|r| r.indexes.clone()).unwrap_or_default();
    if !kept_ix.iter().any(|i| i == "dunes") {
        return Err(format!("the Dunes index is not on {}; add it in Chains & Coins", p.name));
    }
    let read_to = node.chain.indexed_to(p.chain_no, dunes::INDEX).ok().flatten().ok_or("the Dunes index hasn't read any block yet")?;
    let c = p.chain_no;
    let id = dunes::resolve(&node.chain, c, dune).ok_or_else(|| format!("no dune {dune}"))?;
    let entry = dunes::entry(&node.chain, c, id).ok_or_else(|| format!("no dune {dune}"))?;
    let div = entry.divisibility;
    if to.is_empty() {
        return Err("to required (an address), or recipients".into());
    }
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
    // This wallet's coins holding the dune, read by the index (past their block), carrying no inscription, not spent
    // by a waiting transaction already.
    let mut held: Vec<(Utxo, u128)> = Vec::new();
    let mut skipped = 0usize;
    for (_, script) in crate::coinsend::key_scripts(p, &pk) {
        for (op, value, height) in node.chain.coins_for_script(p, &script).map_err(|e| e.to_string())? {
            let bal = dunes::balances_on(&node.chain, c, &op);
            let Some(n) = bal.iter().find(|(d, _)| *d == id).map(|x| x.1) else { continue };
            if height > read_to || pool_spender(node, p, &op).is_some() {
                skipped += 1;
                continue;
            }
            held.push((Utxo { outpoint: op, value, script: script.clone() }, n));
        }
    }
    let coins_only: Vec<Utxo> = held.iter().map(|h| h.0.clone()).collect();
    let ords = crate::ordsafe::ord_verdicts(node, p, &coins_only);
    let mut free: Vec<(Utxo, u128)> = Vec::new();
    for ((u, n), v) in held.into_iter().zip(ords) {
        if crate::ordsafe::free_to_spend(v, u.value) {
            free.push((u, n));
        } else {
            skipped += 1;
        }
    }
    free.sort_by(|a, b| b.1.cmp(&a.1));
    let have: u128 = free.iter().map(|x| x.1).sum();
    let amounts: Vec<u128> = if all {
        vec![have]
    } else {
        to.iter().map(|(_, a)| parse_units(a, div)).collect::<Result<Vec<_>, _>>()?
    };
    if amounts.iter().any(|a| *a == 0) {
        return Err("an amount of 0 sends nothing (and an edict of 0 sends everything): give each recipient an amount".into());
    }
    let total: u128 = amounts.iter().sum();
    let name = dunes::spaced_name(entry.dune, entry.spacers);
    if have < total {
        let more = if skipped > 0 { format!(" ({skipped} coin(s) holding it left out: waiting, not read by the index yet, or possibly carrying an inscription)") } else { String::new() };
        return Err(format!("this wallet holds {} {name} it can send, not {}{more}", units_text(have, div), units_text(total, div)));
    }
    // The fewest coins (biggest first) that cover the amount; all of them for `all`.
    let mut first: Vec<Utxo> = Vec::new();
    let mut got = 0u128;
    for (u, n) in &free {
        if got >= total {
            break;
        }
        got += n;
        first.push(u.clone());
    }
    let edicts: Vec<(u128, u128, u32)> = amounts.iter().enumerate().map(|(i, a)| (id, *a, 2 + i as u32)).collect();
    let mut outs = vec![TxOutSpec { value: 0, script: dunes::transfer_script(&edicts, Some(1)) }, TxOutSpec { value: POSTAGE, script: own.clone() }];
    outs.extend(scripts.iter().map(|s| TxOutSpec { value: POSTAGE, script: s.clone() }));
    let fee_coins: Vec<Utxo> = coins(node, p, &pk).into_iter().filter(|u| !first.iter().any(|f| f.outpoint == u.outpoint)).collect();
    let firsts: Vec<OutPoint> = first.iter().map(|u| u.outpoint).collect();
    let mut values: std::collections::HashMap<OutPoint, u64> = first.iter().map(|u| (u.outpoint, u.value)).collect();
    values.extend(fee_coins.iter().map(|u| (u.outpoint, u.value)));
    let tx = build(node, p, &sk, first, fee_coins, outs, &own)?;
    if tx.inputs.iter().take(firsts.len()).map(|i| i.prevout).collect::<Vec<_>>() != firsts {
        return Err("the transaction built does not spend the dune's coins first: nothing sent".into());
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
    });
    if go {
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
