//! Sending one ord inscription from this arcade's wallet (`ord.send`; Martin 2026-11-12: "start on ORD transfers
//! now. Do the website first and then arcade V1").
//!
//! The way ord-dogecoin's wallet sends one (and the website's /account/doginal/send): the inscribed coin is input 0
//! and goes WHOLE to the recipient as output 0, so the inscription's first sat is the recipient's first; clean coins
//! of the same tag slot (any address kind; crate::ordsafe leaves every coin carrying an inscription out) pay the fee;
//! change last, back to the holding address's kind. From whichever of the wallet's addresses holds it (Legacy,
//! nested or native SegWit, Taproot; any tag slot), on a chain kept here with its ord index. Refused unless this arcade's ord index says the
//! inscription is on that key's coin, at offset 0, alone on the coin, and nothing waiting spends the coin already.

use crate::node::Node;
use crate::swaps::{build_keys, p2pkh_of, pool_spender, script_coins, wallet_key};
use arcade_chain::OutPoint;
use arcade_wallet::tx::{TxOutSpec, Utxo};
use serde_json::{json, Value};

/// Why an inscription at `offset` on a coin carrying `on` may not be sent on its own (None: it may).
pub fn refused(id: &str, offset: u64, on: &[String]) -> Option<String> {
    if offset != 0 {
        return Some(format!("that inscription sits {offset} sats into its coin, not at its start: sending it plainly could hand the wrong piece away, so it is not sent"));
    }
    if !on.iter().any(|x| x == id) {
        return Some("the ord index has not read that inscription on its coin yet: try again in a minute".into());
    }
    if on.len() > 1 {
        return Some(format!("that coin carries {} inscriptions: sending it would hand all of them over. Sending one of them on its own is not ready yet", on.len()));
    }
    None
}

/// Dunes on the coin of an inscription about to be sent (Dogecoin, docs/DUNES.md): the coin goes whole to the
/// recipient, and any dunes on it with it. Review of PR 105 (2026-12-07): `ord.send` never looked, so an inscription
/// sitting on a coin that also held dunes gave them away unsaid.
///
/// - The coin holds dunes: refused, naming them, unless `with_dunes` (the caller means to send both).
/// - Nobody could check it (this arcade's Dunes index hasn't read it, or isn't kept and fewer than two arcades vouch
///   for the coin): sent, with a caution for the preview.
///
/// Ok: (the dunes going along, a caution for the preview).
pub(crate) fn dunes_check(node: &Node, p: &'static arcade_chain::params::ChainParams, coin: &Utxo, with_dunes: bool) -> Result<(Vec<String>, Option<Value>), String> {
    if p.net != "doge" {
        return Ok((Vec::new(), None));
    }
    let (view, names) = crate::ordsafe::dunes_on(node, p, coin);
    dunes_verdict(view, names, with_dunes, || crate::ordsafe::dunes_progress(node, p))
}

/// The rule of [`dunes_check`], from what is known of the coin (`view`) and the dunes this arcade's index reads on
/// it (`names`; empty when a waiting transaction or another arcade says it holds some).
pub(crate) fn dunes_verdict(view: crate::ordsafe::DuneView, names: Vec<String>, with_dunes: bool, progress: impl Fn() -> String) -> Result<(Vec<String>, Option<Value>), String> {
    use crate::ordsafe::Held;
    use crate::shares::{caution, Trust};
    let which = if names.is_empty() { "which ones this arcade can't tell yet: a waiting transaction or another arcade says so".to_string() } else { names.join(", ") };
    match view.held {
        Held::No => Ok((names, None)),
        Held::Yes if with_dunes => Ok((names, Some(caution(Trust::Yellow, &format!("This inscription's coin also holds dunes ({which}). They go to the recipient with it."))))),
        Held::Yes => Err(format!(
            "that inscription's coin also holds dunes ({which}): sending it would hand them to the recipient too. dunes.send leaves a coin carrying an inscription alone, so they can't be moved off it first; to send the inscription and its dunes together, give with_dunes: true"
        )),
        Held::Unknown => {
            let level = if view.trust == Trust::Yellow { Trust::Yellow } else { Trust::Grey };
            let why = if level == Trust::Yellow { "only one arcade vouched that it holds none".to_string() } else { progress() };
            Ok((names, Some(caution(level, &format!("This inscription's coin couldn't be checked for dunes ({why}). If it holds any, they go to the recipient with the inscription.")))))
        }
    }
}

