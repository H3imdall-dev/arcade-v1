//! Token sends from this arcade's wallet.
//!
//! Arcade tokens (the arcade ledger, home chain): one transaction, the ledger's simple send (walletsvc builds it as
//! a page's send is built).
//!
//! PRC-20 / DRC-20 (a chain's ord tokens): a transfer note `{"p":..,"op":"transfer","tick":..,"amt":..}` inscribed
//! to the wallet's own address (commit and reveal) makes that much transferable; once the tokens index has read the
//! reveal's block, the note's coin is sent to the recipient, and the tokens go with it. From the wallet's address
//! holding the tokens (`from`: any of its addresses, any kind; default key 0's Legacy one): the note is inscribed to
//! that address (paid from key 0's Legacy coins, as an inscription is written), and its coin is sent with that
//! address's key. A chain kept here with its tokens index. Each send is a job kept in the arcade's store and stepped by a
//! thread (a restart picks it up again); `token20.sends` lists them.
//!
//! LTC-20 (Litecoin; any chain of ord's Taproot kind with a token protocol): the same two steps, the note written as a
//! Taproot inscription by crate::doginals (its journal, retries and Stop), paid from the wallet's free coins of any
//! address kind. Its index reads no other kind of note.

use crate::node::Node;
use crate::swaps::{build, build_keys, coins, depth, p2pkh_of, script_coins, send, send_raw, soft_dust, wallet_key, CTYPE, POSTAGE, SOFT_DUST, STEP_FEE};
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, OutPoint};
use arcade_wallet::tx::{TxOutSpec, Utxo};
use serde_json::{json, Value};
use std::sync::Arc;

const KEY: &str = "t20send:";

fn now() -> u32 {
    arcade_app::now() as u32
}
fn put(node: &Node, v: &Value) {
    let k = format!("{KEY}{}", v["id"].as_str().unwrap_or(""));
    let _ = node.app.store.write(|w| w.put(arcade_app::META, k.as_bytes(), v.to_string().as_bytes()));
}
fn all(node: &Node) -> Vec<Value> {
    let mut v: Vec<Value> = node.app.store.read(|r| r.scan_prefix(arcade_app::META, KEY.as_bytes())).unwrap_or_default()
        .into_iter().filter_map(|(_, v)| serde_json::from_slice(&v).ok()).collect();
    v.sort_by_key(|j| std::cmp::Reverse(j["at"].as_u64().unwrap_or(0)));
    v
}

/// An arcade token: `units` of property `pid` to `to`, on the home chain's ledger, or on the ARCADE chain's when `chain`
/// names it (installed or borrowed). Built, and sent when `send`.
pub fn ledger_send(node: &Node, pid: u32, units: u64, to: &str, send: bool, chain: Option<&str>) -> Result<Value, String> {
    if units == 0 {
        return Err("send at least one unit".into());
    }
    let p = match chain.filter(|c| !c.is_empty()) {
        None => node.params,
        Some(k) => crate::chains::find(k).ok_or_else(|| format!("unknown chain {k}"))?,
    };
    let arcade = crate::arcsvc::defined().is_some_and(|d| d.chain_no == p.chain_no);
    let (txid, fee, outputs) = if arcade {
        crate::walletsvc::arc_token_send(node, p, pid, units, to, send)?
    } else if p.chain_no == node.params.chain_no {
        crate::walletsvc::token_send(node, pid, units, to, send)?
    } else {
        return Err(format!("arcade tokens are sent on {} or the ARCADE chain, not {}", node.params.name, p.name));
    };
    Ok(json!({"chain": p.key, "propertyid": pid, "units": units, "to": to, "fee": fee, "outputs": outputs, "txid": if send { json!(txid) } else { Value::Null }, "sent": send}))
}

