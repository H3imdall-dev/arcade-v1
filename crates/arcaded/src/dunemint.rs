//! Etching and minting dunes from this arcade's wallet (`dunes.etch`, `dunes.mint`; docs/DUNES.md), and the jobs
//! that carry them out (`dunes.jobs`).
//!
//! An etching is one transaction: output 0 the dunestone (`OP_RETURN "D"`, value 0), output 1 this wallet's own
//! address (POSTAGE), which receives the premine if there is one (the parser sends a premine to output 1), the DOGE
//! change last. It is paid from clean coins only (crate::swaps::coins: no inscription, no dunes), so no dune is
//! spent with it.
//!
//! A mint is one transaction per mint (a dune's mint amount is claimed once in a transaction): output 0 the
//! dunestone, one edict claiming the mint amount to output 1; output 1 the recipient (POSTAGE). Several mints don't
//! go as a row of transactions each spending the last one's change (Dogecoin relays at most 25 unconfirmed in a
//! row): a split transaction first makes one small coin per mint (frozen in coin control so no other send takes
//! them), and once a block holds it every mint goes out at once, each spending its own coin. A single mint goes
//! straight from the wallet's clean coins.
//!
//! Before anything is signed for sending, each dunestone built is read back with the index's own parser and its
//! effect worked out with the index's own rules: an etching must read back as exactly the one asked for, a mint must
//! claim exactly the mint amount to output 1, nothing may be a cenotaph or burn. The mints are checked against the
//! dune's terms (open, cap) again before each round is sent; a mint the cap has closed meanwhile is not sent, and its
//! coin is let go back to the wallet.

use crate::dunesend::{parse_units, units_text, MAX_OP_RETURN_RELAY, POSTAGE};
use crate::node::Node;
use crate::swaps::{build, coins, p2pkh_of, wallet_key};
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, OutPoint, Tx};
use arcade_ledger::dunes;
use arcade_wallet::tx::{TxOutSpec, Utxo};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Most mints in one job (a split transaction of this many outputs is about 70 kB, under Dogecoin's 100 kB).
pub const MOST_MINTS: u64 = 2_000;
/// Most wallets one mint job sends to.
pub const MOST_WALLETS: usize = 500;
const JOBS_KEY: &[u8] = b"dunes:jobs";
const JOBS_KEPT: usize = 200;
/// A transaction of a job that is in no block and no pool this long after it was sent is sent again (the same bytes).
const RESEND_AFTER: u64 = 20 * 60;

static GATE: Mutex<()> = Mutex::new(());

fn now() -> u64 {
    arcade_app::now()
}

/// Dogecoin, kept here with its Dunes index read near the tip: (chain, Dunes index read to, chain tip).
fn doge_here(node: &Node, chain: Option<&str>) -> Result<(&'static ChainParams, u32, u32), String> {
    let p: &'static ChainParams = crate::chains::find(chain.unwrap_or("doge")).ok_or("unknown chain")?;
    if p.net != "doge" {
        return Err("dunes are a Dogecoin protocol".into());
    }
    if crate::borrow::is_borrowed(p.key) || !crate::chains::kept(node, p) {
        return Err(format!("dunes are etched and minted from a {} kept here with its Dunes index (add it in Chains & Coins)", p.name));
    }
    let Some(read) = crate::ordsafe::local_dunes(node, p) else {
        return Err(format!("the Dunes index is not on {}; add it in Chains & Coins", p.name));
    };
    let read_to = read.ok_or("the Dunes index hasn't read any block yet")?;
    let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).ok_or("no blocks yet")?;
    if read_to + 2 < tip {
        return Err(format!("the Dunes index is {} blocks behind the tip: wait for it, so names and mints left are known", tip - read_to));
    }
    Ok((p, read_to, tip))
}

