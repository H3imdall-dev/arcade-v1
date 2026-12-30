//! Wallet proofs on profiles (Martin 2026-11-18: "all of the addresses that are associated with that profile, all coin
//! types, including all imported wallets, each sign ... and have them published automatically when the profile is
//! published"): every address of this wallet's, on every coin this arcade knows, and every imported wallet sign that
//! they belong to its ARCADE address (A:// op 7, arcade_ledger::aproto), so a card shows each as verifiably theirs.
//!
//! Published by itself, no card (Martin: the ARCADE it costs came from the faucet): with the profile, and again
//! whenever the set changes (a wallet imported or removed). The newest set wins; a removed wallet's proof stays in
//! the chain's history but leaves every card. A set goes out in records of 7 proofs, each with the set's number
//! (higher than the chain's last for this owner), so its records count in whatever order a block holds them.

use crate::node::Node;
use arcade_ledger::aproto::{self, WalletProof};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How often the set is looked at, and how long a set sent waits for a block before it is sent again.
const LOOK_EVERY: Duration = Duration::from_secs(10 * 60);
const RESEND_AFTER: Duration = Duration::from_secs(60 * 60);

/// The height on each ARCADE network from which op 7 is known (the same on every arcade that runs it).
pub fn known_from(net: &str) -> Option<u64> {
    if crate::arcsvc::local() {
        return Some(0); // a closed test network (--arc-local): from its start
    }
    match net {
        "arctest" => Some(2_000),
        _ => None,
    }
}

/// The height on each ARCADE network from which a wallet proof may name a Taproot address (BIP86, the wallet's m/86'
/// key). Off on the shared networks until a height is agreed (Martin's call): a record naming one is refused by every
/// arcade before it, so this wallet leaves its Taproot addresses out of its set until the chain takes them.
pub fn taproot_known_from(net: &str) -> Option<u64> {
    if crate::arcsvc::local() {
        return Some(0);
    }
    let _ = net;
    None
}

/// What was sent last for each owner (the ARCADE address the proofs belong to), and when: owner -> (the set, at).
/// Per owner: an arcade holds several accounts, and one account's "sent already" says nothing about another's.
static SENT: Mutex<BTreeMap<String, (BTreeSet<(String, String)>, Instant)>> = Mutex::new(BTreeMap::new());

/// Why an owner's proofs weren't replaced: the chain's set is this account's under the other path scheme (another
/// arcade with the same words, [`publish`]). No entry when there is no such conflict (or it has not been looked at
/// yet). Per owner: before, one account's conflict showed on whichever account was switched to (PR 97 re-review, F5).
static CONFLICT: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// The ARCADE address the active account's proofs belong to, when the ARCADE chain can be written here.
fn owner_here(node: &Node) -> Option<String> {
    let p = crate::arcledger::write_chain().ok()?;
    crate::arcledger::sender(node, p).ok().map(|s| s.0)
}

/// The proof conflict last found for the account in use, if any (wallet.paths shows it).
pub fn conflict(node: &Node) -> Option<String> {
    conflict_of(&owner_here(node)?)
}

/// The proof conflict last found for `owner`'s proofs, if any.
fn conflict_of(owner: &str) -> Option<String> {
    CONFLICT.lock().unwrap().get(owner).cloned()
}

/// Forget the conflict noted for the account in use: its path scheme was switched, and what was found under the old
/// scheme says nothing about the new one (the next look finds what holds now).
pub fn forget_conflict(node: &Node) {
    if let Some(o) = owner_here(node) {
        CONFLICT.lock().unwrap().remove(&o);
    }
}

/// Why a set is being published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// By itself (the look every 10 minutes, a new wallet, a profile): only when the set differs from the chain's
    /// and was not sent in the last hour.
    Look,
    /// The owner changed what their card shows, or asked for it now (`a.wallets_publish {force}`): sent even when the
    /// chain's set looks the same or one was just sent. Never over another scheme's set.
    Now,
    /// The owner said "replace" (`a.wallets_publish {replace}`): as `Now`, and the only way a set naming this
    /// account's addresses under the other path scheme is replaced.
    Replace,
}

/// How many of the chain's proofs `have` name this account's own addresses under the other path scheme, on coins where
/// the two schemes give different keys (tag slots 0 to 3, every address kind). None when there are none.
fn other_scheme_proofs(node: &Node, have: &BTreeSet<(String, String)>) -> Option<usize> {
    let (words, paths) = node.app.words().ok()?;
    let seed = arcade_wallet::keys::seed_from_phrase(&words).ok()?;
    let other = paths.other();
    let n = have
        .iter()
        .filter(|(coin, address)| {
            let Some(p) = arcade_chain::params::by_key(coin) else { return false };
            arcade_wallet::keys::tells_scheme(p)
                && (0..4u32).any(|i| {
                    arcade_wallet::keys::tag_key(&seed[..], arcade_wallet::keys::coin_type(p, other), i)
                        .is_ok_and(|x| crate::coinsend::key_scripts(p, &x.public()).iter().any(|(a, _)| a == address))
                })
        })
        .count();
    (n > 0).then_some(n)
}

/// Whether this account's wallet proofs are in a block (a non-empty set on the chain, its own or a keeper's copy). A
/// standard-path account claims its @tag only then (crate::claims::start_on): before, a payment to the @tag in another
/// coin would follow the same-key rule to an address its wallet doesn't show.
#[cfg_attr(test, allow(dead_code))] // tests have no ARCADE chain: for_claim's reads are given (TEST_CLAIM_READS)
pub fn confirmed(node: &Node) -> Result<bool, String> {
    let p = crate::arcledger::write_chain()?;
    let owner = crate::arcledger::sender(node, p)?.0;
    Ok(match crate::arcledger::borrowed_wallet_state(node, &owner)? {
        Some(v) => v["proven"].as_array().is_some_and(|a| a.iter().any(|x| x[2].as_u64().unwrap_or(0) > 0)),
        None => proven(node, p.chain_no, &owner).iter().any(|(.., h)| *h > 0),
    })
}