/// linsc.send: one arcade inscription (INSC, e.g. a game item) from this wallet to `to`, on the home chain's ledger or
/// the ARCADE chain's, as a page's approved request sends it (walletsvc).
pub fn linsc_send(node: &Node, id: &str, to: &str, send: bool, chain: Option<&str>) -> Result<Value, String> {
    let p = match chain.filter(|c| !c.is_empty()) {
        None => node.params,
        Some(k) => crate::chains::find(k).ok_or_else(|| format!("unknown chain {k}"))?,
    };
    let arcade = crate::arcsvc::defined().is_some_and(|d| d.chain_no == p.chain_no);
    let (txid, fee, outputs) = if arcade {
        crate::walletsvc::arc_send(node, p, &json!({"kind": "inscription", "inscription": id, "to": to}), send)?
    } else if p.chain_no == node.params.chain_no {
        crate::walletsvc::insc_send(node, id, to, send)?
    } else {
        return Err(format!("arcade inscriptions are sent on {} or the ARCADE chain, not {}", node.params.name, p.name));
    };
    Ok(json!({"chain": p.key, "inscription": id, "to": to, "fee": fee, "outputs": outputs, "txid": if send { json!(txid) } else { Value::Null }, "sent": send}))
}

/// What a PRC-20 / DRC-20 send needs: the chain, its protocol, the wallet's key and address, the tick's decimals and
/// the amount in base units, checked against what the address holds free (not already in a transfer note).
struct T20 {
    p: &'static ChainParams,
    proto: &'static str,
    sk: arcade_wallet::SecretKey,
    pk: arcade_wallet::secp256k1::PublicKey,
    tick: String,
    amount: String,
    dec: u32,
    /// The address holding the tokens (the note is inscribed to it, and its coin sent from it), and its script.
    from: String,
    from_script: Vec<u8>,
}

/// The key a token send uses: `key` (an own-key swap order's, 32 bytes of hex: swaps.rs) or this wallet's.
fn key_or_wallet(node: &Node, p: &ChainParams, key: Option<&str>) -> Result<(arcade_wallet::SecretKey, arcade_wallet::secp256k1::PublicKey), String> {
    match key {
        Some(h) => {
            let sk = arcade_wallet::SecretKey::from_slice(&hex::decode(h).map_err(|_| "bad key")?).map_err(|_| "bad key")?;
            Ok((sk, arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk)))
        }
        None => wallet_key(node, p),
    }
}

/// (overall, transferable) of `tick` in an explorer.address answer.
fn held_of(held: &Value, tick: &str) -> Option<(u128, u128)> {
    let t = held["tokens"].as_array()?.iter().find(|t| t["tick"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(tick)))?;
    let n = |k: &str| t[k].as_str().and_then(|x| x.parse::<u128>().ok()).unwrap_or(0);
    Some((n("overall"), n("transferable")))
}