/// This wallet's coin holding `id`, alone and at its start, and the keys that sign for it: what a child's reveal spends
/// to name `id` its parent (crate::doginals; arcade_wallet::ordtap::inscribe_under). Read from this arcade's own copy
/// and ord index. (Bitcoin's runes aren't read here: none that sit on the coin are looked for, as in [`send`].)
pub(crate) fn parent_coin(node: &Node, p: &'static arcade_chain::params::ChainParams, id: &str) -> Result<(Utxo, Vec<arcade_wallet::SecretKey>), String> {
    if crate::borrow::is_borrowed(p.key) || !crate::chains::kept(node, p) {
        return Err(format!("{} isn't installed here: a parent's coin is read from this arcade's own ord index", p.name));
    }
    let (op, offset) = arcade_ledger::ord::location(&node.chain, p, id).ok_or("this arcade's ord index doesn't know that inscription yet")?;
    if let Some(why) = refused(id, offset, &arcade_ledger::ord::on_coin(&node.chain, p, &op)) {
        return Err(why);
    }
    let coin = node.chain.coin(p, &op).map_err(|e| e.to_string())?.ok_or("its coin is already spent")?;
    if let Some(by) = pool_spender(node, p, &op) {
        return Err(format!("a waiting transaction already spends its coin ({}): try again after the next block", by.to_hex()));
    }
    let (_, pk0) = wallet_key(node, p)?;
    let legacy0 = p2pkh_of(&pk0);
    let (_, own) = crate::coinsend::holder(node, p, &coin.script, |sc| Ok(script_coins(node, p, sc, &legacy0)))?.ok_or("this wallet doesn't hold it")?;
    Ok((Utxo { outpoint: op, value: coin.value, script: coin.script }, own.keys))
}

