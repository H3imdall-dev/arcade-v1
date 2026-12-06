//! Address path schemes (docs/WALLET.md "Address paths"): which coin type an account's keys use, and coins sitting at
//! the other scheme's paths.
//!
//! - Shared: ARCADE's first scheme, Dogecoin's coin type 3 on every mainnet coin but Bitcoin. Every account made before
//!   the standard scheme stays on it, so its @tags and coins stay where they are.
//! - Standard: each coin's registered SLIP-0044 number, as other wallets derive. New words made here.
//!
//! Restored words: the scheme is found from what the chains show ([`detect`]): wallet proofs naming one scheme's
//! addresses, else history at one scheme's addresses and none at the other's, else an @tag held by the home key that
//! both schemes share (an account made before the standard scheme), else Standard. The caller may say instead.
//!
//! `wallet.other_paths` lists coins of the active account sitting at the other scheme's paths (and, for a Standard
//! account, at its home key's hash on each chain, where a payment made by the old same-key rule would land);
//! `wallet.other_paths_move` sends one such address's coins to the account's own address.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_wallet::keys::{coin_type, kind_key, kinds_for, p2pkh_address, tag_key, AddrKind, Paths};
use arcade_wallet::secp256k1::{PublicKey, SecretKey, SECP256K1};
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};

type R = Result<Value, String>;

/// A `paths` request parameter: "shared" (or "arcade": words from ARCADE), "standard" (or "other": words from another
/// wallet). None when not given.
pub fn parse(s: Option<&str>) -> Result<Option<Paths>, String> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "arcade" => Ok(Some(Paths::Shared)),
            "other" => Ok(Some(Paths::Standard)),
            x => Paths::from_id(x).map(Some).ok_or_else(|| "paths is \"shared\" (words from ARCADE) or \"standard\" (words from another wallet)".into()),
        },
    }
}

/// The words other wallets need to find an account's coins, by its scheme (shown with the words).
pub fn other_wallets_note(paths: Paths) -> &'static str {
    match paths {
        Paths::Shared => "In other wallets use coin type 3 (Dogecoin's) for every coin except Bitcoin.",
        Paths::Standard => "Works in standard wallets.",
    }
}

/// Whether the chain is read here well enough to tell an address's coins: kept with its address index, or borrowed.
fn readable(node: &Node, p: &'static ChainParams) -> bool {
    (crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false)) || crate::borrow::is_borrowed(p.key)
}

/// Has `script` ever been used on `p` (a coin received), as far as this arcade can see: None when it can't tell.
fn seen(node: &Node, p: &'static ChainParams, address: &str, script: &[u8]) -> Option<bool> {
    if crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false) {
        return node.chain.history_count_for_script(p.chain_no, script).ok().map(|n| n > 0);
    }
    if crate::borrow::is_borrowed(p.key) {
        return crate::borrow::lender_coins(node, p, &[address.to_string()]).ok().map(|c| !c.is_empty());
    }
    None
}

/// The confirmed balance of `script` on `p` as this arcade can read it (its own index, or a lender's): None when it
/// can't tell.
pub fn script_balance(node: &Node, p: &'static ChainParams, script: &[u8]) -> Option<u64> {
    if crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false) {
        return node.chain.balance_for_script(p.chain_no, script).ok();
    }
    if crate::borrow::is_borrowed(p.key) {
        let a = arcade_ledger::address::address_of(script, p)?;
        return crate::borrow::lender_coins(node, p, &[a]).ok().map(|c| c.iter().map(|c| c.value).sum());
    }
    None
}

fn pubkey(sk: &SecretKey) -> PublicKey {
    PublicKey::from_secret_key(SECP256K1, sk)
}

/// Tag slot 0's Legacy address on `p` for these words under `paths`.
fn first_address(seed: &[u8], p: &ChainParams, paths: Paths) -> Option<String> {
    tag_key(seed, coin_type(p, paths), 0).ok().map(|x| p2pkh_address(&x.public(), p.p2pkh_version))
}

