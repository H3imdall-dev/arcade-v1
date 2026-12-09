//! Imported wallets: keys from elsewhere that this wallet holds alongside its own, as the
//! original arcade's accounts keep them (wallet_js importWallet): a WIF key, or another wallet's
//! words giving exactly ONE address, m/<44|49|84>'/<coin>'/0'/0/0, in one of three kinds
//! (legacy P2PKH, P2SH-P2WPKH, P2WPKH). Kept encrypted like the phrase; nothing is published.
//!
//! Words are tried at both path schemes' coin types (docs/WALLET.md "Address paths"): the coin's registered SLIP-0044
//! number, as other wallets derive, and ARCADE's shared one (Dogecoin's 3); each candidate's address and balance are
//! in the answer, and the one with coins is imported (or the one `paths` names). The coin type is kept with the entry.

use crate::node::Node;
use arcade_chain::params::ChainParams;
// Every coin and the ARCADE chain this arcade knows (an ARCADE key may be imported, e.g. a publisher's, to sign as its @tag).
use crate::chains::find as by_key;
use arcade_ledger::address::{base58check, hash160, p2pkh_script};
use arcade_wallet::keys::{from_wif, XPriv, HARDENED};
use arcade_wallet::secp256k1::{PublicKey, SecretKey, SECP256K1};
use serde_json::{json, Value};

const LIST: &str = "_list";
/// The original's limit (wallet_imports.py CAP_PER_CHAIN).
const PER_CHAIN: usize = 20;
pub const KINDS: [&str; 3] = ["legacy", "p2sh-p2wpkh", "p2wpkh"];

fn purpose(kind: &str) -> u32 {
    match kind {
        "p2sh-p2wpkh" => 49,
        "p2wpkh" => 84,
        _ => 44,
    }
}

/// The output script an address of this kind pays to.
pub fn script_for(kind: &str, pk: &PublicKey) -> Vec<u8> {
    let h = hash160(&pk.serialize());
    match kind {
        "p2wpkh" => [&[0x00, 0x14][..], &h].concat(),
        "p2sh-p2wpkh" => {
            let redeem = [&[0x00, 0x14][..], &h].concat();
            arcade_ledger::address::p2sh_script(&hash160(&redeem))
        }
        _ => p2pkh_script(&h),
    }
}

pub fn address_for(p: &ChainParams, kind: &str, pk: &PublicKey) -> Result<String, String> {
    let h = hash160(&pk.serialize());
    match kind {
        "legacy" => Ok(base58check(p.p2pkh_version, &h)),
        "p2sh-p2wpkh" => {
            let redeem = [&[0x00, 0x14][..], &h].concat();
            Ok(base58check(p.p2sh_version, &hash160(&redeem)))
        }
        "p2wpkh" => {
            let hrp = p.bech32_hrp.ok_or_else(|| format!("{} has no SegWit (bech32) addresses", p.name))?;
            Ok(arcade_ledger::address::bech32::segwit_v0(hrp, &h))
        }
        _ => Err("addr_kind is legacy, p2sh-p2wpkh or p2wpkh".into()),
    }
}

fn is_words(secret: &str) -> bool {
    secret.split_whitespace().count() >= 12
}

/// The key a secret (WIF or words) gives on a chain, and whether it is compressed. Words derive with `coin_type`.
fn key_of(p: &ChainParams, secret: &str, kind: &str, coin_type: u32) -> Result<(SecretKey, bool, &'static str), String> {
    let s = secret.trim();
    if is_words(s) {
        let seed = arcade_wallet::keys::seed_from_phrase(s).map_err(|e| format!("those words aren't a recovery phrase: {e}"))?;
        let x: XPriv = XPriv::master(&seed[..])
            .and_then(|m| m.derive(&[purpose(kind) | HARDENED, coin_type | HARDENED, HARDENED, 0, 0]))
            .map_err(|e| e.to_string())?;
        return Ok((x.key, true, "phrase"));
    }
    let (version, sk, compressed) = from_wif(s).ok_or("that is neither a WIF key nor a recovery phrase")?;
    if version != p.wif_version {
        return Err(format!("that key is not a {} key", p.name));
    }
    if kind != "legacy" && !compressed {
        return Err("SegWit addresses need a compressed key".into());
    }
    Ok((sk, compressed, "wif"))
}