fn s(req: &Value, k: &str) -> Option<String> {
    req[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(String::from).or_else(|| req[k].as_u64().map(|n| n.to_string()))
}

fn opt_u64(req: &Value, k: &str) -> Result<Option<u64>, String> {
    match s(req, k) {
        None => Ok(None),
        Some(x) => x.parse::<u64>().map(Some).map_err(|_| format!("{k}: {x} is not a whole number")),
    }
}

// ---------------- the name ----------------

/// `dunes.name_check {name, chain?}`: whether a dune of this name can be etched in the next block: its spaced form,
/// and why not (too short for the height, reserved, taken).
pub fn name_check(node: &Node, req: &Value) -> Result<Value, String> {
    let (p, _, tip) = doge_here(node, s(req, "chain").as_deref())?;
    let raw = s(req, "name").unwrap_or_default();
    let height = tip + 1;
    let min = dunes::minimum_at(height);
    let m = dunes::dune_name(min);
    let shortest = json!({"letters": m.chars().count() + 1, "or_from": m});
    let (v, sp) = match dunes::etch_name(&raw) {
        Ok(x) => x,
        Err(why) => return Ok(json!({"name": raw, "ok": false, "why": why, "height": height, "shortest": shortest})),
    };
    let spaced = dunes::spaced_name(v, sp);
    let free = dunes::etch_name_free(&node.chain, p.chain_no, v, height);
    Ok(json!({"name": raw, "spaced_name": spaced, "ok": free.is_ok(), "why": free.err(), "height": height, "shortest": shortest}))
}

// ---------------- etching ----------------

/// What the user asked an etching to be, checked: the Etching, and the decimal amounts for the answer.
struct Asked {
    e: dunes::Etching,
    spaced: String,
    premine: u128,
    limit: u128,
    cap: u128,
}

fn asked_etching(node: &Node, p: &ChainParams, tip: u32, req: &Value) -> Result<Asked, String> {
    let (v, sp) = dunes::etch_name(&s(req, "name").unwrap_or_default())?;
    dunes::etch_name_free(&node.chain, p.chain_no, v, tip + 1)?;
    let symbol = match s(req, "symbol") {
        None => None,
        Some(x) => {
            let mut it = x.chars();
            let c = it.next().unwrap();
            // An emoji with a variation selector (U+FE0F) is one symbol as people see it; the dunestone holds one character.
            let rest: String = it.filter(|c| *c != '\u{FE0F}').collect();
            if !rest.is_empty() {
                return Err("the symbol is one character (an emoji or a letter)".into());
            }
            Some(c)
        }
    };
    let div = opt_u64(req, "divisibility")?.unwrap_or(0);
    if div > dunes::MAX_DIVISIBILITY as u64 {
        return Err(format!("divisibility goes from 0 to {}", dunes::MAX_DIVISIBILITY));
    }
    let div = div as u8;
    let premine = match s(req, "premine") {
        Some(x) => parse_units(&x, div)?,
        None => 0,
    };
    let limit = match s(req, "amount") {
        Some(x) => parse_units(&x, div)?,
        None => 0,
    };
    let cap = opt_u64(req, "cap")?.unwrap_or(0) as u128;
    let open = limit > 0 || cap > 0;
    if open && (limit == 0 || cap == 0) {
        return Err("open minting needs both the amount per mint and the number of mints".into());
    }
    if !open && premine == 0 {
        return Err("a dune with no premine and no open minting would never have any supply: give a premine or mint terms".into());
    }
    if limit > dunes::MAX_LIMIT {
        return Err("the amount per mint is too big".into());
    }
    if cap.checked_mul(limit).and_then(|x| x.checked_add(premine)).is_none() {
        return Err("premine + mints × amount per mint is more than a dune can hold: lower them".into());
    }
    let (hs, he, os, oe) = (opt_u64(req, "height_start")?, opt_u64(req, "height_end")?, opt_u64(req, "offset_start")?, opt_u64(req, "offset_end")?);
    if !open && (hs.is_some() || he.is_some() || os.is_some() || oe.is_some()) {
        return Err("mint windows only go with open minting".into());
    }
    if let (Some(a), Some(b)) = (hs, he) {
        if b <= a {
            return Err("the mint's end block must come after its start block".into());
        }
    }
    if let (Some(a), Some(b)) = (os, oe) {
        if b <= a {
            return Err("the mint's end offset must come after its start offset".into());
        }
    }
    let terms = open.then_some(dunes::Terms { cap: Some(cap), limit: Some(limit), height: (hs, he), offset: (os, oe) });
    let e = dunes::Etching {
        divisibility: (div > 0).then_some(div),
        dune: Some(v),
        spacers: (sp > 0).then_some(sp),
        symbol,
        terms,
        premine: (premine > 0).then_some(premine),
        turbo: false,
    };
    Ok(Asked { e, spaced: dunes::spaced_name(v, sp), premine, limit, cap })
}

/// `dunes.etch {name, symbol?, divisibility?, premine?, amount?, cap?, height_start?, height_end?, offset_start?,
/// offset_end?, chain?, send?, client_ref?}`: built and shown with its fee; sent with `send: true`.
pub fn etch(node: &Node, req: &Value) -> Result<Value, String> {
    let (p, _, tip) = doge_here(node, s(req, "chain").as_deref())?;
    let a = asked_etching(node, p, tip, req)?;
    let name = a.e.dune.map(dunes::dune_name).unwrap_or_default();
    etch_free_here(&load(node), p.key, &name)?;
    let script = dunes::etch_script(&a.e);
    if script.len() > MAX_OP_RETURN_RELAY {
        return Err(format!("this etching's dunestone is {} bytes and Dogecoin nodes relay at most {MAX_OP_RETURN_RELAY}: shorten the name, or leave out a mint window", script.len()));
    }
    let (sk, pk) = wallet_key(node, p)?;
    let own = p2pkh_of(&pk);
    let outs = vec![TxOutSpec { value: 0, script: script.clone() }, TxOutSpec { value: POSTAGE, script: own.clone() }];
    let clean = coins(node, p, &pk);
    let values: std::collections::HashMap<OutPoint, u64> = clean.iter().map(|u| (u.outpoint, u.value)).collect();
    let tx = build(node, p, &sk, Vec::new(), clean, outs, &own)?;
    check_etch(node, p, &tx, &script, &own, &a.e)?;
    let fee = fee_of(&tx, &values);
    let div = a.e.divisibility.unwrap_or(0);
    let mut v = json!({
        "chain": p.key, "kind": "dune-etch", "spaced_name": a.spaced, "symbol": a.e.symbol.map(|c| c.to_string()), "divisibility": div,
        "premine": units_text(a.premine, div), "amount_per_mint": units_text(a.limit, div), "mints": a.cap.to_string(),
        "supply": units_text(a.premine + a.cap * a.limit, div),
        "terms": a.e.terms.map(|t| json!({"height_start": t.height.0, "height_end": t.height.1, "offset_start": t.offset.0, "offset_end": t.offset.1})),
        "dunestone_bytes": script.len(), "postage": POSTAGE, "fee": fee, "cost": fee + POSTAGE, "txid": tx.txid.to_hex(), "size": tx.raw.len(),
        "note": "The name is checked against the blocks read so far: an etching of the same name in an earlier block (from elsewhere) would make this one count for nothing.",
    });
    if req["send"] == true {
        let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
        // Again under the gate: two etchings of one name asked at once both passed the check above.
        etch_free_here(&load(node), p.key, &name)?;
        crate::receipts::signed(node, p.key, &tx.txid);
        let txid = crate::swaps::send(node, p, &tx)?;
        v["txid"] = json!(txid);
        v["sent"] = json!(true);
        let job = json!({"id": format!("etch-{txid}"), "kind": "dune-etch", "chain": p.key, "spaced_name": a.spaced, "name": name, "at": now(),
                         "txs": [{"txid": txid, "raw": hex::encode(&tx.raw), "sent_at": now()}], "state": "sent", "total": 1});
        save_job(node, job);
        let _ = node.app.event("wallet", &format!("etched dune {} on {} ({txid})", a.spaced, p.name));
    }
    Ok(v)
}

/// Why an etching built isn't what was asked (Err), read back by the index's own parser.
fn check_etch(node: &Node, p: &ChainParams, tx: &Tx, script: &[u8], own: &[u8], want: &dunes::Etching) -> Result<(), String> {
    let o = &tx.outputs;
    if o.len() < 2 || o.len() > 3 || o[0].script_pubkey != script || o[0].value != 0 || o[1].script_pubkey != own || o[1].value != POSTAGE {
        return Err("the transaction built isn't laid out as an etching (dunestone, this wallet, change): nothing sent".into());
    }
    if o.get(2).is_some_and(|c| c.script_pubkey != own) {
        return Err("the transaction built sends its change somewhere else than this wallet: nothing sent".into());
    }
    for i in &tx.inputs {
        if !dunes::balances_on(&node.chain, p.chain_no, &i.prevout).is_empty() {
            return Err("a coin paying for the etching holds dunes: nothing sent".into());
        }
    }
    let stone = dunes::Dunestone::from_tx(tx).ok_or("the transaction built carries no dunestone: nothing sent")?;
    if stone.cenotaph {
        return Err("the dunestone built reads as a cenotaph: nothing sent".into());
    }
    let got = stone.etching.ok_or("the dunestone built reads as no etching: nothing sent")?;
    if dunes::etch_script(&got) != script || got.dune != want.dune || got.terms != want.terms {
        return Err("the dunestone built doesn't read back as the etching asked for: nothing sent".into());
    }
    let premine: u128 = stone.edicts.iter().filter(|e| e.id == 0 && e.output == 1).map(|e| e.amount).sum();
    if premine != want.premine.unwrap_or(0) || stone.edicts.len() != usize::from(premine > 0) {
        return Err("the dunestone built doesn't send the premine to this wallet's output: nothing sent".into());
    }
    Ok(())
}

fn fee_of(tx: &Tx, values: &std::collections::HashMap<OutPoint, u64>) -> u64 {
    let ins: u64 = tx.inputs.iter().filter_map(|i| values.get(&i.prevout)).sum();
    ins.saturating_sub(tx.outputs.iter().map(|o| o.value).sum())
}

// ---------------- minting ----------------

/// The mint amount of dune `id` in the next block, and how many mints are left (None: no cap).
fn mint_terms(node: &Node, p: &ChainParams, id: u128, tip: u32) -> Result<(dunes::Entry, u128, Option<u128>), String> {
    let e = dunes::entry(&node.chain, p.chain_no, id).ok_or("no such dune")?;
    let amount = e.mintable(tip as u64 + 1)?;
    let left = e.terms.and_then(|t| t.cap).map(|c| c.saturating_sub(e.mints));
    Ok((e, amount, left))
}

/// One mint transaction of dune `id` (`amount` to `to`) spending `coin` (and nothing else), checked.
fn mint_tx(node: &Node, p: &ChainParams, sk: &arcade_wallet::SecretKey, own: &[u8], id: u128, amount: u128, to: &[u8], coin: Utxo) -> Result<Tx, String> {
    let script = dunes::mint_script(id, amount, 1);
    let outs = vec![TxOutSpec { value: 0, script: script.clone() }, TxOutSpec { value: POSTAGE, script: to.to_vec() }];
    let tx = build(node, p, sk, vec![coin.clone()], Vec::new(), outs, own)?;
    if tx.inputs.len() != 1 || tx.inputs[0].prevout != coin.outpoint {
        return Err("the mint built spends other coins than its own: nothing sent".into());
    }
    let o = &tx.outputs;
    if o.len() < 2 || o.len() > 3 || o[0].script_pubkey != script || o[0].value != 0 || o[1].script_pubkey != to || o[1].value != POSTAGE || o.get(2).is_some_and(|c| c.script_pubkey != own) {
        return Err("the mint built isn't laid out as a mint (dunestone, recipient, change): nothing sent".into());
    }
    let stone = dunes::Dunestone::from_tx(&tx).ok_or("the mint built carries no dunestone: nothing sent")?;
    let mut mintable = BTreeMap::new();
    mintable.insert(id, amount);
    let out = dunes::apply(&tx, Some(&stone), BTreeMap::new(), mintable, None);
    let mut want = BTreeMap::new();
    want.insert(id, amount);
    if out.cenotaph || !out.burned.is_empty() || out.minted.get(&id) != Some(&amount) || out.allocated.get(1) != Some(&want) || out.allocated.iter().skip(2).any(|m| !m.is_empty()) {
        return Err("the mint built doesn't claim the mint amount to the recipient by the index's rules: nothing sent".into());
    }
    Ok(tx)
}

/// What one mint transaction costs on top of its coin: the fee, from a mint built over a stand-in coin (never sent).
fn per_mint_value(node: &Node, p: &ChainParams, sk: &arcade_wallet::SecretKey, own: &[u8], id: u128, amount: u128) -> Result<u64, String> {
    let big = Utxo { outpoint: OutPoint { txid: Hash256([0x11; 32]), vout: 0 }, value: 100_000_000, script: own.to_vec() };
    let tx = mint_tx(node, p, sk, own, id, amount, own, big.clone())?;
    let fee = big.value - tx.outputs.iter().map(|o| o.value).sum::<u64>();
    // The coin each mint spends: the postage and that fee, and no change (a change output would raise the fee).
    let need = POSTAGE + fee;
    let exact = mint_tx(node, p, sk, own, id, amount, own, Utxo { value: need, ..big })?;
    if exact.outputs.len() != 2 {
        return Err("a mint's coin can't be sized without change: nothing sent".into());
    }
    Ok(need)
}

/// `dunes.mint {dune, per_wallet?, to?: [address], chain?, send?, client_ref?}`: `per_wallet` mints (default 1) to
/// each address in `to` (default this wallet's own), built and shown with the cost; started with `send: true`.
pub fn mint(node: &Node, req: &Value) -> Result<Value, String> {
    let (p, _, tip) = doge_here(node, s(req, "chain").as_deref())?;
    let c = p.chain_no;
    let id = dunes::resolve(&node.chain, c, &s(req, "dune").ok_or("dune required (its id BLOCK:TX or name)")?).ok_or("no such dune")?;
    let (e, amount, left) = mint_terms(node, p, id, tip)?;
    let spaced = dunes::spaced_name(e.dune, e.spacers);
    let per = opt_u64(req, "per_wallet")?.unwrap_or(1);
    if per == 0 {
        return Err("mints per wallet: at least 1".into());
    }
    let (sk, pk) = wallet_key(node, p)?;
    let own = p2pkh_of(&pk);
    let mut to: Vec<(String, Vec<u8>)> = Vec::new();
    if let Some(list) = req["to"].as_array().filter(|l| !l.is_empty()) {
        if list.len() > MOST_WALLETS {
            return Err(format!("at most {MOST_WALLETS} wallets in one mint"));
        }
        for a in list {
            let a = a.as_str().ok_or("to: a list of addresses or @tags")?.trim().to_string();
            // An @tag: its holder's address on this chain (as a payment).
            let a = crate::coinsend::inscribe_to(node, p, &a)?;
            let script = arcade_ledger::address::script_for_address(p, &a).ok_or_else(|| format!("{a} is not a {} address", p.name))?;
            to.push((a, script));
        }
    } else {
        let a = arcade_ledger::address::address_of(&own, p).unwrap_or_default();
        to.push((a, own.clone()));
    }
    let total = per.checked_mul(to.len() as u64).ok_or("too many mints")?;
    if total > MOST_MINTS {
        return Err(format!("at most {MOST_MINTS} mints in one go"));
    }
    mints_fit(left, pending_mints(node, p.key, id), total, &spaced)?;
    let need = per_mint_value(node, p, &sk, &own, id, amount)?;
    let div = e.divisibility;
    let mut v = json!({
        "chain": p.key, "kind": "dune-mint", "dune": dunes::id_text(id), "spaced_name": spaced, "symbol": e.symbol.map(|x| x.to_string()), "divisibility": div,
        "amount_per_mint": units_text(amount, div), "mints": total, "per_wallet": per,
        "wallets": to.iter().map(|t| t.0.clone()).collect::<Vec<_>>(), "mints_left": left.map(|l| l.to_string()),
        "received": units_text(amount * total as u128, div), "postage": POSTAGE,
    });
    let clean = coins(node, p, &pk);
    let values: std::collections::HashMap<OutPoint, u64> = clean.iter().map(|u| (u.outpoint, u.value)).collect();
    if total == 1 {
        // One mint: straight from the wallet's clean coins.
        let script = dunes::mint_script(id, amount, 1);
        let outs = vec![TxOutSpec { value: 0, script }, TxOutSpec { value: POSTAGE, script: to[0].1.clone() }];
        let tx = build(node, p, &sk, Vec::new(), clean, outs, &own)?;
        check_one_mint(&tx, id, amount, &to[0].1, &own)?;
        let fee = fee_of(&tx, &values);
        v["fee"] = json!(fee);
        v["cost"] = json!(fee + POSTAGE);
        v["txid"] = json!(tx.txid.to_hex());
        v["how"] = json!("one transaction");
        if req["send"] == true {
            let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
            // Again under the gate, where jobs are saved: two mints asked at once both passed the check above.
            mints_fit(left, pending_mints(node, p.key, id), total, &spaced)?;
            crate::receipts::signed(node, p.key, &tx.txid);
            let txid = crate::swaps::send(node, p, &tx)?;
            v["txid"] = json!(txid);
            v["sent"] = json!(true);
            let job = json!({"id": format!("mint-{txid}"), "kind": "dune-mint", "chain": p.key, "dune": dunes::id_text(id), "spaced_name": spaced,
                             "amount": amount.to_string(), "at": now(), "total": 1, "state": "sent",
                             "slots": [{"to": to[0].0, "txid": txid, "raw": hex::encode(&tx.raw), "sent_at": now()}]});
            save_job(node, job);
            let _ = node.app.event("wallet", &format!("minted dune {spaced} on {} ({txid})", p.name));
        }
        return Ok(v);
    }
    // Several: a split transaction makes one coin per mint; the mints go once a block holds it.
    let outs: Vec<TxOutSpec> = (0..total).map(|_| TxOutSpec { value: need, script: own.clone() }).collect();
    let split = build(node, p, &sk, Vec::new(), clean, outs, &own)?;
    if split.outputs.iter().take(total as usize).any(|o| o.value != need || o.script_pubkey != own) || split.outputs.len() > total as usize + 1 {
        return Err("the split built isn't one coin per mint to this wallet: nothing sent".into());
    }
    let split_fee = fee_of(&split, &values);
    let mint_fees = (need - POSTAGE) * total;
    v["fee"] = json!(split_fee + mint_fees);
    v["cost"] = json!(split_fee + mint_fees + POSTAGE * total);
    v["how"] = json!(format!("a split transaction makes {total} coins, then once a block holds it all {total} mints go out at once"));
    v["split_txid"] = json!(split.txid.to_hex());
    if req["send"] == true {
        let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
        mints_fit(left, pending_mints(node, p.key, id), total, &spaced)?;
        crate::receipts::signed(node, p.key, &split.txid);
        let txid = crate::swaps::send(node, p, &split)?;
        let ops: Vec<OutPoint> = (0..total as u32).map(|vout| OutPoint { txid: split.txid, vout }).collect();
        let _ = crate::coinctl::freeze(node, p.key, &ops, true);
        let mut slots = Vec::new();
        for (addr, _) in &to {
            for _ in 0..per {
                slots.push(json!({"to": addr}));
            }
        }
        let job = json!({"id": format!("mint-{txid}"), "kind": "dune-mint", "chain": p.key, "dune": dunes::id_text(id), "spaced_name": spaced,
                         "amount": amount.to_string(), "at": now(), "total": total, "coin": need, "state": "waiting for the split to confirm",
                         "split": {"txid": txid, "raw": hex::encode(&split.raw), "sent_at": now()}, "slots": slots});
        save_job(node, job);
        v["sent"] = json!(true);
        v["split_txid"] = json!(txid);
        let _ = node.app.event("wallet", &format!("started {total} mints of dune {spaced} on {} (split {txid})", p.name));
    }
    Ok(v)
}

fn check_one_mint(tx: &Tx, id: u128, amount: u128, to: &[u8], own: &[u8]) -> Result<(), String> {
    let o = &tx.outputs;
    if o.len() < 2 || o.len() > 3 || o[0].value != 0 || o[0].script_pubkey != dunes::mint_script(id, amount, 1) || o[1].script_pubkey != to || o[1].value != POSTAGE || o.get(2).is_some_and(|c| c.script_pubkey != own) {
        return Err("the mint built isn't laid out as a mint (dunestone, recipient, change): nothing sent".into());
    }
    let stone = dunes::Dunestone::from_tx(tx).ok_or("the mint built carries no dunestone: nothing sent")?;
    let mut mintable = BTreeMap::new();
    mintable.insert(id, amount);
    let out = dunes::apply(tx, Some(&stone), BTreeMap::new(), mintable, None);
    if out.cenotaph || !out.burned.is_empty() || out.minted.get(&id) != Some(&amount) || out.allocated.iter().skip(2).any(|m| !m.is_empty()) {
        return Err("the mint built doesn't claim the mint amount to the recipient by the index's rules: nothing sent".into());
    }
    Ok(())
}

// ---------------- jobs ----------------

fn load(node: &Node) -> Vec<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, JOBS_KEY)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn store(node: &Node, jobs: &[Value]) {
    let keep = jobs.len().saturating_sub(JOBS_KEPT);
    let _ = node.app.store.write(|w| w.put(arcade_app::META, JOBS_KEY, &serde_json::to_vec(&jobs[keep..]).unwrap()));
}