/// What a standard-path account's @tag claim waits for (crate::claims::start_on).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForClaim {
    /// Its proofs are in a block: claim.
    Confirmed,
    /// Nothing sent yet: the ARCADE to pay for the proofs hasn't arrived (what is needed and what is there).
    NoCoins(String),
    /// Sent, waiting for a block.
    Waiting,
    /// The chain holds this account's proofs for the other path scheme (the words why, and what to do).
    Conflict(String),
    /// Whether they are in a block can't be read here now, or they can't be sent (the words why).
    Unreadable(String),
}

#[cfg(test)]
thread_local! {
    /// Tests have no ARCADE chain to read or send on: what [`confirmed`] and [`publish`] answer for [`for_claim`]
    /// (None: the proofs are in a block). The rule itself ([`claim_state`]) runs as it does outside tests.
    pub(crate) static TEST_CLAIM_READS: std::cell::RefCell<Option<(Result<bool, String>, Result<Value, String>)>> = const { std::cell::RefCell::new(None) };
}

/// Where the active account's proofs stand for an @tag claim; when they are not in a block they are sent now, if they
/// can be.
pub fn for_claim(node: &Node) -> ForClaim {
    #[cfg(test)]
    return {
        let _ = node;
        let (in_block, sent) = TEST_CLAIM_READS.with(|c| c.borrow().clone()).unwrap_or((Ok(true), Ok(Value::Null)));
        claim_state(in_block, || sent)
    };
    #[cfg(not(test))]
    return claim_state(confirmed(node), || publish(node, How::Look));
}

/// [`for_claim`]'s rule: `in_block` is [`confirmed`]'s answer; `send` publishes the set ([`publish`]) and is only
/// asked when the proofs are read and not in a block. A read that failed is never "not there": it is said, with why
/// (before, it was "try again in a few minutes" for ever: PR 97 re-review, F3).
fn claim_state(in_block: Result<bool, String>, send: impl FnOnce() -> Result<Value, String>) -> ForClaim {
    match in_block {
        Ok(true) => return ForClaim::Confirmed,
        Err(e) => return ForClaim::Unreadable(e),
        Ok(false) => {}
    }
    match send() {
        Err(e) => ForClaim::Unreadable(format!("they could not be sent ({e})")),
        Ok(v) if v["sent"] == true => ForClaim::Waiting,
        Ok(v) => {
            let why = v["why"].as_str().unwrap_or("not sent").to_string();
            match v["state"].as_str() {
                Some("no_coins") => ForClaim::NoCoins(why),
                // Sent before, or the chain's copy shows them and no block holds them yet.
                Some("waiting" | "held") => ForClaim::Waiting,
                Some("conflict") => ForClaim::Conflict(why),
                _ => ForClaim::Unreadable(why),
            }
        }
    }
}

/// Every address to prove: (coin, address, key, compressed). This wallet's own on each coin (the key holding a tag
/// there, else its first), then each imported wallet's; the ARCADE chain itself is the owner, not proven.
fn signers(node: &Node) -> Vec<(String, String, arcade_wallet::SecretKey, bool)> {
    let hidden = hidden(node);
    let mut all = every_signer(node);
    all.retain(|(c, a, ..)| !hidden.contains(&(c.clone(), a.clone())));
    all
}

/// Addresses the owner took off their card (Martin 2026-11-21: "you can remove the addresses shown on your card"):
/// (coin, address) pairs kept here; the proof set leaves them out, so the newest set drops them from every card.
const HIDDEN: &[u8] = b"walletproofs_hidden";

fn hidden(node: &Node) -> BTreeSet<(String, String)> {
    let v: Value = node.app.store.read(|r| r.get(arcade_app::META, HIDDEN)).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    v.as_array().into_iter().flatten().filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_str()?.to_string()))).collect()
}

/// `a.card_addresses`: every address of this wallet (each coin here, each imported wallet) with what the card shows:
/// verified (its proof is on the chain), waiting (its proof is on its way), or removed (taken off the card here).
pub fn card_addresses(node: &Node) -> Result<Value, String> {
    let hidden = hidden(node);
    let owner = crate::arcledger::write_chain().ok().and_then(|p| crate::arcledger::sender(node, p).ok().map(|s| (p, s.0)));
    let on_chain: BTreeSet<(String, String)> = owner.as_ref().map(|(p, o)| proven(node, p.chain_no, o).into_iter().map(|(c, a, _)| (c, a)).collect()).unwrap_or_default();
    let chosen = owner.as_ref().map(|(p, o)| pay_choice_of(node, p, o)).unwrap_or_default();
    let all = every_signer(node);
    // Where a payment to the @tag lands on each coin: the chosen address, else the coin's first (its Legacy one).
    let pay_at = |c: &str| chosen.iter().find(|(k, a)| k == c && all.iter().any(|(x, b, ..)| x == c && b == a)).map(|(_, a)| a.clone())
        .or_else(|| all.iter().find(|(x, ..)| x == c).map(|(_, a, ..)| a.clone()));
    let rows: Vec<Value> = all.iter().map(|(c, a, ..)| {
        let key = (c.clone(), a.clone());
        let state = if hidden.contains(&key) { "removed" } else if on_chain.contains(&key) { "verified" } else { "waiting" };
        let kinds = all.iter().filter(|(x, ..)| x == c).count();
        json!({"coin": c, "address": a, "state": state, "pay": kinds > 1 && pay_at(c).as_deref() == Some(a.as_str()), "choice": kinds > 1})
    }).collect();
    Ok(json!({"addresses": rows}))
}