fn t20(node: &Node, chain: &str, tick: &str, amount: &str, to: &str, key: Option<&str>, from: Option<&str>) -> Result<T20, String> {
    let p = crate::chains::find(chain).ok_or_else(|| format!("unknown chain {chain}"))?;
    let proto = arcade_ledger::tokens::protocol(p).ok_or_else(|| format!("no PRC-20 / DRC-20 on {}", p.name))?.0;
    // Installed, or borrowed (borrowed = installed, batch 6: the coins from a lender, each checked against its block;
    // the transactions built and signed here, sent through the lenders).
    if !crate::borrow::is_borrowed(p.key) && !crate::chains::kept(node, p) {
        return Err(format!("{} is neither installed nor borrowed here: a token send spends this arcade's own coins of it", p.name));
    }
    // The tick and the balance: from this arcade's tokens index, else from an arcade on the mesh that keeps it
    // (explorer.token / explorer.address answer either way).
    let info = crate::explorer::handle(node, "explorer.token", &json!({"chain": p.key, "tick": tick}))
        .ok().filter(|v| v["tick"].is_string()).ok_or_else(|| format!("no token {tick} on {} (or no arcade keeping its tokens index answered)", p.name))?;
    let dec = info["dec"].as_u64().unwrap_or(18) as u32;
    let amount = amount.trim().to_string();
    let n = arcade_ledger::tokens::num(&amount).ok_or("an amount is a number, for example 100 or 2.5")?;
    let base = n.units(dec).filter(|u| *u > 0).ok_or_else(|| format!("{tick} has {dec} decimals: that amount doesn't fit"))?;
    let (sk, pk) = key_or_wallet(node, p, key)?;
    // On a Taproot chain the tokens are as likely on any of the wallet's address kinds: without `from`, the first of its
    // addresses holding enough, or else the one holding the most (so the refusal below names a real balance).
    let found = (from.is_none_or(|f| f.trim().is_empty()) && key.is_none() && arcade_ledger::ord::dialect(p) == arcade_ledger::ord::Dialect::Ord).then(|| {
        let mut most: Option<(String, u128)> = None;
        for (a, _) in crate::coinsend::own_scripts(node, p).ok()? {
            let free = crate::explorer::handle(node, "explorer.address", &json!({"chain": p.key, "address": a})).ok()
                .and_then(|held| held_of(&held, tick)).map_or(0, |(o, tr)| o.saturating_sub(tr));
            if free >= base {
                return Some(a);
            }
            if free > most.as_ref().map_or(0, |m| m.1) {
                most = Some((a, free));
            }
        }
        most.map(|m| m.0)
    }).flatten();
    let from = found.as_deref().or(from);
    let (addr, from_script) = match from.map(str::trim).filter(|f| !f.is_empty() && key.is_none()) {
        Some(f) => {
            let sc = crate::coinsend::own_scripts(node, p)?.into_iter().find(|(a, _)| a == f).map(|(_, s)| s)
                .ok_or_else(|| format!("{f} is not one of this wallet's {} addresses", p.name))?;
            (f.to_string(), sc)
        }
        None => (arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize())), p2pkh_of(&pk)),
    };
    let held = crate::explorer::handle(node, "explorer.address", &json!({"chain": p.key, "address": addr})).map_err(|e| format!("this wallet's tokens can't be read right now: {e}"))?;
    let (overall, transferable) = held_of(&held, tick).unwrap_or((0, 0));
    // Notes already waiting in jobs here count as taken too (their reveal may not be indexed yet).
    let waiting: u128 = all(node).iter().filter(|j| j["chain"] == p.key && job_from(j).map_or(from_script == p2pkh_of(&pk), |f| f == addr) && j["tick"].as_str().is_some_and(|t| t.eq_ignore_ascii_case(tick)) && j["step"] == "noted")
        .filter_map(|j| j["base"].as_str().and_then(|b| b.parse::<u128>().ok())).sum();
    let free = overall.saturating_sub(transferable).saturating_sub(waiting);
    if base > free {
        return Err(format!("this wallet's address {addr} has {} {tick} free to send: one send goes from one address", plain(free, dec)));
    }
    crate::coinsend::pay_script(p, to.trim())?;
    Ok(T20 { p, proto, sk, pk, tick: info["tick"].as_str().unwrap_or(tick).to_string(), amount, dec, from: addr, from_script })
}

/// Base units as the token's own decimal number.
fn plain(u: u128, dec: u32) -> String {
    let d = 10u128.pow(dec);
    let (w, f) = (u / d, u % d);
    if f == 0 {
        return w.to_string();
    }
    let fs = format!("{:0width$}", f, width = dec as usize);
    format!("{w}.{}", fs.trim_end_matches('0'))
}

fn note(t: &T20) -> String {
    json!({"p": t.proto, "op": "transfer", "tick": t.tick, "amt": t.amount}).to_string()
}

/// A PRC-20 / DRC-20 send: checked and priced (`send` false), or started (`send` true): the transfer note's commit and
/// reveal go out now, the send of its coin once the tokens index has read it.
pub fn t20_send(node: &Node, chain: &str, tick: &str, amount: &str, to: &str, go: bool, from: Option<&str>) -> Result<Value, String> {
    t20_send_from(node, chain, tick, amount, to, go, None, from)
}

/// The address a job's tokens are on, when it named one (jobs from before `from` are key 0's Legacy address).
fn job_from(j: &Value) -> Option<&str> {
    j["from"].as_str().filter(|f| !f.is_empty())
}

/// `t20_send` from `key` (an own-key swap order's: its fee, or its tokens back on release), kept in the job.
pub fn t20_send_with(node: &Node, chain: &str, tick: &str, amount: &str, to: &str, go: bool, key: Option<&str>) -> Result<Value, String> {
    t20_send_from(node, chain, tick, amount, to, go, key, None)
}