/// `inscription` (an id, or a number) on `chain` (default: home) to `to`. Built and shown with its fee; sent when `go`.
/// `with_dunes`: send it although its coin also holds dunes ([`dunes_check`]).
pub fn send(node: &Node, chain: Option<&str>, inscription: &str, to: &str, go: bool, with_dunes: bool) -> Result<Value, String> {
    let p = match chain.filter(|c| !c.is_empty()) {
        Some(k) => crate::chains::find(k).ok_or_else(|| format!("unknown chain {k}"))?,
        None => node.params,
    };
    let wanted = inscription.trim().trim_start_matches('#');
    if crate::borrow::is_borrowed(p.key) {
        return send_borrowed(node, p, wanted, to, go, with_dunes);
    }
    if !crate::chains::kept(node, p) {
        return Err(format!("{} is neither installed nor borrowed here: an inscription is sent from a copy of the chain this arcade keeps or borrows", p.name));
    }
    let (op, offset) = arcade_ledger::ord::location(&node.chain, p, wanted)
        .ok_or_else(|| format!("{}'s ord index here does not know that inscription (add the ord index in Chains & Coins, or wait for it to read that far)", p.name))?;
    let iid = arcade_ledger::ord::resolve(&node.chain, p.chain_no, wanted).map(|b| arcade_ledger::ord::iid_str(&b)).unwrap_or_else(|| wanted.to_string());
    let on = arcade_ledger::ord::on_coin(&node.chain, p, &op);
    if let Some(why) = refused(&iid, offset, &on) {
        return Err(why);
    }
    let coin = node.chain.coin(p, &op).map_err(|e| e.to_string())?.ok_or("that inscription's coin is already spent")?;
    let (_, pk0) = wallet_key(node, p)?;
    let legacy0 = p2pkh_of(&pk0);
    let (from, own) = crate::coinsend::holder(node, p, &coin.script, |sc| Ok(script_coins(node, p, sc, &legacy0)))?
        .ok_or("that inscription is not this wallet's (its coin is on none of this wallet's addresses)")?;
    if let Some(by) = pool_spender(node, p, &op) {
        return Err(format!("a waiting transaction already spends that inscription's coin ({})", by.to_hex()));
    }
    // An address of the chain, or an @tag: its holder's address there (crate::coinsend::inscribe_to, as a payment).
    let (to, word) = &crate::coinsend::inscribe_to_word(node, p, to)?;
    let script = crate::coinsend::pay_script(p, to)?;
    if crate::coinsend::own_scripts(node, p)?.iter().any(|(_, s)| *s == script) {
        return Err("that is this wallet's own address".into());
    }
    let first = vec![Utxo { outpoint: op, value: coin.value, script: coin.script.clone() }];
    let (dunes, dunes_caution) = dunes_check(node, p, &first[0], with_dunes)?;
    let fee_coins: Vec<Utxo> = crate::ordsafe::keep_free(node, p, own.coins).into_iter().filter(|u| u.outpoint != op).collect();
    let tx = build_keys(node, p, &own.keys, first, fee_coins, vec![TxOutSpec { value: coin.value, script }], &own.change.1)?;
    if tx.inputs.first().map(|i| i.prevout) != Some(op) || tx.outputs.first().map(|o| o.value) != Some(coin.value) {
        return Err("the transaction built does not carry the inscription first: nothing sent".into());
    }
    let ins_value: u64 = coin.value + tx.inputs.iter().skip(1).filter_map(|i| node.chain.coin(p, &i.prevout).ok().flatten().map(|c| c.value)).sum::<u64>();
    let fee = ins_value.saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    let mut v = json!({"chain": p.key, "inscription": iid, "coin": format!("{}:{}", op.txid.to_hex(), op.vout), "value": coin.value,
                       "from": from, "kind": own.kind.id(), "kind_label": own.kind.label(),
                       "to": to, "fee": fee, "txid": tx.txid.to_hex(), "size": tx.raw.len(), "hex": hex::encode(&tx.raw)});
    if p.net == "doge" {
        v["dunes"] = json!(dunes);
        v["caution"] = json!(dunes_caution);
    }
    crate::coinsend::with_word(&mut v, word.clone());
    if go {
        // Signed: its receipt is written before it goes out (crate::receipts).
        crate::receipts::signed(node, p.key, &tx.txid);
        v["txid"] = json!(crate::swaps::send(node, p, &tx)?);
        v["sent"] = json!(true);
        let _ = node.app.event("wallet", &format!("sent inscription {iid} on {} to {to} ({})", p.name, v["txid"].as_str().unwrap_or("")));
    }
    Ok(v)
}

/// Whether an entry of an explorer.ord_outpoints "on" list is the inscription asked for (an id, a txid meaning its
/// first inscription, or a number).
fn names(entry: &Value, wanted: &str) -> bool {
    let id = entry["id"].as_str().unwrap_or("");
    if !id.is_empty() && (id == wanted || (wanted.len() == 64 && id == format!("{wanted}i0"))) {
        return true;
    }
    wanted.bytes().all(|b| b.is_ascii_digit()) && entry["number"].as_u64().is_some_and(|n| n.to_string() == wanted)
}