/// `a.card_address {coin, address, show}`: take an address off this wallet's card (show false) or put it back, then
/// publish the new set at once (only the ARCADE key signs a set; removing needs nothing more).
pub fn set_card_address(node: &Node, coin: &str, address: &str, show: bool) -> Result<Value, String> {
    if !every_signer(node).iter().any(|(c, a, ..)| c == coin && a == address) {
        return Err(format!("{address} is not one of this wallet's {coin} addresses"));
    }
    let mut h = hidden(node);
    if show { h.remove(&(coin.to_string(), address.to_string())); } else { h.insert((coin.to_string(), address.to_string())); }
    let v: Vec<Value> = h.iter().map(|(c, a)| json!([c, a])).collect();
    node.app.store.write(|w| w.put(arcade_app::META, HIDDEN, json!(v).to_string().as_bytes())).map_err(|e| e.to_string())?;
    // At once, but never over another scheme's set: a card change is not the owner's "replace" (PR 97 re-review, F5).
    let sent = publish(node, How::Now).unwrap_or_else(|e| json!({"sent": false, "why": e}));
    Ok(json!({"coin": coin, "address": address, "shown": show, "published": sent}))
}

/// Whether the ARCADE chain's next block takes Taproot proofs.
fn taproot_now(node: &Node) -> bool {
    crate::arcledger::write_chain().is_ok_and(|p| aproto::taproot_proofs_known(p.chain_no, crate::arcledger::tip_height(node, p) + 1))
}

/// Every address this wallet could prove, before the owner's removals.
fn every_signer(node: &Node) -> Vec<(String, String, arcade_wallet::SecretKey, bool)> {
    every_signer_with(node, taproot_now(node))
}

/// [`every_signer`]: on each coin the tag slot's Legacy address, then the same slot's other address types the coin
/// offers (Nested and Native SegWit, each from its own m/49' and m/84' key; Taproot's m/86' key only with `taproot`),
/// so coins sent to any of them show under the @tag.
fn every_signer_with(node: &Node, taproot: bool) -> Vec<(String, String, arcade_wallet::SecretKey, bool)> {
    use arcade_wallet::keys::AddrKind;
    let mut out: Vec<(String, String, arcade_wallet::SecretKey, bool)> = Vec::new();
    if !node.app.has_wallet().unwrap_or(false) {
        return out;
    }
    for cp in arcade_chain::params::ALL_CHAINS.iter().copied() {
        if crate::arcsvc::runs(cp) {
            continue;
        }
        let k = node.app.tag_keys(cp.chain_no).ok().and_then(|ks| ks.into_iter().find(|k| k.tag.is_some()));
        let index = k.as_ref().map_or(0, |k| k.index);
        let Some((k, sk)) = node.app.tag_key(cp, index).ok() else { continue };
        out.push((cp.key.to_string(), k.address, sk, true));
        let kinds: Vec<AddrKind> = arcade_wallet::keys::kinds_for(cp).iter().copied()
            .filter(|k| *k != AddrKind::Legacy && (taproot || *k != AddrKind::Taproot)).collect();
        if kinds.is_empty() {
            continue;
        }
        let Ok(keys) = node.app.kind_keys(cp, &kinds, index) else { continue };
        for (kind, sk) in kinds.into_iter().zip(keys) {
            let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
            if let Some(a) = arcade_wallet::keys::kind_address(cp, kind, &pk) {
                out.push((cp.key.to_string(), a, sk, true));
            }
        }
    }
    for e in crate::importsvc::list_raw(node) {
        let Some((sk, p, compressed)) = crate::importsvc::key_for(node, &e) else { continue };
        let Some(addr) = e["address"].as_str() else { continue };
        if arcade_chain::params::by_key(p.key).is_none() || out.iter().any(|(c, a, ..)| c == p.key && a == addr) {
            continue; // an ARCADE key (a publisher's), or an address already here
        }
        out.push((p.key.to_string(), addr.to_string(), sk, compressed));
    }
    out
}

/// The set the chain holds for `owner`: (coin, address) -> the block it was proven in.
pub fn proven(node: &Node, c: u16, owner: &str) -> Vec<(String, String, u64)> {
    let pre = arcade_store::KeyBuf::new().u16(c).bytes(owner.as_bytes()).u8(0).done();
    node.chain.store(c).read(|r| r.scan_prefix(arcade_ledger::engine::A_WALLET, &pre)).unwrap_or_default().into_iter()
        .filter_map(|(k, v)| {
            let rest = k.get(pre.len()..)?;
            let i = rest.iter().position(|b| *b == 0)?;
            let coin = String::from_utf8(rest[..i].to_vec()).ok()?;
            let address = String::from_utf8(rest[i + 1..].to_vec()).ok()?;
            let h = serde_json::from_slice::<Value>(&v).ok()?["h"].as_u64().unwrap_or(0);
            Some((coin, address, h))
        })
        .collect()
}