#[allow(clippy::too_many_arguments)]
fn t20_send_from(node: &Node, chain: &str, tick: &str, amount: &str, to: &str, go: bool, key: Option<&str>, from: Option<&str>) -> Result<Value, String> {
    // LTC-20 (Litecoin, like BRC-20) reads transfer notes from Taproot witness inscriptions only: ordwrite's scriptSig
    // kind would be paid for and never read (2026-12-04), so those chains' notes are written by crate::doginals.
    let witness = crate::chains::find(chain).is_some_and(|p| arcade_ledger::ord::dialect(p) == arcade_ledger::ord::Dialect::Ord);
    if witness && key.is_some() {
        return Err("a swap's own key can't write a Taproot transfer note here: nothing was sent".into());
    }
    let t = t20(node, chain, tick, amount, to, key, from)?;
    if witness {
        return tap_send(node, &t, to.trim(), go);
    }
    let p = t.p;
    let body = note(&t);
    let (per_kb, dust) = (crate::claims::FEE_PER_KB, crate::claims::DUST);
    let i = arcade_wallet::ordwrite::inscribe(p, &t.sk, &coins(node, p, &t.pk), CTYPE, body.as_bytes(), &t.from_script, POSTAGE, STEP_FEE, per_kb.max(crate::coinsend::fee_policy(p).floor_per_kb), dust, now())?;
    let commit_in: u64 = {
        let have = coins(node, p, &t.pk);
        i.commit.inputs.iter().filter_map(|x| have.iter().find(|c| c.outpoint == x.prevout).map(|c| c.value)).sum()
    };
    let commit_fee = commit_in.saturating_sub(i.commit.outputs.iter().map(|o| o.value).sum());
    // The note's coin goes to the recipient with the tokens; the last send's fee is about a step's.
    let cost = commit_fee + STEP_FEE + POSTAGE + STEP_FEE / 3 + if soft_dust(p) { SOFT_DUST } else { 0 };
    // Tokens on another of the wallet's addresses: the last step (the note's coin sent on) is paid by that address's
    // own tag slot, so it is checked now. Found only at that step, the note was already paid for and the tokens sat
    // in it until someone funded the slot.
    if t.from_script != p2pkh_of(&t.pk) {
        let (_, pk0) = wallet_key(node, p)?;
        let legacy0 = p2pkh_of(&pk0);
        let (_, own) = crate::coinsend::holder(node, p, &t.from_script, |s| Ok(script_coins(node, p, s, &legacy0)))?.ok_or("the address holding the tokens is not this wallet's")?;
        let free: u64 = crate::ordsafe::keep_free(node, p, own.coins).iter().map(|u| u.value).sum();
        let last = if soft_dust(p) { STEP_FEE / 3 + SOFT_DUST } else { arcade_wallet::tx::fee_for_size(p, 500, crate::coinsend::fee_policy(p).floor_per_kb.max(per_kb)) };
        if free < last {
            return Err(format!(
                "{} holds the tokens but only {} {} it can spend, and the last step's fee (about {}) is paid from that address: send it some {} first. Nothing was sent",
                t.from, arcade_ledger::amount::trimmed8(free), p.name, arcade_ledger::amount::trimmed8(last), p.name
            ));
        }
    }
    let mut v = json!({"chain": p.key, "tick": t.tick, "amount": t.amount, "to": to.trim(), "from": t.from, "note": body, "cost": cost,
                       "steps": "a transfer note inscribed to your address, then its coin sent with the tokens once a block holds it"});
    if !go {
        return Ok(v);
    }
    send(node, p, &i.commit)?;
    let reveal = send_raw(node, p, &i.reveal)?;
    let base = arcade_ledger::tokens::num(&t.amount).and_then(|n| n.units(t.dec)).unwrap_or(0);
    let id = arcade_mesh::random::hex(8);
    let job = json!({"id": id, "chain": p.key, "tick": t.tick, "amount": t.amount, "base": base.to_string(), "to": to.trim(),
                     "note_tx": reveal, "commit_tx": i.commit.txid.to_hex(), "step": "noted", "at": arcade_app::now(), "last": ""});
    let mut job = job;
    if t.from_script != p2pkh_of(&t.pk) {
        job["from"] = json!(t.from);
    }
    if let Some(k) = key {
        job["key"] = json!(k); // kept here; never listed (t20_sends)
    }
    put(node, &job);
    let _ = node.app.event("wallet", &format!("sending {} {} on {}: transfer note inscribed ({reveal})", t.amount, t.tick, p.name));
    v["id"] = json!(id);
    v["note_tx"] = json!(reveal);
    v["sent"] = json!(true);
    Ok(v)
}