fn save_job(node: &Node, job: Value) {
    let mut jobs = load(node);
    match jobs.iter().position(|j| j["id"] == job["id"]) {
        Some(i) => jobs[i] = job,
        None => jobs.push(job),
    }
    store(node, &jobs);
}

/// This wallet's mints of `id` sent or about to be, not in a block yet.
fn pending_mints(node: &Node, chain: &str, id: u128) -> u64 {
    let idt = dunes::id_text(id);
    load(node)
        .iter()
        .filter(|j| j["chain"] == chain && j["kind"] == "dune-mint" && j["dune"] == idt.as_str() && j["done"] != true)
        .map(|j| j["slots"].as_array().map(|s| s.iter().filter(|x| x["confirmed"] != true && x["skipped"] != true).count() as u64).unwrap_or(0))
        .sum()
}

/// Whether `total` more mints fit the `left` the dune's cap allows, besides the `pending` of this wallet's on their way.
fn mints_fit(left: Option<u128>, pending: u64, total: u64, spaced: &str) -> Result<(), String> {
    if let Some(l) = left {
        let free = l.saturating_sub(pending as u128);
        if total as u128 > free {
            return Err(format!("{spaced} has {free} mints left{}: ask for at most that many", if pending > 0 { format!(" (besides {pending} of yours on their way)") } else { String::new() }));
        }
    }
    Ok(())
}