/// Why nothing is sent for `owner` now, as [`publish`]'s answer (`state`: "held" the chain has this set, "empty",
/// "conflict", "waiting" sent and not in a block yet); None when the set should go out. `want` is the set to publish,
/// `have` the chain's. Notes or clears the owner's conflict.
fn held_back(node: &Node, owner: &str, paths: arcade_app::Paths, want: &BTreeSet<(String, String)>, have: &BTreeSet<(String, String)>, how: How) -> Option<Value> {
    // A standard account never publishes an empty set: with none, a payment to its @tag in another coin would fall back to
    // the same-key rule and land at an address its wallet doesn't show.
    if want.is_empty() && paths == arcade_app::Paths::Standard {
        return Some(json!({"sent": false, "state": "empty", "why": "a standard-path account keeps at least one address on its card", "proofs": 0}));
    }
    if how == How::Look && want == have {
        CONFLICT.lock().unwrap().remove(owner);
        return Some(json!({"sent": false, "state": "held", "why": "the chain already holds these proofs", "proofs": want.len()}));
    }
    // The chain's set names this account's addresses under the other scheme: another arcade with these words uses the
    // other scheme. Replacing it every round would make the two fight (each set spends ARCADE, and @tag payments would
    // flip between the two address sets), so nothing is sent until the owner says replace or switches this account.
    // Only that word does it: taking an address off the card publishes "now", which once replaced the other arcade's
    // set without asking.
    if how != How::Replace {
        if let Some(n) = other_scheme_proofs(node, have) {
            let other = paths.other();
            let why = format!("the chain holds this account's wallet proofs for the {} path scheme ({n} of them): another arcade with these words uses {} paths. Not replaced: replace them from here (a.wallets_publish with replace: true) if {} is right, or switch this account to {} paths (Wallet → Functions → Coins at other paths)",
                other.id(), other.id(), paths.id(), other.id());
            CONFLICT.lock().unwrap().insert(owner.to_string(), why.clone());
            return Some(json!({"sent": false, "state": "conflict", "conflict": true, "why": why, "proofs": want.len()}));
        }
    }
    CONFLICT.lock().unwrap().remove(owner);
    if how == How::Look {
        if let Some((set, at)) = SENT.lock().unwrap().get(owner) {
            if set == want && at.elapsed() < RESEND_AFTER {
                return Some(json!({"sent": false, "state": "waiting", "why": "sent already; waiting for a block", "proofs": want.len()}));
            }
        }
    }
    None
}

/// Publish this wallet's proofs when they differ from what the chain holds (or anyway, see [`How`]). The records'
/// txids, or why nothing was sent (`state` says which reason).
pub fn publish(node: &Node, how: How) -> Result<Value, String> {
    let p = crate::arcledger::write_chain()?;
    let tip = crate::arcledger::tip_height(node, p);
    if !aproto::wallets_known(p.chain_no, tip + 1) {
        let from = known_from(p.net).map_or("never on this network".to_string(), |h| format!("from block {h}"));
        return Ok(json!({"sent": false, "state": "not_known", "why": format!("wallet proofs are known {from}; the chain is at {tip}")}));
    }
    let owner = crate::arcledger::sender(node, p)?.0;
    let want = signers(node);
    let want_set: BTreeSet<(String, String)> = want.iter().map(|(c, a, ..)| (c.clone(), a.clone())).collect();
    // What the chain holds: this arcade's own tables, or a keeper's while ARCADE is borrowed here.
    let remote = crate::arcledger::borrowed_wallet_state(node, &owner)?;
    let have: BTreeSet<(String, String)> = match &remote {
        Some(v) => v["proven"].as_array().into_iter().flatten().filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_str()?.to_string()))).collect(),
        None => proven(node, p.chain_no, &owner).into_iter().map(|(c, a, _)| (c, a)).collect(),
    };
    let paths = node.app.paths().map_err(|e| e.to_string())?;
    if let Some(answer) = held_back(node, &owner, paths, &want_set, &have, how) {
        return Ok(answer);
    }
    // Every record of the set, or none: a set cut short by coins running out would leave the card with some of them.
    let records = want.len().div_ceil(aproto::MAX_WALLETS).max(1) as u64;
    let need = records * (300_000 + arcade_arc::params::DUST);
    let (_, _, sk) = crate::arcledger::sender(node, p)?;
    let script = arcade_wallet::keys::p2pkh_script_for(&arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk));
    let have: u64 = crate::claims::arc_coins(node, p, &script).iter().map(|u| u.value).sum::<u64>()
        + crate::arcsvc::waiting_outputs(&script).iter().map(|o| o.1).sum::<u64>();
    if have < need {
        return Ok(json!({"sent": false, "state": "no_coins", "why": format!("waiting for ARCADE: {records} records need about {} ARCADE, the wallet has {}", need as f64 / 1e8, have as f64 / 1e8), "proofs": want_set.len()}));
    }
    let proofs: Vec<WalletProof> = want
        .iter()
        .map(|(coin, address, sk, compressed)| WalletProof { coin: coin.clone(), address: address.clone(), sig: aproto::sign_wallet_proof(sk, *compressed, &owner, coin, address) })
        .collect();
    let mut txids = Vec::new();
    let mut fees = 0u64;
    let chunks: Vec<&[WalletProof]> = if proofs.is_empty() { vec![&[][..]] } else { proofs.chunks(aproto::MAX_WALLETS).collect() };
    let last = match &remote {
        Some(v) => v["last_set"].as_u64().unwrap_or(0),
        None => node.chain.store(p.chain_no).read(|r| r.get(arcade_ledger::engine::A_WALLET, &arcade_store::KeyBuf::new().u16(p.chain_no).bytes(owner.as_bytes()).u8(1).done()))
            .ok().flatten().and_then(|v| serde_json::from_slice::<Value>(&v).ok()).and_then(|v| v["set"].as_u64()).unwrap_or(0),
    };
    let set = arcade_app::now().max(last + 1);
    for part in chunks {
        let body = aproto::wallets_body(set, part);
        let (txid, fee) = crate::arcledger::send(node, &aproto::payload(aproto::OP_WALLETS, &body))
            .map_err(|e| if txids.is_empty() { e } else { format!("{e} (after {} of the records went out)", txids.len()) })?;
        txids.push(txid);
        fees += fee;
    }
    SENT.lock().unwrap().insert(owner.clone(), (want_set.clone(), Instant::now()));
    // They were paid for with a coin that came here, even when no window was open to see it (claims::start_status).
    crate::claims::note_first_coin(node, &owner);
    let _ = node.app.event("profile", &format!("published proofs of your {} wallet addresses on ARCADE ({} records, fee {})", want_set.len(), txids.len(), fees as f64 / 1e8));
    Ok(json!({"sent": true, "proofs": want_set.len(), "txids": txids, "fee": fees}))
}