/// What the note's coin is worth when it reaches the recipient: the note's own value, raised to the least the chain
/// relays to that address. (A note on a Taproot address holds 3,300 litoshis; a Legacy recipient's output takes 5,460,
/// and the send would be refused as dust after the note was paid for.)
fn delivered(p: &ChainParams, note: u64, to: &[u8]) -> u64 {
    note.max(arcade_wallet::ordtap::dust_on(p, to))
}

/// The last step's fee at most: the note's coin, two fee coins, the recipient and the change.
fn last_fee(node: &Node, p: &ChainParams) -> u64 {
    arcade_wallet::tx::fee_for_size(p, 10 + 3 * 148 + 2 * 43, crate::swaps::fee_kb(node, p).0).max(crate::swaps::fee_floor(p))
}

/// A send where the index reads Taproot notes (LTC-20): priced, or the note inscribed to the address holding the tokens.
/// Both steps' money is checked before the first goes out.
fn tap_send(node: &Node, t: &T20, to: &str, go: bool) -> Result<Value, String> {
    let p = t.p;
    let body = note(t);
    let to_script = crate::coinsend::pay_script(p, to)?;
    let note_value = arcade_wallet::ordtap::postage_on(p, &t.from_script);
    let q = crate::doginals::estimate(node, p.key, CTYPE, body.as_bytes(), &Default::default())?;
    let noting = q["fee"].as_u64().unwrap_or(0) + note_value;
    let last = last_fee(node, p) + (delivered(p, note_value, &to_script) - note_value);
    let (_, pk0) = wallet_key(node, p)?;
    let legacy0 = p2pkh_of(&pk0);
    let (_, own) = crate::coinsend::holder(node, p, &t.from_script, |s| Ok(script_coins(node, p, s, &legacy0)))?.ok_or("the address holding the tokens is not this wallet's")?;
    let free: u64 = crate::ordsafe::keep_free(node, p, own.coins).iter().map(|u| u.value).sum();
    let (purse, change) = crate::doginals::purse(node, p)?;
    // The note and the send may be paid from one tag slot's coins, or from two.
    let need = if own.kinds.iter().any(|(s, _)| *s == change) { noting + last } else { last };
    let amt = |v: u64| format!("{} {}", arcade_ledger::amount::trimmed8(v), crate::explorer::unit(p));
    if purse < noting {
        return Err(format!("the transfer note costs about {} and this wallet has {} free to spend. Nothing was sent", amt(noting), amt(purse)));
    }
    if free < need {
        return Err(format!(
            "{} holds the tokens but only {} it can spend, and about {} is paid from that wallet's coins: send it some {} first. Nothing was sent",
            t.from, amt(free), amt(need), crate::explorer::unit(p)
        ));
    }
    let mut v = json!({"chain": p.key, "tick": t.tick, "amount": t.amount, "to": to, "from": t.from, "note": body, "cost": noting + last,
                       "steps": "a transfer note inscribed to your address, then its coin sent with the tokens once a block holds it. Fees may be paid from any of this wallet's address types"});
    if !go {
        return Ok(v);
    }
    let id = arcade_mesh::random::hex(8);
    // The nonce: two sends of one amount are two notes, not one asked for twice.
    let x = crate::doginals::Extra { nonce: Some(format!("t20-{id}")), ..Default::default() };
    let r = crate::doginals::inscribe(node, p.key, CTYPE, body.as_bytes(), Some(&t.from), None, &x)?;
    let insc = r["id"].as_str().ok_or("the note has no id")?.to_string();
    let reveal = insc.trim_end_matches("i0").to_string();
    let base = arcade_ledger::tokens::num(&t.amount).and_then(|n| n.units(t.dec)).unwrap_or(0);
    put(node, &json!({"id": id, "chain": p.key, "tick": t.tick, "amount": t.amount, "base": base.to_string(), "to": to, "from": t.from,
                      "note_tx": reveal, "commit_tx": r["txids"][0], "insc": insc, "value": r["postage"], "step": "noted", "at": arcade_app::now(), "last": ""}));
    let _ = node.app.event("wallet", &format!("sending {} {} on {}: transfer note inscribed ({reveal})", t.amount, t.tick, p.name));
    v["id"] = json!(id);
    v["note_tx"] = json!(reveal);
    v["sent"] = json!(true);
    Ok(v)
}

