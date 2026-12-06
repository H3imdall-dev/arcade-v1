//! .arcade names from this wallet (ARCADE testnet only while they are tried; the rules are arcade_ledger::arcnames,
//! docs/ARCADENAMES.md). Each call answers {txid, fee, id, ...} once sent; without `send`, what it would do.
//!
//!   arcade.inscribe     {content_type, text | hex, send?}   an inline item (at most 1,000 bytes) on a new coin of this wallet
//!   arcade.name_claim   {name, send?}                       {"p":"dns","op":"reg","name"}: refused when the name is taken
//!   arcade.site_publish {name, pages, chains?, send?}       a {"p":"mesh"} record: refused unless this wallet holds the name
//!   arcade.name_send    {name, to, send?}                   the name's coin, and whatever rides on it, to an ARCADE address
//!   arcade.names        {address?}                          the names this wallet's address (or `address`) holds
//!   arcade.item         {id}                                one item: content type, kind, holder, height
//!
//! A new item sits on a coin of DUST at this wallet's ARCADE address (output 0); the wallet never spends such a coin
//! except in a name send (crate::claims::arc_coins, crate::arcsvc::waiting_outputs).
use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_ledger::arcnames;
use arcade_wallet::tx::{TxOutSpec, Utxo};
use serde_json::{json, Value};

fn chain() -> Result<&'static ChainParams, String> {
    crate::namesites::arc_names_chain().ok_or_else(|| {
        ".arcade names are on ARCADE testnet only for now, and need the ARCADE chain installed here (not borrowed)".to_string()
    })
}

struct Me {
    p: &'static ChainParams,
    sk: arcade_wallet::SecretKey,
    pk: arcade_wallet::secp256k1::PublicKey,
    script: Vec<u8>,
    address: String,
}

fn me(node: &Node) -> Result<Me, String> {
    let p = chain()?;
    if crate::arcsvc::borrowed(p) {
        return Err("the ARCADE chain is catching up here (a borrowed copy answers meanwhile): try again in a minute".into());
    }
    let (address, _, sk) = crate::arcledger::sender(node, p)?;
    let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
    let script = arcade_wallet::keys::p2pkh_script_for(&pk);
    Ok(Me { p, sk, pk, script, address })
}

const FEE_PER_KB: u64 = 2 * arcade_arc::params::MIN_FEE_PER_KB;

/// Send (or only quote) `tx`.
fn finish(node: &Node, tx: arcade_chain::Tx, send: bool, mut out: Value) -> Result<Value, String> {
    out["txid"] = json!(tx.txid.to_hex());
    out["size"] = json!(tx.raw.len());
    out["sent"] = json!(false);
    if send {
        let (txid, fee) = crate::ownwait::send_arc(node, &tx)?;
        out["txid"] = json!(txid.to_hex());
        out["fee"] = json!(fee);
        out["sent"] = json!(true);
    }
    if out["id_at"].is_u64() {
        out["id"] = json!(format!("{}i{}", out["txid"].as_str().unwrap_or(""), out["id_at"]));
        out.as_object_mut().map(|o| o.remove("id_at"));
    }
    Ok(out)
}

/// An inline item's transaction: [DUST to this wallet (the item coin), OP_RETURN item, change].
fn inscribe_tx(node: &Node, m: &Me, ct: &str, body: &[u8]) -> Result<arcade_chain::Tx, String> {
    let push = arcnames::payload(ct, body).ok_or_else(|| format!("an inline item is at most {} bytes and needs a content type", arcnames::BODY_MAX))?;
    let outs = vec![
        TxOutSpec { value: arcade_arc::params::DUST, script: m.script.clone() },
        TxOutSpec { value: 0, script: arcade_wallet::tx::op_return(&push) },
    ];
    let lots = crate::arcledger::coin_lots(node, m.p, &m.script);
    crate::arcledger::build_with(&lots, |coins| {
        let (chosen, outs) = arcade_wallet::tx::plan_spend(m.p, outs.clone(), &m.pk, coins, FEE_PER_KB, arcade_arc::params::DUST)?;
        Ok(arcade_wallet::tx::sign_p2pkh(m.p, &chosen, &outs, &m.sk, arcade_app::now() as u32))
    })
    .map_err(|e| format!("could not build the transaction: {e}"))
}

fn inscribe(node: &Node, ct: &str, body: &[u8], send: bool, mut out: Value) -> Result<Value, String> {
    let m = me(node)?;
    let tx = inscribe_tx(node, &m, ct, body)?;
    out["id_at"] = json!(0);
    out["holder"] = json!(m.address);
    finish(node, tx, send, out)
}

fn valid_name(raw: &str) -> Result<String, String> {
    arcnames::claim_name("text/plain", raw.trim().as_bytes())
        .ok_or_else(|| format!("{raw:?} isn't a .arcade name: one label of letters, digits or dashes, then .arcade (frog.arcade)"))
}

/// The address holding a name's winning claim, and the coin it sits on.
fn holding(node: &Node, p: &ChainParams, name: &str) -> Option<(String, Option<String>, Option<String>)> {
    let claim = arcnames::claim_of(&node.chain, p.chain_no, name)?;
    let v = arcnames::item(&node.chain, p.chain_no, &claim)?;
    Some((claim, v["owner"].as_str().map(String::from), v["at"].as_str().map(String::from)))
}

/// Names claimed by transactions still waiting (this arcade's pool): refused as taken, as the chain will.
fn waiting_claim(name: &str) -> bool {
    crate::arcsvc::pool_txs().iter().any(|tx| {
        tx.outputs.iter().filter_map(|o| arcnames::inline(&o.script_pubkey)).any(|(ct, b)| arcnames::claim_name(&ct, &b).as_deref() == Some(name))
    })
}