/// Where an inscription asked for sits among this wallet's coins, from the answers (explorer.ord_outpoints, with "on")
/// of the arcades keeping the chain's ord index: (its coin, its id, its offset in the coin, every inscription on that
/// coin, how many arcades vouch). Refused when an arcade asked says otherwise (another coin or offset, other
/// inscriptions on the coin, the coin free), or when none names it.
pub(crate) fn locate(answers: &[(Value, String)], wanted: &str) -> Result<(OutPoint, String, u64, Vec<String>, usize), String> {
    let mut seen = std::collections::HashSet::new();
    let mut found: Option<(OutPoint, String, u64, Vec<String>)> = None;
    let mut vouch = 0;
    let mut told_on = false;
    for (v, by) in answers {
        if !seen.insert(by.as_str()) {
            continue;
        }
        let Some(on) = v["on"].as_object() else { continue };
        told_on = true;
        let mut here = None;
        for (coin, list) in on {
            let list = list.as_array().cloned().unwrap_or_default();
            if let Some(e) = list.iter().find(|e| names(e, wanted)) {
                let op = parse_op(coin).ok_or("an arcade named a coin that isn't one")?;
                let mut ids: Vec<String> = list.iter().filter_map(|e| e["id"].as_str().map(String::from)).collect();
                ids.sort();
                here = Some((op, e["id"].as_str().unwrap_or("").to_string(), e["offset"].as_u64().unwrap_or(u64::MAX), ids));
            }
        }
        match (&found, here) {
            (_, None) => {
                // This arcade doesn't name it: fine while it hasn't read that coin (neither held nor free), not when it
                // calls the coin found by another arcade free.
                if let Some((op, ..)) = &found {
                    if v["free"].as_array().is_some_and(|f| f.iter().any(|x| x.as_str() == Some(format!("{}:{}", op.txid.to_hex(), op.vout).as_str()))) {
                        return Err("the arcades keeping the ord index disagree about that inscription's coin: nothing is sent".into());
                    }
                }
            }
            (None, Some(h)) => {
                found = Some(h);
                vouch = 1;
            }
            (Some(f), Some(h)) if *f == h => vouch += 1,
            (Some(_), Some(_)) => return Err("the arcades keeping the ord index disagree about where that inscription is: nothing is sent".into()),
        }
    }
    if !told_on && !answers.is_empty() {
        return Err("the arcades keeping the ord index are of an older version that doesn't say which inscriptions sit on a coin: nothing is sent".into());
    }
    // A coin one arcade calls free while another names the inscription on it (answered before it was found).
    if let Some((op, ..)) = &found {
        let s = format!("{}:{}", op.txid.to_hex(), op.vout);
        if answers.iter().any(|(v, _)| v["free"].as_array().is_some_and(|f| f.iter().any(|x| x.as_str() == Some(s.as_str())))) {
            return Err("the arcades keeping the ord index disagree about that inscription's coin: nothing is sent".into());
        }
    }
    let (op, id, off, on) = found.ok_or("no arcade keeping the ord index finds that inscription on this wallet's coins (sent away already, or not read that far yet)")?;
    Ok((op, id, off, on, vouch))
}

fn parse_op(s: &str) -> Option<OutPoint> {
    let (t, v) = s.split_once(':')?;
    Some(OutPoint { txid: arcade_chain::Hash256::from_hex(t).ok()?, vout: v.parse().ok()? })
}