/// Refused when this wallet has an etching of the same name (no spacers) on `chain` not in a block yet: the name
/// check reads blocks only, so a second etching would pay for a name the first one takes.
fn etch_free_here(jobs: &[Value], chain: &str, name: &str) -> Result<(), String> {
    let same = |j: &Value| {
        let n = j["name"].as_str().map(String::from).unwrap_or_else(|| j["spaced_name"].as_str().unwrap_or("").replace('•', ""));
        n == name
    };
    match jobs.iter().find(|j| j["chain"] == chain && j["kind"] == "dune-etch" && j["done"] != true && same(j)) {
        Some(j) => Err(format!("an etching of {} from this wallet is on its way ({}): wait for its block under Jobs", j["spaced_name"].as_str().unwrap_or(name), j["txs"][0]["txid"].as_str().unwrap_or("?"))),
        None => Ok(()),
    }
}

fn confirmed(node: &Node, p: &ChainParams, txid: &str) -> bool {
    Hash256::from_hex(txid).ok().is_some_and(|t| node.chain.tx_raw(p, &t).ok().flatten().is_some())
}

/// A transaction of a job: in a block (true), waiting, or sent again when it has been in no pool too long.
fn watch(node: &Node, p: &ChainParams, t: &mut Value) -> bool {
    let Some(txid) = t["txid"].as_str().map(String::from) else { return false };
    if confirmed(node, p, &txid) {
        t["confirmed"] = json!(true);
        return true;
    }
    if now().saturating_sub(t["sent_at"].as_u64().unwrap_or(0)) > RESEND_AFTER {
        if let Ok(raw) = hex::decode(t["raw"].as_str().unwrap_or("")) {
            let _ = crate::swaps::send_raw(node, p, &raw);
        }
        t["sent_at"] = json!(now());
    }
    false
}