/// Keeps the proofs current by itself: once this wallet has a published A:// profile, its proofs follow every change.
/// An account on the standard path scheme publishes them without a profile too, as soon as it can pay for them: a
/// payment to its @tag in another coin goes to its proven address there (crate::hometag::pay_address), never to its
/// ARCADE key's hash on that coin (another key under that scheme).
pub fn run(node: std::sync::Arc<Node>) {
    let _ = std::thread::Builder::new().name("wallet proofs".into()).spawn(move || loop {
        std::thread::sleep(LOOK_EVERY);
        let Ok(p) = crate::arcledger::write_chain() else { continue };
        let Ok((owner, ..)) = crate::arcledger::sender(&node, p) else { continue };
        let has_profile = match crate::arcledger::borrowed_wallet_state(&node, &owner) {
            Ok(Some(v)) => v["has_profile"] == true,
            Ok(None) => {
                let key = arcade_store::KeyBuf::new().u16(p.chain_no).bytes(owner.as_bytes()).done();
                node.chain.store(p.chain_no).read(|r| r.get(arcade_ledger::engine::A_PROFILE, &key)).ok().flatten().is_some()
            }
            Err(_) => false,
        };
        // A scheme that can't be read: nothing is published for a guess.
        if !has_profile && !node.app.paths().is_ok_and(|p| p == arcade_app::Paths::Standard) {
            continue;
        }
        if let Err(e) = publish(&node, How::Look) {
            eprintln!("profile: wallet proofs not sent: {e}");
        }
    });
}

/// The proofs `owner` (an ARCADE address) has on the chain `arc`: this arcade's own tables when it keeps ARCADE, else a
/// keeper's copy (kept a minute: feeds and profiles ask for the same people over and over). (coin, address, height).
/// None when they can't be read here.
pub fn proofs_of(node: &Node, arc: &arcade_chain::params::ChainParams, owner: &str) -> Option<Vec<(String, String, u64)>> {
    if crate::arcsvc::own(arc) || cfg!(test) {
        return Some(proven(node, arc.chain_no, owner));
    }
    type Cache = std::collections::HashMap<String, (Instant, Option<Vec<(String, String, u64)>>)>;
    static ASKED: Mutex<Option<Cache>> = Mutex::new(None);
    if let Some((at, v)) = ASKED.lock().unwrap().get_or_insert_with(Default::default).get(owner) {
        if at.elapsed() < CACHE_FOR {
            return v.clone();
        }
    }
    let got = crate::arcledger::borrowed_wallet_state(node, owner).ok().flatten().map(|v| {
        v["proven"].as_array().into_iter().flatten()
            .filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_str()?.to_string(), x[2].as_u64().unwrap_or(0))))
            .collect::<Vec<_>>()
    });
    let mut g = ASKED.lock().unwrap();
    let m = g.get_or_insert_with(Default::default);
    if m.len() > 10_000 {
        m.clear();
    }
    m.insert(owner.to_string(), (Instant::now(), got.clone()));
    got
}

/// Where an owner chose to be paid on a coin (Legacy unless they chose another of their proven addresses): an app record
/// (A:// op 11) from their ARCADE key, `{coin: address}` for each coin not on its default; the newest counts. The pay
/// rule (crate::hometag::proven_address) takes an address from it only when the owner's proofs name it, so a record
/// can't send anyone's payment anywhere but to an address their own key proved.
pub const PAY_APP: &str = "arcade";
pub const PAY_KIND: &str = "payto";

/// The newest pay-to record's choices in `data` (a JSON object of coin -> address); bad entries are skipped.
fn parse_pay(data: &[u8]) -> Vec<(String, String)> {
    let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(data) else { return vec![] };
    m.into_iter().filter_map(|(c, a)| Some((c, a.as_str()?.to_string()))).filter(|(c, a)| !c.is_empty() && !a.is_empty() && a.len() <= 100).collect()
}

/// `owner`'s pay-to choices on the ARCADE chain `arc` (newest record), read like [`proofs_of`]: this arcade's own
/// tables, else a keeper's copy, kept a minute. Empty when there are none or they can't be read.
pub fn pay_choice_of(node: &Node, arc: &arcade_chain::params::ChainParams, owner: &str) -> Vec<(String, String)> {
    type Cache = std::collections::HashMap<String, (Instant, Vec<(String, String)>)>;
    static ASKED: Mutex<Option<Cache>> = Mutex::new(None);
    let own = crate::arcsvc::own(arc) || cfg!(test);
    if !own {
        if let Some((at, v)) = ASKED.lock().unwrap().get_or_insert_with(Default::default).get(owner) {
            if at.elapsed() < CACHE_FOR {
                return v.clone();
            }
        }
    }
    let mut q = json!({"chain": arc.key, "app": PAY_APP, "kind": PAY_KIND, "author": owner, "limit": 500});
    let mut newest: Option<String> = None;
    for _ in 0..20 {
        let page = if own { crate::arecord::ledger_records(node, arc.chain_no, &q) } else { crate::explorer::handle(node, "explorer.a_records", &q) };
        let Ok(page) = page else { break };
        if let Some(d) = page["records"].as_array().and_then(|r| r.last()).and_then(|r| r["data_hex"].as_str()) {
            newest = Some(d.to_string());
        }
        match page["next"].as_str() {
            Some(n) => q["next"] = json!(n),
            None => break,
        }
    }
    let got = newest.and_then(|h| hex::decode(h).ok()).map(|d| parse_pay(&d)).unwrap_or_default();
    if !own {
        let mut g = ASKED.lock().unwrap();
        let m = g.get_or_insert_with(Default::default);
        if m.len() > 10_000 {
            m.clear();
        }
        m.insert(owner.to_string(), (Instant::now(), got.clone()));
    }
    got
}