/// [`send`] on a chain only borrowed here (borrowed = installed, batch 6): this wallet's coins from a lender (each
/// checked against its block), where the inscription sits from up to three independent arcades keeping the ord index
/// (all that answer must agree), built and signed here (the key never leaves), sent through the lenders and tracked
/// until a block has it.
fn send_borrowed(node: &Node, p: &'static arcade_chain::params::ChainParams, wanted: &str, to: &str, go: bool, with_dunes: bool) -> Result<Value, String> {
    if arcade_ledger::ord::ord_start(p).is_none() {
        return Err(format!("{} has no ord inscriptions", p.name));
    }
    // An address of the chain, or an @tag: its holder's address there (crate::coinsend::inscribe_to, as a payment).
    let (to, word) = &crate::coinsend::inscribe_to_word(node, p, to)?;
    let script = crate::coinsend::pay_script(p, to)?;
    let mine = crate::coinsend::own_scripts(node, p)?;
    if mine.iter().any(|(_, s)| *s == script) {
        return Err("that is this wallet's own address".into());
    }
    // Every address of this wallet (any kind, any tag slot): its coins as a lender shows them.
    let mut held: Vec<Utxo> = Vec::new();
    for (_, sc) in &mine {
        for u in crate::borrow::own_coins(node, p, sc) {
            if !held.iter().any(|h| h.outpoint == u.outpoint) {
                held.push(u);
            }
        }
    }
    if held.is_empty() {
        return Err(format!("this wallet holds no coins on {} that a lender could show", p.name));
    }
    let list: Vec<String> = held.iter().take(500).map(|u| format!("{}:{}", u.outpoint.txid.to_hex(), u.outpoint.vout)).collect();
    let q = json!({"chain": p.key, "outpoints": list, "local": true});
    let answers = crate::shares::ask_explorer_each(node, p, "ord", "explorer.ord_outpoints", &q, 3, 6000);
    if answers.is_empty() {
        return Err(format!("no arcade keeping {}'s ord index answered: nothing is sent", p.name));
    }
    let (op, iid, offset, on, vouch) = locate(&answers, wanted)?;
    if let Some(why) = refused(&iid, offset, &on) {
        return Err(why);
    }
    let coin = held.iter().find(|u| u.outpoint == op).cloned().ok_or("that inscription is not on this wallet's coins")?;
    if let Some(by) = pool_spender(node, p, &op) {
        return Err(format!("a waiting transaction already spends that inscription's coin ({})", by.to_hex()));
    }
    let (_, pk0) = wallet_key(node, p)?;
    let legacy0 = p2pkh_of(&pk0);
    let (from, own) = crate::coinsend::holder(node, p, &coin.script, |sc| Ok(script_coins(node, p, sc, &legacy0)))?
        .ok_or("that inscription is not this wallet's (its coin is on none of this wallet's addresses)")?;
    let first = vec![Utxo { outpoint: op, value: coin.value, script: coin.script.clone() }];
    // (Borrowed, no Dunes index is kept here: what the arcades keeping it say of the coin.)
    let (dunes, dunes_caution) = dunes_check(node, p, &first[0], with_dunes)?;
    let fee_coins: Vec<Utxo> = crate::ordsafe::keep_free(node, p, own.coins).into_iter().filter(|u| u.outpoint != op).collect();
    let tx = build_keys(node, p, &own.keys, first, fee_coins.clone(), vec![TxOutSpec { value: coin.value, script }], &own.change.1)?;
    if tx.inputs.first().map(|i| i.prevout) != Some(op) || tx.outputs.first().map(|o| o.value) != Some(coin.value) {
        return Err("the transaction built does not carry the inscription first: nothing sent".into());
    }
    let ins_value: u64 = coin.value + tx.inputs.iter().skip(1).filter_map(|i| fee_coins.iter().find(|c| c.outpoint == i.prevout).map(|c| c.value)).sum::<u64>();
    let fee = ins_value.saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    let spent: Vec<OutPoint> = tx.inputs.iter().skip(1).map(|i| i.prevout).collect();
    // Where the inscription is rests on the arcades asked: one alone is said so in the preview.
    let located = (vouch < 2).then(|| {
        crate::shares::caution(crate::shares::Trust::Yellow, "Only one arcade keeping the ord index vouched where this inscription sits. Double-check before sending.")
    });
    let mut v = json!({"chain": p.key, "inscription": iid, "coin": format!("{}:{}", op.txid.to_hex(), op.vout), "value": coin.value,
                       "from": from, "kind": own.kind.id(), "kind_label": own.kind.label(),
                       "to": to, "fee": fee, "txid": tx.txid.to_hex(), "size": tx.raw.len(), "borrowed": true,
                       "caution": crate::shares::worse_caution(crate::shares::worse_caution(located, dunes_caution), crate::ordsafe::caution(node, p, &spent))});
    crate::coinsend::with_word(&mut v, word.clone());
    if p.net == "doge" {
        v["dunes"] = json!(dunes);
    }
    if go {
        crate::receipts::signed(node, p.key, &tx.txid);
        v["txid"] = json!(crate::swaps::send(node, p, &tx)?);
        v["sent"] = json!(true);
        let _ = node.app.event("wallet", &format!("sent inscription {iid} on {} (borrowed) to {to} ({})", p.name, v["txid"].as_str().unwrap_or("")));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::{locate, refused};
    use serde_json::json;

    /// Review of PR 105 (2026-12-07): an inscription on a coin that also holds dunes is not sent unless the caller
    /// says to send both; a coin nobody could check for dunes is sent with a caution.
    #[test]
    fn an_inscription_on_a_coin_holding_dunes_is_not_sent_unasked() {
        use super::dunes_verdict;
        use crate::ordsafe::{DuneView, Held};
        use crate::shares::Trust;
        let view = |held, trust| DuneView { held, trust };
        let at = || "the Dunes index here has read to block 5 of 9".to_string();
        let names = || vec!["12.5 WHO•LET•THE•DOGS•OUT".to_string()];
        // Holds dunes: refused, naming them and the way through.
        let e = dunes_verdict(view(Held::Yes, Trust::Green), names(), false, at).unwrap_err();
        assert!(e.contains("12.5 WHO•LET•THE•DOGS•OUT") && e.contains("with_dunes: true"), "{e}");
        // ... also when only a waiting transaction or another arcade says so.
        let e = dunes_verdict(view(Held::Yes, Trust::Yellow), Vec::new(), false, at).unwrap_err();
        assert!(e.contains("holds dunes") && e.contains("can't tell yet"), "{e}");
        // Asked to send both: sent, the preview naming what goes along.
        let (going, c) = dunes_verdict(view(Held::Yes, Trust::Green), names(), true, at).unwrap();
        assert_eq!(going, names());
        assert!(c.unwrap()["note"].as_str().unwrap().contains("go to the recipient"));
        // Nobody could check: a caution saying where the index stands (grey), or that one arcade vouched (yellow).
        let (going, c) = dunes_verdict(view(Held::Unknown, Trust::Grey), Vec::new(), false, at).unwrap();
        let c = c.unwrap();
        assert!(going.is_empty() && c["level"] == "grey" && c["note"].as_str().unwrap().contains("block 5 of 9"), "{c}");
        assert_eq!(dunes_verdict(view(Held::Unknown, Trust::Yellow), Vec::new(), false, at).unwrap().1.unwrap()["level"], "yellow");
        // Known to hold none: nothing said.
        assert_eq!(dunes_verdict(view(Held::No, Trust::Green), Vec::new(), false, at).unwrap(), (Vec::new(), None));
    }

    /// An inscription on any of the wallet's address kinds (2026-12-05: Litecoin and Bitcoin ords mostly sit on
    /// Taproot addresses) goes from that address: its coin first and whole, signed by that kind's key, fee coins of
    /// the same slot, change back to that kind.
    #[test]
    fn an_inscription_on_any_address_kind_goes_from_its_address() {
        use crate::sitesvc::tests::{block, setup_with, tx};
        use arcade_wallet::keys::AddrKind;
        use arcade_wallet::tx::Utxo;
        let t = setup_with(|p| {
            p.key = "ltcregtest";
            p.net = "dgbreg";
            p.format.segwit = true;
            p.bech32_hrp = Some("rltc");
            p.p2sh_version = 58;
            // The made-up chain has SegWit, as the one it is named for (coinsend::pay_script reads the chain's rules).
            p.block_rules = arcade_chain::params::LITECOIN_REGTEST.block_rules.map(|r| arcade_chain::params::BlockRules { enforced: false, ..r });
        });
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
        let k0 = node.app.tag_key(p, 0).unwrap().0;
        let addrs = crate::coinsend::own_addresses(node, p, &k0);
        let addr = |kd: AddrKind| addrs.iter().find(|(k, _)| *k == kd).unwrap().1[0].clone();
        // One 0.001 coin on each kind (each carrying an inscription), one clean coin on Legacy for fees, and an
        // inscribed coin that isn't ours.
        let stranger = crate::sitesvc::tests::p2pkh(9);
        let mut outs: Vec<(u64, Vec<u8>)> = AddrKind::ALL.iter().map(|&kd| (100_000, addr(kd).1)).collect();
        outs.push((100_000_000, addr(AddrKind::Legacy).1));
        outs.push((100_000, stranger.clone()));
        let fund = tx(&[(t.spend.txid, 0)], &outs, 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, crate::sitesvc::tests::p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        // The ord index's rows for them (as it writes them: where each is, and what each coin carries).
        let c = p.chain_no;
        node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::ord::OrdIndexer::new(&[]))).unwrap();
        let iid = |vout: u32| arcade_ledger::ord::iid_bytes(&arcade_chain::Hash256([0x40 + vout as u8; 32]), 0);
        node.chain.store(c).write(|w| {
            for vout in [0u32, 1, 2, 3, 5] {
                let mut at = fund.txid.0.to_vec();
                at.extend_from_slice(&vout.to_be_bytes());
                at.extend_from_slice(&0u64.to_be_bytes());
                w.put(arcade_ledger::ord::AT, &arcade_store::KeyBuf::new().u16(c).bytes(&iid(vout)).done(), &at)?;
                w.put(arcade_ledger::ord::LOC, &arcade_store::KeyBuf::new().u16(c).bytes(&fund.txid.0).u32(vout).u64(0).bytes(&iid(vout)).done(), &[])?;
            }
            Ok(())
        }).unwrap();
        let coin = |vout: u32| Utxo { outpoint: arcade_chain::OutPoint { txid: fund.txid, vout }, value: outs[vout as usize].0, script: outs[vout as usize].1.clone() };
        let to_a = arcade_ledger::address::base58check(p.p2pkh_version, &[7; 20]);
        for (i, &kd) in AddrKind::ALL.iter().enumerate() {
            let id = arcade_ledger::ord::iid_str(&iid(i as u32));
            let r = super::send(node, None, &id, &to_a, false, false).unwrap_or_else(|e| panic!("{kd:?}: {e}"));
            assert_eq!((r["kind"].as_str(), r["from"].as_str()), (Some(kd.id()), Some(addr(kd).0.as_str())), "{kd:?}");
            let tx = arcade_chain::Tx::parse_with(&hex::decode(r["hex"].as_str().unwrap()).unwrap(), &p.format).unwrap();
            assert_eq!(tx.inputs[0].prevout, coin(i as u32).outpoint, "{kd:?}: the inscription's coin first");
            assert_eq!((tx.outputs[0].value, tx.outputs[0].script_pubkey.clone()), (100_000, arcade_ledger::address::p2pkh_script(&[7; 20])), "{kd:?}: whole, to the recipient");
            // The fee from the clean Legacy coin, never another inscribed one; change back to the holding kind.
            let spent: Vec<Utxo> = tx.inputs.iter().map(|x| coin(x.prevout.vout)).collect();
            assert_eq!(spent.iter().map(|u| u.outpoint.vout).collect::<Vec<_>>(), vec![i as u32, 4], "{kd:?}");
            assert_eq!(tx.outputs[1].script_pubkey, addr(kd).1, "{kd:?}: change");
            assert_eq!(arcade_wallet::verify::all(p, &tx, &spent), Ok(()), "{kd:?}");
        }
        // Not this wallet's; to one of its own addresses.
        let theirs = arcade_ledger::ord::iid_str(&iid(5));
        assert!(super::send(node, None, &theirs, &to_a, false, false).unwrap_err().contains("not this wallet's"));
        let mine = arcade_ledger::ord::iid_str(&iid(0));
        assert!(super::send(node, None, &mine, &addr(AddrKind::Taproot).0, false, false).unwrap_err().contains("own address"));
    }

    #[test]
    fn only_one_inscription_at_the_start_of_its_coin_goes() {
        let one = vec!["a".to_string()];
        assert_eq!(refused("a", 0, &one), None);
        assert!(refused("a", 546, &one).unwrap().contains("546 sats into"));
        assert!(refused("a", 0, &["a".into(), "b".into()]).unwrap().contains("2 inscriptions"));
        assert!(refused("a", 0, &[]).unwrap().contains("not read"));
    }

    fn coin(n: u8) -> String {
        format!("{}:0", hex::encode([n; 32]))
    }

    fn id(n: u8) -> String {
        format!("{}i0", hex::encode([n; 32]))
    }

    /// An arcade's explorer.ord_outpoints answer naming `list` on coin `c` (id, offset, number).
    fn said(c: &str, list: &[(String, u64, u64)], free: &[String]) -> serde_json::Value {
        json!({"held": [c], "free": free, "on": {c: list.iter().map(|(i, o, n)| json!({"id": i, "offset": o, "number": n})).collect::<Vec<_>>()}})
    }

    /// Borrowed = installed, batch 6: where an inscription sits comes from the arcades keeping the ord index, and they
    /// must agree; it is found by id, by its txid or by its number.
    #[test]
    fn a_borrowed_inscription_is_found_where_the_keepers_agree() {
        let one = said(&coin(1), &[(id(9), 0, 42)], &[]);
        let two = vec![(one.clone(), "a".to_string()), (one.clone(), "b".to_string())];
        let (op, iid, off, on, vouch) = locate(&two, &id(9)).unwrap();
        assert_eq!((format!("{}:{}", op.txid.to_hex(), op.vout), iid.clone(), off, on, vouch), (coin(1), id(9), 0, vec![id(9)], 2));
        assert_eq!(locate(&two, "42").unwrap().1, id(9), "by number");
        assert_eq!(locate(&two, &hex::encode([9u8; 32])).unwrap().1, id(9), "by txid");
        // The same arcade twice counts once.
        assert_eq!(locate(&[(one.clone(), "a".into()), (one.clone(), "a".into())], &id(9)).unwrap().4, 1);
        // Another coin, another offset, or more on the coin: refused.
        let elsewhere = said(&coin(2), &[(id(9), 0, 42)], &[]);
        assert!(locate(&[(one.clone(), "a".into()), (elsewhere, "b".into())], &id(9)).unwrap_err().contains("disagree"));
        let shifted = said(&coin(1), &[(id(9), 546, 42)], &[]);
        assert!(locate(&[(one.clone(), "a".into()), (shifted, "b".into())], &id(9)).unwrap_err().contains("disagree"));
        let more = said(&coin(1), &[(id(9), 0, 42), (id(8), 0, 41)], &[]);
        assert!(locate(&[(one.clone(), "a".into()), (more, "b".into())], &id(9)).unwrap_err().contains("disagree"));
        // One that calls the coin free, before or after: refused.
        let free = json!({"held": [], "free": [coin(1)], "on": {}});
        assert!(locate(&[(one.clone(), "a".into()), (free.clone(), "b".into())], &id(9)).unwrap_err().contains("disagree"));
        assert!(locate(&[(free, "b".into()), (one.clone(), "a".into())], &id(9)).unwrap_err().contains("disagree"));
        // One that hasn't read the coin (neither held nor free) leaves the other's word.
        let behind = json!({"held": [], "free": [], "on": {}});
        assert_eq!(locate(&[(one.clone(), "a".into()), (behind, "b".into())], &id(9)).unwrap().4, 1);
        // Nobody names it; an older keeper that gives no "on".
        assert!(locate(&two, &id(7)).unwrap_err().contains("no arcade"));
        assert!(locate(&[(json!({"held": [coin(1)], "free": []}), "a".into())], &id(9)).unwrap_err().contains("older version"));
    }
}