pub fn t20_sends(node: &Node) -> Value {
    json!(all(node).into_iter().map(|mut j| {
        if let Some(m) = j.as_object_mut() {
            m.remove("key");
        }
        j
    }).collect::<Vec<_>>())
}

/// One step of a job: the note's coin to the recipient once the tokens index has read the note; done once that send
/// is in a block.
fn step(node: &Node, j: &mut Value) -> Result<(), String> {
    let p = crate::chains::find(j["chain"].as_str().unwrap_or("")).ok_or("unknown chain")?;
    match j["step"].as_str().unwrap_or("") {
        "noted" => {
            // A Taproot note stopped in the Inscribe tab before it went out: the send ends with it, the tokens untouched.
            if let Some(i) = j["insc"].as_str().and_then(|i| crate::doginals::status(node, Some(i)).ok()) {
                if i["state"] == "stopped" {
                    j["step"] = json!("stopped");
                    j["last"] = json!("the transfer note was stopped, so no tokens were sent");
                    return Ok(());
                }
                if i["state"] == "refused" {
                    return Err(i["note"].as_str().unwrap_or("the transfer note was refused").to_string());
                }
            }
            let note = Hash256::from_hex(j["note_tx"].as_str().unwrap_or("")).map_err(|_| "bad note txid")?;
            let d = depth(node, p, &note);
            if d < 1 {
                return Ok(());
            }
            // Sent only once the tokens index has read the note: this arcade's own, when it keeps one; else the
            // mesh's, given a block more (and the note shown as transferable there).
            // (Borrowed: our own copy's index, if any, is behind; the mesh's counts.)
            let indexes = if p.chain_no == node.params.chain_no { crate::chains::home_indexes(node) } else { node.extra.lock().unwrap().get(p.key).map(|r| r.indexes.clone()).unwrap_or_default() };
            let kept = !crate::borrow::is_borrowed(p.key) && indexes.iter().any(|i| i == "tokens");
            if kept {
                let tip = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height).unwrap_or(0);
                let read = node.chain.indexed_to(p.chain_no, crate::chains::indexer_name("tokens")).ok().flatten().unwrap_or(0);
                if read < tip + 1 - d {
                    return Ok(());
                }
                // A Taproot note the index read and didn't count (the tokens left in the meantime, say) moves nothing.
                if let Some(iid) = j["insc"].as_str().and_then(arcade_ledger::ord::parse_iid) {
                    if arcade_ledger::tokens::note(&node.chain, p.chain_no, &iid).is_none() {
                        return Err("the token index doesn't count this transfer note, so its coin is not sent: check the balance at the address it is on".into());
                    }
                }
            } else {
                if d < 2 {
                    return Ok(());
                }
                let (_, pk) = key_or_wallet(node, p, j["key"].as_str())?;
                let addr = job_from(j).map(String::from).unwrap_or_else(|| arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize())));
                let held = crate::explorer::handle(node, "explorer.address", &json!({"chain": p.key, "address": addr})).map_err(|e| e.to_string())?;
                let base: u128 = j["base"].as_str().and_then(|b| b.parse().ok()).unwrap_or(0);
                let noted = held["tokens"].as_array().into_iter().flatten()
                    .find(|t| t["tick"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(j["tick"].as_str().unwrap_or(""))))
                    .and_then(|t| t["transferable"].as_str().and_then(|x| x.parse::<u128>().ok())).unwrap_or(0);
                if noted < base {
                    return Ok(());
                }
            }
            let to = arcade_ledger::address::script_for_address(p, j["to"].as_str().unwrap_or("")).ok_or("bad address")?;
            let note_op = OutPoint { txid: note, vout: 0 };
            // A Taproot note's coin is worth what its reveal paid; a scriptSig one's always POSTAGE.
            let value = j["value"].as_u64().unwrap_or(POSTAGE);
            let out = if j["insc"].is_string() { delivered(p, value, &to) } else { value };
            let tx = match job_from(j) {
                // The note sits on the address holding the tokens: that address's key signs it, coins of its tag
                // slot (any kind) pay the fee, change back to its kind.
                Some(f) => {
                    let sc = crate::coinsend::own_scripts(node, p)?.into_iter().find(|(a, _)| a == f).map(|(_, s)| s)
                        .ok_or_else(|| format!("{f} is no longer one of this wallet's addresses (another account in use?)"))?;
                    let (_, pk0) = wallet_key(node, p)?;
                    let legacy0 = p2pkh_of(&pk0);
                    let (_, own) = crate::coinsend::holder(node, p, &sc, |s| Ok(script_coins(node, p, s, &legacy0)))?.ok_or("the note's address is not this wallet's")?;
                    let fee_coins: Vec<Utxo> = crate::ordsafe::keep_free(node, p, own.coins).into_iter().filter(|u| u.outpoint != note_op).collect();
                    let first = vec![Utxo { outpoint: note_op, value, script: sc }];
                    build_keys(node, p, &own.keys, first, fee_coins, vec![TxOutSpec { value: out, script: to }], &own.change.1)?
                }
                None => {
                    let (sk, pk) = key_or_wallet(node, p, j["key"].as_str())?;
                    let own = p2pkh_of(&pk);
                    let first = vec![Utxo { outpoint: note_op, value: POSTAGE, script: own.clone() }];
                    build(node, p, &sk, first, coins(node, p, &pk), vec![TxOutSpec { value: POSTAGE, script: to }], &own)?
                }
            };
            j["send_tx"] = json!(send(node, p, &tx)?);
            j["step"] = json!("sent");
            let _ = node.app.event("wallet", &format!("sent {} {} on {} to {} ({})", j["amount"].as_str().unwrap_or(""), j["tick"].as_str().unwrap_or(""), p.name, j["to"].as_str().unwrap_or(""), j["send_tx"].as_str().unwrap_or("")));
        }
        "sent" => {
            let s = Hash256::from_hex(j["send_tx"].as_str().unwrap_or("")).map_err(|_| "bad send txid")?;
            if depth(node, p, &s) >= 1 {
                j["step"] = json!("done");
            }
        }
        _ => {}
    }
    Ok(())
}