/// One pass over the jobs not done: etchings and single mints are watched into a block; a mint job's mints go out
/// once its split is in a block (those the dune's cap still allows), then are watched into blocks.
fn pass(node: &Node) {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut jobs = load(node);
    let mut changed = false;
    for j in jobs.iter_mut().filter(|j| j["done"] != true) {
        let Some(p) = j["chain"].as_str().and_then(crate::chains::find) else { continue };
        let before = j.clone();
        match j["kind"].as_str() {
            Some("dune-etch") => {
                let mut t = j["txs"][0].clone();
                if !t.is_null() {
                    let in_block = watch(node, p, &mut t);
                    j["txs"][0] = t.clone();
                    if in_block {
                        j["done"] = json!(true);
                        let etched = Hash256::from_hex(t["txid"].as_str().unwrap_or("")).ok().and_then(|tx| dunes::etched_by(&node.chain, p.chain_no, &tx));
                        j["state"] = json!(match etched {
                            Some(id) => format!("etched as {}", dunes::id_text(id)),
                            None => "in a block, but not an etching by the Dunes index (the name was taken first, or it fell below the shortest at that height): no dune made".into(),
                        });
                        if let Some(id) = etched {
                            j["dune"] = json!(dunes::id_text(id));
                        }
                    }
                }
            }
            Some("dune-mint") => mint_pass(node, p, j),
            _ => {}
        }
        changed |= *j != before;
    }
    if changed {
        store(node, &jobs);
    }
}