pub(crate) fn list_raw(node: &Node) -> Vec<Value> {
    node.app.imported_key(LIST).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(node: &Node, l: &[Value]) -> Result<(), String> {
    node.app.put_imported_key(LIST, json!(l).to_string().as_bytes()).map_err(|e| e.to_string())
}

fn secret_name(net: &str, address: &str) -> String {
    format!("{net}/{address}")
}

/// Import a wallet: `secret` is a WIF key or a wallet's words (one address, index 0). Words: at both path schemes'
/// coin types, the one `paths` names, else the one holding coins, else the standard one (other wallets').
pub fn import(node: &Node, chain: &str, secret: &str, kind: &str, name: &str, source: &str, paths: Option<arcade_app::Paths>) -> Result<Value, String> {
    let p = by_key(chain).ok_or_else(|| format!("unknown chain {chain}"))?;
    let kind = if kind.is_empty() { "legacy" } else { kind };
    if !KINDS.contains(&kind) {
        return Err("addr_kind is legacy, p2sh-p2wpkh or p2wpkh".into());
    }
    // The candidates: (scheme, coin type, key, compressed, address, balance).
    let schemes: Vec<arcade_app::Paths> = if is_words(secret) {
        let mut v = vec![arcade_app::Paths::Standard];
        if arcade_wallet::keys::coin_type(p, arcade_app::Paths::Shared) != arcade_wallet::keys::coin_type(p, arcade_app::Paths::Standard) {
            v.push(arcade_app::Paths::Shared);
        }
        v
    } else {
        vec![arcade_app::Paths::Shared]
    };
    let mut cands = Vec::new();
    for s in schemes {
        let ct = arcade_wallet::keys::coin_type(p, s);
        let (sk, compressed, from) = key_of(p, secret, kind, ct)?;
        let pk = PublicKey::from_secret_key(SECP256K1, &sk);
        let (address, script) = if compressed {
            (address_for(p, kind, &pk)?, script_for(kind, &pk))
        } else {
            let h = hash160(&pk.serialize_uncompressed());
            (base58check(p.p2pkh_version, &h), p2pkh_script(&h))
        };
        let balance = crate::pathsvc::script_balance(node, p, &script);
        cands.push((s, ct, sk, compressed, from, address, balance));
    }
    let shown: Vec<Value> = cands.iter().filter(|_| is_words(secret)).map(|(s, ct, _, _, _, a, b)| {
        json!({"paths": s.id(), "path": format!("m/{}'/{ct}'/0'/0/0", purpose(kind)), "address": a, "balance": b})
    }).collect();
    // Asked for one scheme: that one. Else the one candidate holding coins; with none (or both) holding coins and more
    // than one candidate, nothing is guessed: the caller says (paths_unknown, crate::pathsvc::UNKNOWN).
    let pick = match paths {
        Some(want) => cands.iter().position(|c| c.0 == want).unwrap_or(0),
        None if cands.len() == 1 => 0,
        None => {
            let holding: Vec<usize> = (0..cands.len()).filter(|&i| cands[i].6.is_some_and(|b| b > 0)).collect();
            match holding[..] {
                [i] => i,
                _ => {
                    let list: Vec<String> = cands.iter().map(|c| format!("{} {} ({})", c.0.id(), c.5, c.6.map_or("balance not readable here".to_string(), |b| format!("{} {}", b as f64 / 1e8, p.name)))).collect();
                    return Err(format!("{} ({})", crate::pathsvc::UNKNOWN, list.join("; ")));
                }
            }
        }
    };
    let (scheme, coin_type, _sk, compressed, from, address, _) = cands.swap_remove(pick);
    let mut l = list_raw(node);
    if let Some(e) = l.iter().find(|e| e["net"] == p.net && e["address"] == address.as_str()) {
        return Ok(json!({"imported": false, "wallet": e, "why": "already imported"}));
    }
    if l.iter().filter(|e| e["net"] == p.net).count() >= PER_CHAIN {
        return Err(format!("at most {PER_CHAIN} imported wallets per chain"));
    }
    // Keep the secret as given (a WIF, or the words), encrypted like the phrase.
    let kept = if from == "phrase" {
        arcade_wallet::keys::check_phrase(secret).map_err(|e| e.to_string())?
    } else {
        secret.trim().to_string()
    };
    node.app.put_imported_key(&secret_name(p.net, &address), kept.as_bytes()).map_err(|e| e.to_string())?;
    let name = name.trim().chars().take(60).collect::<String>();
    let mut e = json!({"chain": p.key, "net": p.net, "address": address, "kind": from, "addr_kind": kind, "compressed": compressed,
                   "name": name, "made": arcade_app::now(), "source": source});
    if from == "phrase" {
        e["coin_type"] = json!(coin_type);
    }
    l.push(e.clone());
    save(node, &l)?;
    let _ = node.app.event("wallet", &format!("imported a {} wallet {address}", p.name));
    Ok(json!({"imported": true, "wallet": e, "paths": if from == "phrase" { json!(scheme.id()) } else { Value::Null }, "candidates": shown}))
}

/// Imported wallets, with balances where this arcade keeps addresses for that chain.
pub fn list(node: &Node) -> Value {
    let out: Vec<Value> = list_raw(node)
        .into_iter()
        .map(|mut e| {
            // Not known now (crate::balknown): null with the why, never a 0.
            let known = by_key(e["chain"].as_str().unwrap_or("")).map(|p| crate::balknown::of_wallet(node, p));
            let bal = by_key(e["chain"].as_str().unwrap_or("")).filter(|_| known.as_ref().is_some_and(|k| k.known())).and_then(|p| {
                let installed = p.chain_no == node.params.chain_no || node.extra.lock().unwrap().contains_key(p.key);
                // A borrowed copy answers while an installed chain catches up.
                let borrowed = crate::borrow::is_borrowed(p.key);
                if !borrowed && (!installed || !node.chain.addresses_on(p.chain_no).unwrap_or(false)) {
                    return None;
                }
                let (sk, ..) = key_for(node, &e)?;
                let pk = PublicKey::from_secret_key(SECP256K1, &sk);
                let sc = if e["compressed"] == false { p2pkh_script(&hash160(&pk.serialize_uncompressed())) } else { script_for(e["addr_kind"].as_str().unwrap_or("legacy"), &pk) };
                if borrowed {
                    return crate::borrow::balance(node, p, &sc);
                }
                node.chain.balance_for_script(p.chain_no, &sc).ok()
            });
            e["balance"] = json!(bal);
            if let Some(k) = &known {
                k.put(&mut e, false);
            }
            // Compressed keys of every import kind sign here (P2SH-P2WPKH too, since the address kinds).
            e["spendable_here"] = json!(e["compressed"] != false);
            e
        })
        .collect();
    json!(out)
}

/// The key of an imported wallet entry: (key, chain params, compressed).
pub fn key_for(node: &Node, e: &Value) -> Option<(SecretKey, &'static ChainParams, bool)> {
    let p = by_key(e["chain"].as_str()?)?;
    let s = node.app.imported_key(&secret_name(p.net, e["address"].as_str()?)).ok().flatten()?;
    // Words imported before both schemes were tried: the shared coin type.
    let ct = e["coin_type"].as_u64().map(|c| c as u32).unwrap_or(p.bip44_coin_type);
    let (sk, compressed, _) = key_of(p, &String::from_utf8(s).ok()?, e["addr_kind"].as_str().unwrap_or("legacy"), ct).ok()?;
    Some((sk, p, compressed))
}

/// Every imported wallet on one chain (by key): (address, output script, key, addr_kind).
/// For watchers (borrowed coins) and spending.
pub fn wallets_on(node: &Node, chain: &str) -> Vec<(String, Vec<u8>, SecretKey, String)> {
    list_raw(node)
        .into_iter()
        .filter(|e| e["chain"] == chain)
        .filter_map(|e| {
            let (sk, _, compressed) = key_for(node, &e)?;
            let pk = PublicKey::from_secret_key(SECP256K1, &sk);
            let kind = e["addr_kind"].as_str().unwrap_or("legacy").to_string();
            let sc = if compressed { script_for(&kind, &pk) } else { p2pkh_script(&hash160(&pk.serialize_uncompressed())) };
            Some((e["address"].as_str()?.to_string(), sc, sk, kind))
        })
        .collect()
}

pub fn remove(node: &Node, chain: &str, address: &str) -> Result<Value, String> {
    let p = by_key(chain).ok_or_else(|| format!("unknown chain {chain}"))?;
    let mut l = list_raw(node);
    let n = l.len();
    l.retain(|e| !(e["net"] == p.net && e["address"] == address));
    if l.len() == n {
        return Err("no such imported wallet".into());
    }
    save(node, &l)?;
    let _ = node.app.drop_imported_key(&secret_name(p.net, address));
    Ok(json!({"removed": address}))
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Another wallet's words on Litecoin: its SLIP-0044 path (coin 2, what Litecoin wallets show) and ARCADE's shared
    /// one (coin 3) are both candidates; with nothing to tell them apart, nothing is imported until the caller says
    /// which (paths_unknown); asked for, each one. The entry keeps its coin type, so its key comes back the same.
    #[test]
    fn words_are_tried_at_both_coin_types() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let ltc = by_key("ltc").unwrap();
        let at = |ct: u32| address_for(ltc, "legacy", &PublicKey::from_secret_key(SECP256K1, &key_of(ltc, words, "legacy", ct).unwrap().0)).unwrap();
        assert_eq!(at(2), "LUWPbpM43E2p7ZSh8cyTBEkvpHmr3cB8Ez");
        assert_eq!(at(3), "LRzimYwxBz25C8gsL6XYyF7fjWaDnSRa4k");
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet(None).unwrap();
        let e = import(node, "ltc", words, "legacy", "", "manual", None).unwrap_err();
        assert_eq!(crate::api::error_code(&e), "paths_unknown", "{e}");
        assert!(e.contains("LUWPbpM43E2p7ZSh8cyTBEkvpHmr3cB8Ez") && e.contains("LRzimYwxBz25C8gsL6XYyF7fjWaDnSRa4k"), "{e}");
        let r = import(node, "ltc", words, "legacy", "", "manual", Some(arcade_app::Paths::Standard)).unwrap();
        assert_eq!((r["wallet"]["address"].as_str(), r["paths"].as_str()), (Some("LUWPbpM43E2p7ZSh8cyTBEkvpHmr3cB8Ez"), Some("standard")));
        assert_eq!(r["candidates"].as_array().unwrap().len(), 2);
        assert_eq!(r["candidates"][1]["path"], "m/44'/3'/0'/0/0");
        let r = import(node, "ltc", words, "legacy", "", "manual", Some(arcade_app::Paths::Shared)).unwrap();
        assert_eq!(r["wallet"]["address"], "LRzimYwxBz25C8gsL6XYyF7fjWaDnSRa4k");
        for e in list_raw(node) {
            let (sk, ..) = key_for(node, &e).unwrap();
            assert_eq!(address_for(ltc, "legacy", &PublicKey::from_secret_key(SECP256K1, &sk)).unwrap(), e["address"].as_str().unwrap());
        }
    }

    #[test]
    fn phrase_gives_index_zero_of_its_kind() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let p = by_key("btc").unwrap();
        // BIP44/49/84 test vectors for this phrase (coin 0, account 0, index 0).
        for (kind, want) in [
            ("legacy", "1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA"),
            ("p2sh-p2wpkh", "37VucYSaXLCAsxYyAPfbSi9eh4iEcbShgf"),
            ("p2wpkh", "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu"),
        ] {
            let (sk, c, from) = key_of(p, words, kind, p.slip44_coin_type).unwrap();
            assert!(c);
            assert_eq!(from, "phrase");
            let pk = PublicKey::from_secret_key(SECP256K1, &sk);
            assert_eq!(address_for(p, kind, &pk).unwrap(), want, "{kind}");
        }
    }
}