pub fn handle(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    let s = |k: &str| req[k].as_str().map(|x| x.to_string());
    let send = req["send"] == true;
    match cmd {
        "arcade.inscribe" => {
            let ct = s("content_type").filter(|c| !c.trim().is_empty()).ok_or("content_type required")?;
            let body = match (s("text"), s("hex")) {
                (Some(t), _) => t.into_bytes(),
                (None, Some(h)) => hex::decode(h.trim()).map_err(|_| "hex is not hex")?,
                _ => return Err("text or hex required".into()),
            };
            inscribe(node, ct.trim(), &body, send, json!({}))
        }
        "arcade.name_claim" => {
            let p = chain()?;
            let name = valid_name(&s("name").ok_or("name required")?)?;
            if let Some((claim, who, _)) = holding(node, p, &name) {
                return Err(format!("{name} is taken (claim {claim}, held by {})", who.unwrap_or_else(|| "nobody".into())));
            }
            if waiting_claim(&name) {
                return Err(format!("{name} is being claimed by a transaction still waiting for a block"));
            }
            let body = json!({"p": "dns", "op": "reg", "name": name}).to_string();
            inscribe(node, "application/json", body.as_bytes(), send, json!({"name": name}))
        }
        "arcade.site_publish" => {
            let m = me(node)?;
            let name = valid_name(&s("name").ok_or("name required")?)?;
            let (_, who, _) = holding(node, m.p, &name).ok_or_else(|| format!("{name} isn't claimed yet: arcade.name_claim first"))?;
            if who.as_deref() != Some(m.address.as_str()) {
                return Err(format!("{name} is held by {}, not this wallet ({})", who.unwrap_or_else(|| "nobody".into()), m.address));
            }
            let pages = req["pages"].as_object().ok_or("pages required: {\"/\": page, \"/about\": page}")?;
            let mut rec = json!({"p": "mesh", "name": name, "pages": pages});
            if let Some(c) = req["chains"].as_array() {
                rec["chains"] = json!(c);
            }
            let body = rec.to_string();
            let parsed = arcade_ledger::sites::parse(body.as_bytes()).ok_or("that isn't a site record that counts (see docs/ARCADENAMES.md)")?;
            if parsed.pages.len() != pages.len() {
                return Err(format!("only {} of the {} pages are pages a site record keeps", parsed.pages.len(), pages.len()));
            }
            let tx = inscribe_tx(node, &m, "application/json", body.as_bytes())?;
            finish(node, tx, send, json!({"name": name, "id_at": 0, "bytes": body.len()}))
        }
        "arcade.name_send" => {
            let m = me(node)?;
            let name = valid_name(&s("name").ok_or("name required")?)?;
            let to = s("to").ok_or("to required (an ARCADE address)")?;
            let to_script = arcade_ledger::address::script_for_address(m.p, to.trim()).ok_or_else(|| format!("{to} isn't an ARCADE address"))?;
            let (_, who, at) = holding(node, m.p, &name).ok_or_else(|| format!("{name} isn't claimed"))?;
            if who.as_deref() != Some(m.address.as_str()) {
                return Err(format!("{name} is held by {}, not this wallet", who.unwrap_or_else(|| "nobody".into())));
            }
            let at = at.ok_or("the name's coin is spent")?;
            let (txid, vout) = at.split_once(':').ok_or("bad coin")?;
            let op = arcade_chain::OutPoint { txid: arcade_chain::Hash256::from_hex(txid).map_err(|_| "bad coin")?, vout: vout.parse().map_err(|_| "bad coin")? };
            if crate::arcsvc::spender(&op).is_some() || !crate::arcsvc::unspent(&op) {
                return Err("the name's coin is already being spent".into());
            }
            let value = node.chain.coin(m.p, &op).ok().flatten().map(|c| c.value).ok_or("the name's coin isn't in this arcade's copy yet")?;
            let item_coin = Utxo { outpoint: op, value, script: m.script.clone() };
            // The other coins pay the fee: plan with them, then put the name's coin first and its value into the
            // first output (the new holder's), the fee raised for the extra input.
            let outs = vec![TxOutSpec { value, script: to_script }];
            let extra = arcade_wallet::tx::fee_for_size(m.p, 150, FEE_PER_KB);
            let lots = crate::arcledger::coin_lots(node, m.p, &m.script);
            let tx = crate::arcledger::build_with(&lots, |coins| {
                let mut need = outs.clone();
                need[0].value = extra; // what the other coins must cover besides the fee: the extra input's fee
                let (mut chosen, mut planned) = arcade_wallet::tx::plan_spend(m.p, need, &m.pk, coins, FEE_PER_KB, arcade_arc::params::DUST)?;
                planned[0].value = value;
                chosen.insert(0, item_coin.clone());
                Ok(arcade_wallet::tx::sign_p2pkh(m.p, &chosen, &planned, &m.sk, arcade_app::now() as u32))
            })
            .map_err(|e| format!("could not build the transaction: {e}"))?;
            finish(node, tx, send, json!({"name": name, "to": to}))
        }
        "arcade.names" => {
            let p = chain()?;
            let address = match s("address") {
                Some(a) => a,
                None => me(node)?.address,
            };
            let names = arcnames::names_of(&node.chain, p.chain_no, &address);
            Ok(json!({"address": address, "names": names}))
        }
        "arcade.item" => {
            let p = chain()?;
            let id = s("id").ok_or("id required")?;
            arcnames::item(&node.chain, p.chain_no, &id.to_lowercase()).ok_or_else(|| format!("no .arcade item {id} here"))
        }
        _ => Err(format!("unknown command {cmd}")),
    }
}