fn mint_pass(node: &Node, p: &'static ChainParams, j: &mut Value) {
    // A single mint (or the mints once sent): watched into blocks.
    let split_in = match j["split"].as_object() {
        None => true,
        Some(_) => {
            let mut sp = j["split"].clone();
            let ok = watch(node, p, &mut sp);
            j["split"] = sp;
            ok
        }
    };
    if !split_in {
        return;
    }
    let total = j["slots"].as_array().map(|s| s.len()).unwrap_or(0);
    let unsent: Vec<usize> = (0..total).filter(|i| j["slots"][*i]["txid"].is_null() && j["slots"][*i]["skipped"] != true).collect();
    if !unsent.is_empty() {
        let Ok((sk, pk)) = wallet_key(node, p) else { return };
        let own = p2pkh_of(&pk);
        let Some(id) = j["dune"].as_str().and_then(dunes::parse_id) else { return };
        let amount: u128 = j["amount"].as_str().and_then(|x| x.parse().ok()).unwrap_or(0);
        let coin_value = j["coin"].as_u64().unwrap_or(0);
        let split = Hash256::from_hex(j["split"]["txid"].as_str().unwrap_or("")).ok();
        let tip = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height).unwrap_or(0);
        // Mints left by the index (the ones of this job already in blocks are counted there).
        let left = match mint_terms(node, p, id, tip) {
            Ok((_, a, l)) if a == amount => l,
            Ok(_) => Some(0),
            Err(_) => Some(0),
        };
        let in_flight = (0..total).filter(|i| !j["slots"][*i]["txid"].is_null() && j["slots"][*i]["confirmed"] != true).count() as u128;
        let mut room = left.map(|l| l.saturating_sub(in_flight));
        let mut let_go = Vec::new();
        for i in unsent {
            let op = OutPoint { txid: split.unwrap_or(Hash256([0; 32])), vout: i as u32 };
            if room == Some(0) || split.is_none() {
                j["slots"][i]["skipped"] = json!(true);
                j["slots"][i]["why"] = json!("the dune's mints ran out (or closed) before this one went: its coin goes back to the wallet");
                let_go.push(op);
                continue;
            }
            let to = j["slots"][i]["to"].as_str().unwrap_or("").to_string();
            let Some(script) = arcade_ledger::address::script_for_address(p, &to) else {
                j["slots"][i]["skipped"] = json!(true);
                j["slots"][i]["why"] = json!("not an address");
                let_go.push(op);
                continue;
            };
            let coin = Utxo { outpoint: op, value: coin_value, script: own.clone() };
            match mint_tx(node, p, &sk, &own, id, amount, &script, coin) {
                Ok(tx) => {
                    crate::receipts::signed(node, p.key, &tx.txid);
                    j["slots"][i]["txid"] = json!(tx.txid.to_hex());
                    j["slots"][i]["raw"] = json!(hex::encode(&tx.raw));
                    j["slots"][i]["sent_at"] = json!(now());
                    if let Err(e) = crate::swaps::send(node, p, &tx) {
                        j["slots"][i]["error"] = json!(e);
                    }
                    let_go.push(op);
                    room = room.map(|r| r - 1);
                }
                Err(e) => {
                    j["slots"][i]["skipped"] = json!(true);
                    j["slots"][i]["why"] = json!(e);
                    let_go.push(op);
                }
            }
        }
        if !let_go.is_empty() {
            let _ = crate::coinctl::freeze(node, p.key, &let_go, false);
        }
    }
    let mut done_n = 0;
    let mut out_n = 0;
    for i in 0..total {
        let mut t = j["slots"][i].clone();
        if t["skipped"] == true {
            continue;
        }
        if !t["txid"].is_null() {
            out_n += 1;
            if t["confirmed"] == true || watch(node, p, &mut t) {
                done_n += 1;
            }
        }
        j["slots"][i] = t;
    }
    let skipped = (0..total).filter(|i| j["slots"][*i]["skipped"] == true).count();
    j["sent"] = json!(out_n);
    j["confirmed"] = json!(done_n);
    j["skipped"] = json!(skipped);
    j["state"] = json!(if done_n + skipped == total {
        if skipped > 0 { format!("{done_n} minted, {skipped} not sent (mints ran out)") } else { format!("all {done_n} minted") }
    } else {
        format!("{done_n} of {total} in blocks, {} sent", out_n)
    });
    if done_n + skipped == total {
        j["done"] = json!(true);
    }
}