/// `a.pay_to {coin, address}`: be paid at `address` on `coin` (one of this wallet's addresses there; its Legacy one is
/// the default, and choosing it drops the coin from the record). Sends the new record from the ARCADE key; payments
/// follow once it is in a block and the address's proof is too.
pub fn set_pay_to(node: &Node, coin: &str, address: &str) -> Result<Value, String> {
    let mine: Vec<(String, String)> = every_signer(node).into_iter().map(|(c, a, ..)| (c, a)).collect();
    if !mine.iter().any(|(c, a)| c == coin && a == address) {
        return Err(format!("{address} is not one of this wallet's {coin} addresses that can be proven"));
    }
    let p = crate::arcledger::write_chain()?;
    let owner = crate::arcledger::sender(node, p)?.0;
    let legacy = mine.iter().find(|(c, _)| c == coin).map(|(_, a)| a.clone());
    let mut now: BTreeMap<String, String> = pay_choice_of(node, p, &owner).into_iter().collect();
    let before = now.get(coin).cloned();
    if legacy.as_deref() == Some(address) {
        now.remove(coin);
    } else {
        now.insert(coin.to_string(), address.to_string());
    }
    if now.get(coin) == before.as_ref() {
        return Ok(json!({"coin": coin, "address": address, "sent": false, "why": "already where you're paid"}));
    }
    let data = serde_json::to_vec(&now).map_err(|e| e.to_string())?;
    let sent = crate::arecord::record(node, &json!({"app": PAY_APP, "kind": PAY_KIND, "data_hex": hex::encode(&data)}))?;
    let _ = node.app.event("profile", &format!("you're now paid at {address} on {coin}"));
    Ok(json!({"coin": coin, "address": address, "sent": true, "txid": sent["txid"], "fee": sent["fee"]}))
}

/// How long proofs read from a keeper, and the index of who proved what, are kept before being read again.
const CACHE_FOR: Duration = Duration::from_secs(60);

/// The ARCADE address (owner) that has proven it holds `address` on `coin`: the person behind another chain's address.
/// The newest proof's owner when several claim it (each proof is signed by the address's key, so they're one person's).
pub fn owner_of_proven(node: &Node, c: u16, coin: &str, address: &str) -> Option<String> {
    let key = (coin.to_string(), address.to_string());
    if cfg!(test) {
        return proven_index(node, c).remove(&key).map(|(_, o)| o);
    }
    type Index = std::collections::HashMap<(String, String), (u64, String)>;
    static INDEX: Mutex<Option<(u16, Instant, std::sync::Arc<Index>)>> = Mutex::new(None);
    let idx = {
        let g = INDEX.lock().unwrap();
        g.as_ref().filter(|(ic, at, _)| *ic == c && at.elapsed() < CACHE_FOR).map(|(_, _, i)| i.clone())
    };
    let idx = idx.unwrap_or_else(|| {
        let i = std::sync::Arc::new(proven_index(node, c));
        *INDEX.lock().unwrap() = Some((c, Instant::now(), i.clone()));
        i
    });
    idx.get(&key).map(|(_, o)| o.clone())
}

/// Every proof on chain `c`: (coin, address) -> (height, owner), the newest proof's owner where several claim one.
fn proven_index(node: &Node, c: u16) -> std::collections::HashMap<(String, String), (u64, String)> {
    let pre = arcade_store::KeyBuf::new().u16(c).done();
    let mut out: std::collections::HashMap<(String, String), (u64, String)> = std::collections::HashMap::new();
    for (k, v) in node.chain.store(c).read(|r| r.scan_prefix(arcade_ledger::engine::A_WALLET, &pre)).unwrap_or_default() {
        let rest = &k[pre.len()..];
        // owner | 00 | coin | 00 | address
        let Some(i) = rest.iter().position(|b| *b == 0) else { continue };
        let tail = &rest[i + 1..];
        let Some(j) = tail.iter().position(|b| *b == 0) else { continue };
        let (Ok(owner), Ok(coin), Ok(address)) = (String::from_utf8(rest[..i].to_vec()), String::from_utf8(tail[..j].to_vec()), String::from_utf8(tail[j + 1..].to_vec())) else { continue };
        let h = serde_json::from_slice::<Value>(&v).ok().and_then(|v| v["h"].as_u64()).unwrap_or(0);
        let e = out.entry((coin, address)).or_insert((h, owner.clone()));
        if h >= e.0 {
            *e = (h, owner);
        }
    }
    out
}

/// `a.wallets {tag | address}`: the addresses the chain holds proofs of for someone (this wallet's when neither),
/// and for this wallet also what would be proven now.
pub fn a_wallets(node: &Node, req: &Value) -> Result<Value, String> {
    let p = crate::arcledger::write_chain()?;
    let mine = crate::arcledger::sender(node, p).map(|s| s.0).ok();
    let mut v = if crate::arcledger::chain().is_ok() {
        let a = crate::arcledger::who(node, req)?;
        json!({"address": a, "wallets": cards(node, p.chain_no, &a), "known_from": known_from(p.net)})
    } else {
        // Borrowed: the keeper's copy of the proofs, for the address asked about (this wallet's when none is named).
        let a = match (req["address"].as_str().filter(|s| !s.is_empty()), req["tag"].as_str().filter(|s| !s.is_empty())) {
            (Some(a), _) => a.to_string(),
            (None, Some(t)) => crate::hometag::owner_on(node, p, t).map(|(a, _)| a).ok_or_else(|| format!("@{} isn't claimed on the ARCADE chain", t.trim_start_matches('@')))?,
            _ => mine.clone().ok_or("this wallet has no ARCADE key yet")?,
        };
        let st = crate::arcledger::borrowed_wallet_state(node, &a)?.ok_or("the ARCADE chain isn't usable here")?;
        let wallets: Vec<Value> = st["proven"].as_array().into_iter().flatten()
            .map(|x| json!({"coin": x[0], "address": x[1], "height": x[2], "verified": true})).collect();
        json!({"address": a, "wallets": wallets, "known_from": st["known_from"]})
    };
    let a = v["address"].as_str().unwrap_or("").to_string();
    if mine.as_deref() == Some(a.as_str()) {
        v["here"] = json!(signers(node).into_iter().map(|(c, a, ..)| json!({"coin": c, "address": a})).collect::<Vec<_>>());
    }
    Ok(v)
}