/// Steps every waiting job every 10 s.
pub fn start(node: Arc<Node>) {
    std::thread::Builder::new().name("token sends".into()).spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(10));
        for mut j in all(&node).into_iter().filter(|j| matches!(j["step"].as_str(), Some("noted" | "sent"))) {
            let before = j.clone();
            if let Err(e) = step(&node, &mut j) {
                j["last"] = json!(e);
            } else if j["step"] != before["step"] {
                j["last"] = json!("");
            }
            if j != before {
                put(&node, &j);
            }
        }
    }).expect("token sends thread");
}

#[cfg(test)]
#[test]
fn base_units_read_back_as_the_tokens_number() {
    assert_eq!(plain(2_500_000_000_000_000_000, 18), "2.5");
    assert_eq!(plain(100_000_000_000_000_000_000, 18), "100");
    assert_eq!(plain(7, 0), "7");
    assert_eq!(plain(1, 18), "0.000000000000000001");
}

#[cfg(test)]
mod t20_tests {
    /// linsc.send answers on the home chain's ledger (or ARCADE's) and refuses any other chain.
    #[test]
    fn an_arcade_inscription_is_sent_on_a_ledger_chain_only() {
        let (_one, t) = crate::http::tests::node();
        let e = super::linsc_send(&t.node, "ab", "x", false, Some("doge")).unwrap_err();
        assert!(e.contains("arcade inscriptions are sent on"), "{e}");
        let e = super::linsc_send(&t.node, &"cd".repeat(32), "x", false, None).unwrap_err();
        assert!(!e.contains("arcade inscriptions are sent on"), "the home chain is a ledger chain: {e}");
    }

    /// A swap's own key can't write a Taproot note; a chain not kept or borrowed here pays for nothing.
    #[test]
    fn an_ltc20_send_that_cant_be_made_is_refused_before_anything_is_paid() {
        let (_one, t) = crate::http::tests::node();
        for chain in ["ltc", "ltctest"] {
            for go in [false, true] {
                let e = super::t20_send_with(&t.node, chain, "lite", "1", "ltc1qxyz", go, Some(&"11".repeat(32))).unwrap_err();
                assert!(e.contains("Taproot") && e.contains("nothing was sent"), "{chain} {go}: {e}");
                let e = super::t20_send(&t.node, chain, "lite", "1", "ltc1qxyz", go, None).unwrap_err();
                assert!(e.contains("neither installed nor borrowed here"), "{chain} {go}: {e}");
            }
        }
        assert!(super::all(&t.node).is_empty(), "no job was started");
    }