/// `dunes.job_stop {id}`: stop a dune mint job. Its mints not sent yet are left out and their coins (from the split)
/// are let go to the wallet again; mints already out finish and are watched into blocks as before.
pub fn job_stop(node: &Node, req: &Value) -> Result<Value, String> {
    let id = s(req, "id").ok_or("id required")?;
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut jobs = load(node);
    let j = jobs.iter_mut().find(|j| j["id"] == id.as_str()).ok_or("no such dune job")?;
    if j["kind"] != "dune-mint" {
        return Err("an etching is one transaction: there is nothing of it to stop".into());
    }
    if j["done"] == true {
        return Ok(json!({"id": id, "stopped": 0, "note": "That job is done already."}));
    }
    let p = j["chain"].as_str().and_then(crate::chains::find).ok_or("unknown chain")?;
    let split = Hash256::from_hex(j["split"]["txid"].as_str().unwrap_or("")).ok();
    let total = j["slots"].as_array().map(|s| s.len()).unwrap_or(0);
    let mut let_go = Vec::new();
    for i in 0..total {
        if j["slots"][i]["txid"].is_null() && j["slots"][i]["skipped"] != true {
            j["slots"][i]["skipped"] = json!(true);
            j["slots"][i]["why"] = json!("stopped: its coin goes back to the wallet");
            if let Some(t) = split {
                let_go.push(OutPoint { txid: t, vout: i as u32 });
            }
        }
    }
    j["stopped"] = json!(true);
    let n = let_go.len();
    if !let_go.is_empty() {
        let _ = crate::coinctl::freeze(node, p.key, &let_go, false);
    }
    store(node, &jobs);
    Ok(json!({"id": id, "stopped": n, "note": format!("Stopped: {n} mints not sent are left out and their coins are the wallet's again; mints already out finish.")}))
}