/// The proven addresses on a card: [{coin, address, height, verified}].
pub fn cards(node: &Node, c: u16, owner: &str) -> Vec<Value> {
    proven(node, c, owner).into_iter().map(|(coin, address, h)| json!({"coin": coin, "address": address, "height": h, "verified": true})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_app::Paths;
    use arcade_chain::params::{DOGECOIN_MAIN, LITECOIN_MAIN};

    const ABOUT: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn set(v: &[(&str, &str)]) -> BTreeSet<(String, String)> {
        v.iter().map(|(c, a)| (c.to_string(), a.to_string())).collect()
    }

    /// Two arcades with the same words on different path schemes: the first published its set; the second finds it on
    /// the chain and does not replace it, by itself or when its owner takes an address off the card (that once
    /// published with "force" and replaced the other arcade's set without asking). Only the owner's "replace" does.
    #[test]
    fn the_other_schemes_proofs_are_replaced_only_when_the_owner_says_replace() {
        // The first arcade, on shared paths: its Litecoin and Dogecoin addresses are what the chain holds.
        let first = crate::sitesvc::tests::setup();
        first.node.app.create_wallet_with(Some(ABOUT), Paths::Shared).unwrap();
        let (l1, d) = (first.node.app.tag_key(&LITECOIN_MAIN, 0).unwrap().0.address, first.node.app.tag_key(&DOGECOIN_MAIN, 0).unwrap().0.address);
        let have = set(&[("ltc", &l1), ("doge", &d)]);
        // The second, the same words on standard paths: another Litecoin address, the same Dogecoin one.
        let second = crate::sitesvc::tests::setup();
        let node = &second.node;
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let l2 = node.app.tag_key(&LITECOIN_MAIN, 0).unwrap().0.address;
        assert_ne!(l1, l2);
        let want = set(&[("ltc", &l2), ("doge", &d)]);
        let owner = "aOwnerOfTheConflictTest";
        assert_eq!(other_scheme_proofs(node, &have), Some(1), "the chain's Litecoin proof is this account's on the other scheme");
        // By itself: not sent, and the conflict is noted for this owner.
        let v = held_back(node, owner, Paths::Standard, &want, &have, How::Look).expect("held back");
        assert_eq!((v["sent"].as_bool(), v["state"].as_str(), v["conflict"].as_bool()), (Some(false), Some("conflict"), Some(true)), "{v}");
        assert!(conflict_of(owner).is_some_and(|w| w.contains("shared path scheme") && w.contains("replace: true")));
        // The owner hides the Dogecoin address on their card (set_card_address publishes with How::Now): still not sent.
        let hidden = set(&[("ltc", &l2)]);
        let v = held_back(node, owner, Paths::Standard, &hidden, &have, How::Now).expect("a card change is not a replace");
        assert_eq!(v["state"], "conflict", "{v}");
        // Only "replace" lets the set go out, and the conflict is over.
        assert_eq!(held_back(node, owner, Paths::Standard, &want, &have, How::Replace), None);
        assert_eq!(conflict_of(owner), None);
        // The first arcade sees no conflict in its own set, and "now" sends when the owner changed their card.
        assert_eq!(other_scheme_proofs(&first.node, &have), None);
        assert_eq!(held_back(&first.node, owner, Paths::Shared, &set(&[("ltc", &l1)]), &have, How::Now), None);
    }

    /// Each coin's other address types go in the set beside Legacy (SegWit always, Taproot only once the chain takes it),
    /// each signed by its own key so the ledger's check passes, and a payment to the @tag still goes to Legacy.
    #[test]
    fn segwit_and_taproot_addresses_are_proven_by_their_own_keys() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let owner = "aRiSc8VhEManoNumdVhVyyg4LFAqaCKQya";
        let on = |all: &[(String, String, arcade_wallet::SecretKey, bool)], coin: &str| all.iter().filter(|(c, ..)| c == coin).map(|(_, a, ..)| a.clone()).collect::<Vec<_>>();
        let plain = every_signer_with(node, false);
        let ltc = on(&plain, "ltc");
        assert_eq!(ltc.len(), 3, "{ltc:?}");
        assert!(ltc[0].starts_with('L') && ltc[1].starts_with('M') && ltc[2].starts_with("ltc1q"), "{ltc:?}");
        assert_eq!(on(&plain, "doge").len(), 1, "Dogecoin has Legacy alone");
        for (coin, a, sk, c) in &plain {
            let w = WalletProof { coin: coin.clone(), address: a.clone(), sig: aproto::sign_wallet_proof(sk, *c, owner, coin, a) };
            assert!(aproto::wallet_proof_ok(owner, &w), "{coin} {a}");
        }
        let tr = every_signer_with(node, true);
        let ltc_tr = on(&tr, "ltc");
        assert_eq!(ltc_tr.len(), 4, "{ltc_tr:?}");
        assert!(ltc_tr[3].starts_with("ltc1p"), "{ltc_tr:?}");
        // The wallet's own Taproot address (wallet.keys shows the same one).
        let k = node.app.kind_keys(&LITECOIN_MAIN, &[arcade_wallet::keys::AddrKind::Taproot], 0).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &k[0]);
        assert_eq!(arcade_wallet::keys::kind_address(&LITECOIN_MAIN, arcade_wallet::keys::AddrKind::Taproot, &pk).as_deref(), Some(ltc_tr[3].as_str()));
        let (coin, a, sk, c) = tr.iter().find(|(c, a, ..)| c == "ltc" && a.starts_with("ltc1p")).unwrap();
        let w = WalletProof { coin: coin.clone(), address: a.clone(), sig: aproto::sign_wallet_proof(sk, *c, owner, coin, a) };
        assert!(!aproto::wallet_proof_ok(owner, &w), "not before the chain takes Taproot proofs");
        assert!(aproto::wallet_proof_ok_at(owner, &w, true));
    }

    /// The owner's pay-to choice is their newest record's; bad entries are skipped; another author's record counts not.
    #[test]
    fn the_newest_pay_to_record_counts() {
        use arcade_ledger::engine::{A_APP, A_APP_BY};
        let t = crate::sitesvc::tests::setup();
        let c = t.p.chain_no;
        let _ = t.node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::engine::LedgerIndexer));
        let row = |who: &str, h: u32, data: &str| {
            let ak = aproto::app_key(PAY_APP, PAY_KIND);
            let v = json!({"a": who, "d": hex::encode(data), "txid": format!("{:064x}", h)});
            t.node.chain.store(c).write(|w| {
                w.put(A_APP, &arcade_store::KeyBuf::new().u16(c).bytes(&ak).u32(h).u32(0).done(), v.to_string().as_bytes())?;
                w.put(A_APP_BY, &arcade_store::KeyBuf::new().u16(c).bytes(&ak).bytes(who.as_bytes()).u8(0).u32(h).u32(0).done(), v.to_string().as_bytes())
            }).unwrap();
        };
        assert!(pay_choice_of(&t.node, t.p, "aOwner").is_empty(), "none: Legacy everywhere");
        row("aOwner", 10, r#"{"ltc":"ltc1qold"}"#);
        row("aOwner", 12, r#"{"ltc":"ltc1qnew","dgb":7,"":"x"}"#);
        row("aSomeoneElse", 20, r#"{"ltc":"ltc1qtheirs"}"#);
        assert_eq!(pay_choice_of(&t.node, t.p, "aOwner"), vec![("ltc".to_string(), "ltc1qnew".to_string())]);
        assert!(parse_pay(b"not json").is_empty() && parse_pay(b"[1,2]").is_empty());
    }

    /// What is noted about one account's proofs (a conflict, a set sent and waiting) is that account's: another
    /// account on the same arcade doesn't see it (they were one note for the whole process).
    #[test]
    fn a_conflict_and_a_sent_set_belong_to_their_owner() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet_with(Some(ABOUT), Paths::Standard).unwrap();
        let shared = arcade_wallet::keys::tag_key(&arcade_wallet::keys::seed_from_phrase(ABOUT).unwrap()[..], arcade_wallet::keys::coin_type(&LITECOIN_MAIN, Paths::Shared), 0).unwrap();
        let have = set(&[("ltc", &arcade_wallet::keys::p2pkh_address(&shared.public(), LITECOIN_MAIN.p2pkh_version))]);
        let want = set(&[("ltc", &node.app.tag_key(&LITECOIN_MAIN, 0).unwrap().0.address)]);
        let (one, two) = ("aOwnerOneOfTheOwnersTest", "aOwnerTwoOfTheOwnersTest");
        assert!(held_back(node, one, Paths::Standard, &want, &have, How::Look).is_some());
        assert!(conflict_of(one).is_some());
        assert_eq!(conflict_of(two), None, "the other account has no conflict");
        // A set sent for one owner waits for a block for that owner only.
        SENT.lock().unwrap().insert(one.to_string(), (want.clone(), Instant::now()));
        let none = BTreeSet::new();
        // (owner one's conflict is with `have`; against an empty chain set there is none, and its sent set waits.)
        assert_eq!(held_back(node, one, Paths::Standard, &want, &none, How::Look).unwrap()["state"], "waiting");
        assert_eq!(held_back(node, two, Paths::Standard, &want, &none, How::Look), None, "nothing was sent for the other owner");
        assert_eq!(held_back(node, one, Paths::Standard, &want, &none, How::Now), None, "the owner's own word sends again");
    }

    /// The claim rule: proofs in a block; else what sending them answered; a failed read is said, never "not there".
    #[test]
    fn what_a_claim_waits_for() {
        let never = || -> Result<Value, String> { panic!("nothing is sent when the proofs are in a block or can't be read") };
        assert_eq!(claim_state(Ok(true), never), ForClaim::Confirmed);
        assert_eq!(claim_state(Err("no keeper answered".into()), never), ForClaim::Unreadable("no keeper answered".into()));
        assert_eq!(claim_state(Ok(false), || Ok(json!({"sent": false, "state": "no_coins", "why": "waiting for ARCADE"}))), ForClaim::NoCoins("waiting for ARCADE".into()));
        assert_eq!(claim_state(Ok(false), || Ok(json!({"sent": true}))), ForClaim::Waiting);
        assert_eq!(claim_state(Ok(false), || Ok(json!({"sent": false, "state": "waiting", "why": "sent already"}))), ForClaim::Waiting);
        assert_eq!(claim_state(Ok(false), || Ok(json!({"sent": false, "state": "conflict", "why": "other scheme"}))), ForClaim::Conflict("other scheme".into()));
        assert_eq!(claim_state(Ok(false), || Ok(json!({"sent": false, "state": "not_known", "why": "known from block 2000"}))), ForClaim::Unreadable("known from block 2000".into()));
        assert_eq!(claim_state(Ok(false), || Ok(json!({"sent": false, "state": "empty", "why": "keeps at least one address"}))), ForClaim::Unreadable("keeps at least one address".into()));
        assert!(matches!(claim_state(Ok(false), || Err("send failed".into())), ForClaim::Unreadable(w) if w.contains("send failed")));
    }
}