/// The scheme the holder's published wallet proofs point at: the proofs of the ARCADE owner of the home key (each
/// scheme's, where they differ) compared with the addresses each scheme derives. None when they don't tell.
fn by_proofs(node: &Node, seed: &[u8], home: &'static ChainParams) -> Option<(Paths, String)> {
    let arc = crate::arcsvc::defined().filter(|p| crate::arcsvc::usable(p))?;
    let mut score = [0usize; 2];
    let mut owners: Vec<String> = Vec::new();
    for s in [Paths::Shared, Paths::Standard] {
        let a = first_address(seed, home, s)?;
        let Some(o) = crate::hometag::address_on(arc, &a) else { continue };
        if !owners.contains(&o) {
            owners.push(o);
        }
    }
    for owner in owners {
        for (coin, address, _) in crate::walletproofs::proofs_of(node, arc, &owner).unwrap_or_default() {
            let Some(p) = arcade_chain::params::by_key(&coin) else { continue };
            if p.bip44_coin_type == p.slip44_coin_type {
                continue; // both schemes give this coin the same keys: it tells nothing
            }
            for (i, s) in [Paths::Shared, Paths::Standard].into_iter().enumerate() {
                let hit = (0..4u32).any(|idx| {
                    tag_key(seed, coin_type(p, s), idx).is_ok_and(|x| crate::coinsend::key_scripts(p, &x.public()).iter().any(|(a, _)| *a == address))
                });
                if hit {
                    score[i] += 1;
                }
            }
        }
    }
    match (score[0] > 0, score[1] > 0) {
        (true, false) => Some((Paths::Shared, "its wallet proofs name the shared-path addresses".into())),
        (false, true) => Some((Paths::Standard, "its wallet proofs name the standard-path addresses".into())),
        _ => None,
    }
}

/// How long restore detection waits for lenders of borrowed chains.
const DETECT_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