/// `dunes.jobs {chain?}`: this wallet's etchings and mint jobs, newest first, with their progress (no raw bytes).
pub fn jobs(node: &Node, req: &Value) -> Result<Value, String> {
    let chain = s(req, "chain");
    let mut list: Vec<Value> = load(node)
        .into_iter()
        .rev()
        .filter(|j| chain.as_deref().is_none_or(|c| j["chain"] == c))
        .map(|mut j| {
            if let Some(o) = j.as_object_mut() {
                o.remove("raw");
            }
            for k in ["split"] {
                if let Some(o) = j[k].as_object_mut() {
                    o.remove("raw");
                }
            }
            for k in ["slots", "txs"] {
                if let Some(a) = j[k].as_array_mut() {
                    for t in a {
                        if let Some(o) = t.as_object_mut() {
                            o.remove("raw");
                        }
                    }
                }
            }
            j
        })
        .collect();
    list.truncate(100);
    Ok(json!({"jobs": list}))
}

/// Every 15 seconds while the arcade runs: the dune jobs not done go on (after a restart too: what was signed is kept).
pub fn run(node: Arc<Node>) {
    loop {
        for _ in 0..15 {
            if crate::STOP_ASKED.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        if node.app.has_wallet().ok() != Some(true) {
            continue;
        }
        if load(&node).iter().any(|j| j["done"] != true) {
            pass(&node);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second etching of a name this wallet's first etching hasn't got into a block yet is refused, by its name
    /// with or without spacers (jobs saved before the name was kept are read by their spaced name); a done one, another
    /// chain or another name is not in the way.
    #[test]
    fn an_unfinished_etching_holds_its_name() {
        let jobs = vec![
            json!({"kind": "dune-etch", "chain": "doge", "spaced_name": "DOGE•TO•THE•MOON", "txs": [{"txid": "aa"}], "state": "sent"}),
            json!({"kind": "dune-etch", "chain": "doge", "spaced_name": "OLD•ONE", "name": "OLDONE", "done": true}),
        ];
        assert!(etch_free_here(&jobs, "doge", "DOGETOTHEMOON").unwrap_err().contains("aa"));
        assert!(etch_free_here(&jobs, "doge", "OLDONE").is_ok());
        assert!(etch_free_here(&jobs, "doge", "OTHERNAME").is_ok());
        assert!(etch_free_here(&jobs, "dogetest", "DOGETOTHEMOON").is_ok());
        let named = vec![json!({"kind": "dune-etch", "chain": "doge", "spaced_name": "A•B", "name": "AB"})];
        assert!(etch_free_here(&named, "doge", "AB").is_err());
    }

    /// The cap counts this wallet's mints on their way: no cap is always room, and a cap is shared between them.
    #[test]
    fn mints_on_their_way_count_against_the_cap() {
        assert!(mints_fit(None, 5, 2_000, "X").is_ok());
        assert!(mints_fit(Some(10), 0, 10, "X").is_ok());
        assert!(mints_fit(Some(10), 4, 6, "X").is_ok());
        let e = mints_fit(Some(10), 4, 7, "X").unwrap_err();
        assert!(e.contains("6 mints left") && e.contains("besides 4"), "{e}");
        assert!(mints_fit(Some(3), 5, 1, "X").is_err());
    }
}