    /// The note as crate::doginals writes it is a transfer to Litecoin's token index, and the coin it leaves on any of
    /// the wallet's address kinds reaches any kind of recipient in an output the chain relays, whole and first.
    #[test]
    fn a_taproot_note_is_read_as_a_transfer_and_its_coin_reaches_every_kind_of_address() {
        use arcade_ledger::{address, ord, ordwit, tokens};
        use arcade_wallet::{ordtap, secp256k1, taproot, tx::Utxo, SecretKey};
        let (_one, t) = crate::http::tests::node();
        let p = crate::chains::find("ltc").unwrap();
        let sk = SecretKey::from_slice(&[7; 32]).unwrap();
        let pk = secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &sk);
        let h = address::hash160(&pk.serialize());
        let kinds = [address::p2pkh_script(&h), address::p2sh_script(&address::hash160(&address::p2wpkh_script(&h))), address::p2wpkh_script(&h), taproot::p2tr_script(&taproot::output_key(&pk).unwrap())];
        let body = r#"{"amt":"2.5","op":"transfer","p":"ltc-20","tick":"lite"}"#;
        let (proto, brc) = tokens::protocol(p).unwrap();
        for (n, own) in kinds.iter().enumerate() {
            let coin = |i: u8, value| Utxo { outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256([i; 32]), vout: 1 }, value, script: own.clone() };
            let postage = ordtap::postage_on(p, own);
            let f = ordtap::Fields { content_type: super::CTYPE.as_bytes(), metadata: None, metaprotocol: None };
            let i = ordtap::inscribe(p, &sk, &[sk], &[coin(1, 5_000_000)], own, &f, body.as_bytes(), own, postage, 1_000, 1_000, 0).unwrap();
            assert!(i.commit.outputs.iter().all(|o| o.value >= ordtap::dust_on(p, &o.script_pubkey)), "kind {n}: every output of the commit is relayed");
            let reveal = arcade_chain::Tx::parse_with(&i.reveal, &p.format).unwrap();
            assert_eq!((reveal.outputs.len(), reveal.outputs[0].value, &reveal.outputs[0].script_pubkey), (1, postage, own), "kind {n}");
            let e = ordwit::envelopes(&reveal).into_iter().next().unwrap();
            let op = tokens::token_op(proto, brc, super::CTYPE, e.body.as_deref().unwrap());
            assert!(matches!(&op, Some(tokens::Op::Transfer { tick, amt }) if tick == "lite" && amt == "2.5"), "kind {n}");
            // The index's name for the owner is found again from the address the wallet shows.
            let shown = address::wallet_address_of(own, p).unwrap();
            assert_eq!(tokens::owner_of(p, &shown), ord::holder(p, own));
            assert_eq!(tokens::owner_shown(p, &ord::holder(p, own)), shown);
            for to in &kinds {
                let out = super::delivered(p, postage, to);
                assert!(out >= postage && out >= ordtap::dust_on(p, to));
                let note = Utxo { outpoint: arcade_chain::OutPoint { txid: i.txid, vout: 0 }, value: postage, script: own.clone() };
                let tx = super::build_keys(&t.node, p, &[sk], vec![note.clone()], vec![coin(2, 90_000), coin(3, 80_000)], vec![super::TxOutSpec { value: out, script: to.clone() }], own).unwrap();
                assert_eq!((tx.inputs[0].prevout, tx.outputs[0].value, &tx.outputs[0].script_pubkey), (note.outpoint, out, to), "kind {n}");
                let paid = postage + if tx.inputs.len() == 2 { 90_000 } else { 170_000 };
                assert!(tx.outputs.iter().all(|o| o.value >= ordtap::dust_on(p, &o.script_pubkey)), "kind {n}");
                let fee = paid - tx.outputs.iter().map(|o| o.value).sum::<u64>();
                assert!(fee <= super::last_fee(&t.node, p), "kind {n}: {fee}");
            }
        }
    }
}