/// The scheme restored words most likely use, with the reasons (`{paths, why, shared: {...}, standard: {...}}`).
pub fn detect(node: &Node, phrase: &str) -> Result<(Paths, Value), String> {
    let seed = arcade_wallet::keys::seed_from_phrase(phrase).map_err(|e| e.to_string())?;
    let home = node.ledger_home();
    let sides = |s: Paths| {
        let a = first_address(&seed[..], home, s).unwrap_or_default();
        json!({"address": a, "tag": crate::hometag::of_address(node, &a)})
    };
    let mut ev = json!({"home": home.key, "shared": sides(Paths::Shared), "standard": sides(Paths::Standard)});
    let done = |paths: Paths, why: &str, mut ev: Value| -> Result<(Paths, Value), String> {
        ev["paths"] = json!(paths.id());
        ev["why"] = json!(why);
        Ok((paths, ev))
    };
    if let Some((s, why)) = by_proofs(node, &seed[..], home) {
        return done(s, &why, ev);
    }
    // History on the chains where the two schemes give different keys: the home chain first, then each chain read here.
    let mut used = [false; 2];
    let mut looked = Vec::new();
    // (scheme, chain, address, script) to look up: kept chains answer at once; borrowed ones ask lenders, at once and
    // for at most DETECT_WAIT (the words are saved only after this, and a restore must answer quickly).
    let mut jobs: Vec<(usize, &'static ChainParams, String, Vec<u8>)> = Vec::new();
    let chains = std::iter::once(home).chain(arcade_chain::params::ALL_CHAINS.iter().copied().filter(|p| p.chain_no != home.chain_no));
    for p in chains.filter(|p| coin_type(p, Paths::Shared) != coin_type(p, Paths::Standard)) {
        if p.chain_no != home.chain_no && !readable(node, p) {
            continue;
        }
        looked.push(p.key);
        for (i, s) in [Paths::Shared, Paths::Standard].into_iter().enumerate() {
            let Some(a) = first_address(&seed[..], p, s) else { continue };
            let Some(script) = arcade_ledger::address::script_for_address(p, &a) else { continue };
            if p.chain_no == home.chain_no && crate::hometag::of_address(node, &a).is_some() {
                used[i] = true;
            }
            jobs.push((i, p, a, script));
        }
    }
    let (now, later): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|(_, p, ..)| !crate::borrow::is_borrowed(p.key) || crate::chains::kept(node, p));
    for (i, p, a, script) in now {
        if seen(node, p, &a, &script) == Some(true) {
            used[i] = true;
        }
    }
    match node.me.get().and_then(|w| w.upgrade()) {
        Some(me) if !later.is_empty() => {
            let (tx, rx) = std::sync::mpsc::channel();
            let n = later.len();
            for (i, p, a, script) in later {
                let (tx, me) = (tx.clone(), me.clone());
                std::thread::spawn(move || {
                    let _ = tx.send((i, seen(&me, p, &a, &script) == Some(true)));
                });
            }
            drop(tx);
            let until = std::time::Instant::now() + DETECT_WAIT;
            for _ in 0..n {
                let Some(left) = until.checked_duration_since(std::time::Instant::now()) else { break };
                match rx.recv_timeout(left) {
                    Ok((i, true)) => used[i] = true,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        _ => {}
    }
    ev["looked"] = json!(looked);
    match used {
        [true, false] => return done(Paths::Shared, "the shared-path addresses have history, the standard ones none", ev),
        [_, true] => return done(Paths::Standard, "the standard-path addresses have history", ev),
        _ => {}
    }
    // The home key is the same under both schemes (ARCADE, test chains) and holds an @tag: an account made before the
    // standard scheme (a new one would have published its wallet proofs).
    if ev["shared"]["address"] == ev["standard"]["address"] && !ev["shared"]["tag"].is_null() {
        return done(Paths::Shared, "its @tag was claimed with no wallet proofs: an account made before standard paths", ev);
    }
    done(Paths::Standard, "nothing on the chains says otherwise: words from another wallet or new", ev)
}

/// The scheme for words being added here: `asked` when the request says, else [`detect`]ed. (scheme, evidence).
pub fn for_restore(node: &Node, phrase: &str, asked: Option<Paths>) -> (Paths, Value) {
    match asked {
        Some(s) => (s, json!({"paths": s.id(), "why": "chosen"})),
        None => detect(node, phrase).unwrap_or_else(|e| (Paths::Shared, json!({"paths": "shared", "why": e}))),
    }
}

// ---------------------------------------------------------------- coins at other paths

/// One address of the active account's words outside its own scheme: where it is and the key that spends it.
struct Find {
    p: &'static ChainParams,
    address: String,
    script: Vec<u8>,
    key: SecretKey,
    path: String,
    why: &'static str,
}

/// Every address worth looking at on `p` for the account in use: each tag slot's (at least slot 0) of every kind under
/// the other scheme, and for a Standard account its home key's hash on `p` (old same-key payments). Its own addresses
/// are left out.
fn finds_on(node: &Node, seed: &[u8], p: &'static ChainParams) -> Vec<Find> {
    let paths = node.app.paths();
    let own_ct = coin_type(p, paths);
    let other_ct = coin_type(p, paths.other());
    let own: Vec<Vec<u8>> = crate::coinsend::own_scripts(node, p).unwrap_or_default().into_iter().map(|(_, s)| s).collect();
    let mut out: Vec<Find> = Vec::new();
    let push = |out: &mut Vec<Find>, address: String, script: Vec<u8>, key: SecretKey, path: String, why: &'static str| {
        if !own.contains(&script) && !out.iter().any(|f| f.script == script) {
            out.push(Find { p, address, script, key, path, why });
        }
    };
    if other_ct != own_ct {
        let slots = node.app.tag_keys(p.chain_no).map(|k| k.iter().map(|k| k.index + 1).max().unwrap_or(1)).unwrap_or(1).clamp(1, 8);
        for idx in 0..slots {
            for &kind in kinds_for(p) {
                let Ok(x) = kind_key(seed, kind, other_ct, idx) else { continue };
                for (a, sc) in crate::coinsend::kind_scripts(p, kind, &x.public()) {
                    push(&mut out, a, sc, x.key, kind.path(other_ct, idx), "other_scheme");
                }
            }
        }
    }
    if paths == Paths::Standard {
        let home = node.ledger_home();
        let home_ct = coin_type(home, paths);
        if home_ct != own_ct {
            if let Ok(x) = tag_key(seed, home_ct, 0) {
                for (a, sc) in crate::coinsend::key_scripts(p, &x.public()) {
                    push(&mut out, a, sc, x.key, AddrKind::Legacy.path(home_ct, 0), "home_key");
                }
            }
        }
    }
    out
}

fn seed(node: &Node) -> Result<impl std::ops::Deref<Target = [u8; 64]>, String> {
    arcade_wallet::keys::seed_from_phrase(&node.app.phrase().map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// `wallet.other_paths {chain?}`: per chain read here, the active account's addresses at the other scheme's paths
/// (and a Standard account's home-key addresses) that hold coins.
pub fn other_paths(node: &Node, chain: Option<&str>) -> R {
    let chains: Vec<&'static ChainParams> = match chain.filter(|c| !c.is_empty()) {
        Some(k) => vec![arcade_chain::params::by_key(k).ok_or_else(|| format!("unknown chain {k}"))?],
        None => arcade_chain::params::ALL_CHAINS.to_vec(),
    };
    other_paths_on(node, &chains)
}

fn other_paths_on(node: &Node, chains: &[&'static ChainParams]) -> R {
    let seed = seed(node)?;
    let paths = node.app.paths();
    let (mut found, mut unread, mut looked) = (Vec::new(), Vec::new(), 0usize);
    for p in chains.iter().copied() {
        let finds = finds_on(node, &seed[..], p);
        if finds.is_empty() {
            continue;
        }
        if !readable(node, p) {
            unread.push(p.key);
            continue;
        }
        looked += finds.len();
        let balances: Vec<Option<u64>> = if crate::borrow::is_borrowed(p.key) && !crate::chains::kept(node, p) {
            // One lender scan for the chain's addresses.
            let addrs: Vec<String> = finds.iter().map(|f| f.address.clone()).collect();
            match crate::borrow::lender_coins(node, p, &addrs) {
                Ok(coins) => finds.iter().map(|f| Some(coins.iter().filter(|c| c.script == f.script).map(|c| c.value).sum())).collect(),
                Err(_) => {
                    unread.push(p.key);
                    continue;
                }
            }
        } else {
            finds.iter().map(|f| script_balance(node, p, &f.script)).collect()
        };
        for (f, b) in finds.iter().zip(balances) {
            if let Some(b) = b.filter(|b| *b > 0) {
                found.push(json!({"chain": p.key, "address": f.address, "path": f.path, "why": f.why, "balance": b, "unit": crate::explorer::unit(p)}));
            }
        }
    }
    Ok(json!({"paths": paths.id(), "other": paths.other().id(), "found": found, "looked": looked, "unread": unread,
              "note": other_wallets_note(paths)}))
}

/// The spendable coins of one find: confirmed, mature, not spent by a waiting transaction, no inscription on them.
fn coins_of(node: &Node, f: &Find) -> Result<Vec<Utxo>, String> {
    let p = f.p;
    let mut coins = Vec::new();
    if crate::chains::kept(node, p) && node.chain.addresses_on(p.chain_no).unwrap_or(false) && !crate::arcsvc::runs(p) {
        let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).unwrap_or(0);
        for (op, value, _) in node.chain.coins_for_script(p, &f.script).map_err(|e| e.to_string())? {
            if node.chain.mempool_spender(p.chain_no, &op).map_err(|e| e.to_string())?.is_some() {
                continue;
            }
            if let Some(c) = node.chain.coin(p, &op).map_err(|e| e.to_string())? {
                if c.coinbase && c.height + p.coinbase_maturity > tip || crate::coinsend::young_pegout(node, p, &op, c.height, tip) {
                    continue;
                }
            }
            coins.push(Utxo { outpoint: op, value, script: f.script.clone() });
        }
    } else if crate::borrow::is_borrowed(p.key) {
        coins = crate::borrow::spendable(node, p, &f.script);
        if coins.is_empty() {
            // Not one of the addresses the borrowed copy watches: a lender's index, each coin checked.
            for c in crate::borrow::lender_coins(node, p, std::slice::from_ref(&f.address))? {
                if c.coinbase && c.confirmations < p.coinbase_maturity {
                    continue;
                }
                coins.push(Utxo { outpoint: c.op, value: c.value, script: f.script.clone() });
            }
        }
    } else {
        return Err(format!("{} is neither kept with its address index nor borrowed here", p.name));
    }
    Ok(crate::ordsafe::keep_free(node, p, coins))
}

/// `wallet.other_paths_move {chain, address, broadcast?}`: every coin of one address [`other_paths`] found, to the
/// account's own receiving address on that chain, signed here like an ordinary send (broadcast false: built and shown,
/// nothing sent).
pub fn other_paths_move(node: &Node, chain: &str, address: &str, broadcast: bool) -> R {
    let p = arcade_chain::params::by_key(chain).ok_or_else(|| format!("unknown chain {chain}"))?;
    move_on(node, p, address, broadcast)
}

fn move_on(node: &Node, p: &'static ChainParams, address: &str, broadcast: bool) -> R {
    let seed = seed(node)?;
    let address = address.trim();
    let f = finds_on(node, &seed[..], p).into_iter().find(|f| f.address == address).ok_or("that address is not one of this account's addresses at other paths on that chain")?;
    let coins = coins_of(node, &f)?;
    if coins.is_empty() {
        return Err(format!("{address} has no coins that can be moved now (none, still waiting, or carrying an inscription)"));
    }
    let (_, sk) = node.app.tag_key(p, 0).map_err(|e| e.to_string())?;
    let (to, to_script) = crate::coinsend::key_scripts(p, &pubkey(&sk)).into_iter().next().ok_or("no receiving address")?;
    let fp = crate::coinsend::fee_policy(p);
    let rate = fp.fallback_per_kb.max(fp.floor_per_kb);
    let total: u64 = coins.iter().map(|c| c.value).sum();
    let vsize = arcade_wallet::tx::estimate_vsize_coins(&coins, &[to_script.len()]) as u64;
    let fee = arcade_wallet::tx::fee_for_size(p, vsize, rate);
    let amount = total.checked_sub(fee).filter(|a| *a >= fp.dust).ok_or_else(|| format!("{address} holds less than the fee and dust ({} smallest units)", fee + fp.dust))?;
    let outs = vec![arcade_wallet::tx::TxOutSpec { value: amount, script: to_script }];
    let tx = arcade_wallet::tx::sign_keys(p, if p.format.segwit { 2 } else { 1 }, &coins, &outs, std::slice::from_ref(&f.key), arcade_app::now() as u32)?;
    if !arcade_wallet::tx::verify_keyhash(p, &tx, &coins) {
        return Err("the signed transaction didn't verify".into());
    }
    let mut out = json!({"chain": p.key, "from": address, "path": f.path, "to": to, "amount": amount, "fee": fee, "inputs": coins.len(),
                         "txid": tx.txid.to_hex(), "size": tx.raw.len(), "sent": false, "hex": hex::encode(&tx.raw)});
    if broadcast {
        crate::receipts::signed(node, p.key, &tx.txid);
        let r = if crate::chains::kept(node, p) && !crate::borrow::is_borrowed(p.key) {
            crate::sitesvc::broadcast(node, &json!({"hex": hex::encode(&tx.raw), "chain": p.key}))?
        } else {
            crate::borrow::broadcast_tx(node, p, &tx).map_err(|(e, _)| e)?
        };
        out["sent"] = json!(true);
        out["broadcast"] = r;
        let _ = node.app.event("wallet", &format!("moved {} {} from {address} ({}) to {to}", amount as f64 / 1e8, p.name, f.path));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABOUT: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn the_paths_parameter() {
        assert_eq!(parse(None).unwrap(), None);
        assert_eq!(parse(Some("")).unwrap(), None);
        assert_eq!(parse(Some("Shared")).unwrap(), Some(Paths::Shared));
        assert_eq!(parse(Some("arcade")).unwrap(), Some(Paths::Shared));
        assert_eq!(parse(Some("standard")).unwrap(), Some(Paths::Standard));
        assert_eq!(parse(Some("other")).unwrap(), Some(Paths::Standard));
        assert!(parse(Some("bip84")).is_err());
    }

    /// Restored words with nothing on the chains are Standard; with an @tag on the shared home address (an account made
    /// before standard paths, no proofs), Shared; and the caller's choice wins.
    #[test]
    fn restore_detection_follows_the_tag() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        let home = node.ledger_home();
        let _ = node.chain.add_indexer(home.chain_no, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let (s, ev) = detect(node, ABOUT).unwrap();
        assert_eq!(s, Paths::Standard, "{ev}");
        // The home key is the same under both schemes on a test chain; an @tag held by it says "made before".
        let seed = arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap();
        let a = first_address(&seed[..], home, Paths::Shared).unwrap();
        assert_eq!(Some(&a), first_address(&seed[..], home, Paths::Standard).as_ref());
        crate::hometag::tests::put_tag(node, home.chain_no, "abandon", &a);
        let (s, ev) = detect(node, ABOUT).unwrap();
        assert_eq!(s, Paths::Shared, "{ev}");
        assert_eq!(ev["shared"]["tag"], "abandon");
        assert_eq!(for_restore(node, ABOUT, Some(Paths::Standard)).0, Paths::Standard);
        assert_eq!(for_restore(node, ABOUT, None).0, Paths::Shared);
    }

    /// ARCADE derives the same keys under both schemes (3 on mainnet, 1 on testnet).
    #[test]
    fn arcade_is_the_same_either_way() {
        for net in [&arcade_arc::params::MAINNET, &arcade_arc::params::TESTNET] {
            let p = arcade_arc::store::chain_params(net, &arcade_chain::Hash256::default());
            assert_eq!(coin_type(p, Paths::Shared), coin_type(p, Paths::Standard), "{}", p.key);
        }
    }

    /// A standard account on a chain whose two coin types differ (a test chain given SLIP-0044 number 2): coins sent to
    /// its shared-path address are found, and moved to its own address, all of them less the fee.
    #[test]
    fn coins_at_the_other_scheme_are_found_and_moved() {
        use crate::sitesvc::tests::{block, p2pkh, setup_with, tx};
        let t = setup_with(|p| p.slip44_coin_type = 2);
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let seed = arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap();
        let old = tag_key(&seed[..], p.bip44_coin_type, 0).unwrap().public();
        let (old_addr, old_script) = (p2pkh_address(&old, p.p2pkh_version), arcade_wallet::keys::p2pkh_script_for(&old));
        let own = node.app.tag_key(p, 0).unwrap().0.address;
        assert_ne!(own, old_addr, "the standard account's own address is another key");
        let r = other_paths_on(node, &[p]).unwrap();
        assert!(r["found"].as_array().unwrap().is_empty(), "{r}");
        let fund = tx(&[(t.spend.txid, 0)], &[(300_000_000, old_script)], 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, p2pkh(3))], 4), fund], 4)]).unwrap();
        let r = other_paths_on(node, &[p]).unwrap();
        let found = r["found"].as_array().unwrap();
        assert_eq!(found.len(), 1, "{r}");
        assert_eq!((found[0]["address"].as_str(), found[0]["path"].as_str(), found[0]["balance"].as_u64()), (Some(old_addr.as_str()), Some("m/44'/1'/0'/0/0"), Some(300_000_000)));
        assert_eq!(r["paths"], "standard");
        let m = move_on(node, p, &old_addr, false).unwrap();
        assert_eq!(m["to"], own.as_str());
        assert_eq!(m["amount"].as_u64().unwrap() + m["fee"].as_u64().unwrap(), 300_000_000);
        assert_eq!(m["sent"], false);
        // Not one of its other-path addresses: refused.
        assert!(move_on(node, p, &own, false).is_err());
    }
}
