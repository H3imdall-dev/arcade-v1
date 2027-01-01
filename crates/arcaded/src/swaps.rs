//! Swaps of any leg for any leg, across chains or on one, by hash-and-time locks (docs/MARKET.md steps 5 and 7),
//! V1.0 with V1.0. A leg is {chain, kind, asset, amount}:
//!
//!   coin     a chain's own coin, in satoshis           P2SH lock (htlc.rs), the amount plus the claim's fee
//!   dd       DigiDollars on dgb / dgbtest, in cents    Taproot script-only lock and a DGB reserve (ddlock.rs)
//!   token20  a DRC-20 / PRC-20 tick, whole tokens      note 1 on the locker, moved to the lock with note 2's
//!                                                      commit, note 2 revealed onto the lock (token20_swap.py)
//!   token    an arcade ledger property, in units       a ledger send to the lock's P2SH address; the claim
//!                                                      spends the lock's coin with a send to the claimer
//!   ord      one inscription (asset = its id)          its coin moved whole to the lock, a reserve beside it
//!
//! The taker makes the secret and locks its leg first, for longer; the maker's arcade checks that lock on its own
//! copy of the chain and locks its leg; the taker's arcade checks the maker's lock the same way and claims it, which
//! puts the secret on that chain; the maker's arcade reads it there and claims the taker's lock. Each refunds after
//! its own time. Nothing is anybody else's to sign, and a secret is believed only when its SHA-256 is the hash.
//!
//! A swap's steps (swap.list, and "step" in the sstatus answer). Taker: locking, telling, waiting, claiming, then
//! claimed. Maker: locking, locked, claiming, then claimed. claiming: the claim is sent and watched until a block
//! holds it (the sstatus answer calls it claimed, as arcades before this step did). Either side after its lock's time: refunding (the refund is sent, the lock
//! is still watched), then refunded once a block holds the refund. A maker at "refunding" whose lock is claimed
//! after all reads the secret off that claim and claims the taker's lock: claimed. failed: nothing more is done.
//!
//! ARCADE_SWAP_TEST_SECS (tests only): the maker's lock time in seconds (the taker's twice that), so refunds can be
//! tried without waiting hours.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, OutPoint, Tx};
use arcade_wallet::ddlock::{self, Lock};
use arcade_wallet::htlc::{self, Htlc};
use arcade_wallet::secp256k1::{PublicKey, XOnlyPublicKey, SECP256K1};
use arcade_wallet::tx::{TxOutSpec, Utxo};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The most a maker fee may be: 5% (the website's Marketplace tab allows 0-5%).
const MAX_FEE_BPS: u64 = 500;
/// A note's coin and an inscription lock's reserve (token20_send.POSTAGE, htlc.DOGINAL_RESERVE).
pub(crate) const POSTAGE: u64 = 100_000;
const RESERVE: u64 = htlc::SPEND_FEE + htlc::DUST;
/// What each inscribing step leaves the network (soft-dust outputs pay their own 0.01).
pub(crate) const STEP_FEE: u64 = 3_000_000;
/// A ledger token lock's coin: the claim's fee and the receiver's output.
const LEDGER_COIN: u64 = htlc::SPEND_FEE + 2 * htlc::DUST;
pub(crate) const CTYPE: &str = "text/plain;charset=utf-8";
const KINDS: &[&str] = &["coin", "dd", "token20", "token", "ord"];
/// How long an order is held for the taker who asked for its terms, to lock its side and say so. Asking again does
/// not hold it longer, and a taker whose hold ran out waits as long again before that arcade may hold the order again
/// (others get their turn).
const HOLD_SECS: u32 = 30 * 60;
/// After a taker lets go of its hold (its own lock step failed before anything was sent: "sletgo"), how long before
/// its arcade may hold that order again. Others may hold it at once; the wait keeps a hold-and-let-go loop from
/// keeping an order from everybody else (a let-go hold isn't the 30 minutes a hold that ran out waits).
const LETGO_SECS: u32 = 2 * 60;
/// Open orders here one asking arcade may hold at once, with every taker it carries (a website's visitors).
const HOLDS_PER_PEER: usize = 3;

/// The longest lock a maker's quote may ask a taker for (`maker_secs`): an honest maker sends [`maker_secs`] (4 h).
/// The taker's own lock runs `taker_factor` times that, its refund closed until then, so a quote asking for years
/// would freeze the taker's coins for years (2026-12-03 review, wallet-4).
const MAKER_SECS_MAX: u64 = 24 * 3600;

fn maker_secs() -> u32 {
    std::env::var("ARCADE_SWAP_TEST_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(4 * 3600)
}
fn now() -> u32 {
    arcade_app::now() as u32
}
fn key(kind: &str, id: &str) -> Vec<u8> {
    format!("{kind}:{id}").into_bytes()
}
fn get(node: &Node, kind: &str, id: &str) -> Option<Value> {
    node.app.store.read(|r| r.get(arcade_app::META, &key(kind, id))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
}
fn put(node: &Node, kind: &str, v: &Value) {
    let _ = node.app.store.write(|w| w.put(arcade_app::META, &key(kind, v["id"].as_str().unwrap_or("")), v.to_string().as_bytes()));
}
fn list(node: &Node, kind: &str) -> Vec<Value> {
    node.app.store.read(|r| r.scan_prefix(arcade_app::META, format!("{kind}:").as_bytes())).unwrap_or_default().into_iter().filter_map(|(_, v)| serde_json::from_slice(&v).ok()).collect()
}
fn chain(node: &Node, k: &str) -> Result<&'static ChainParams, String> {
    let p = crate::chains::find(k).ok_or_else(|| format!("unknown chain {k}"))?;
    // Installed, or borrowed (borrowed = installed, batch 7: locks are read from a lender, checked against the headers
    // followed here; claims and refunds are built and signed here and sent through the lenders).
    if !crate::chains::kept(node, p) && !crate::borrow::is_borrowed(p.key) {
        return Err(format!("{} is neither installed nor borrowed here: a swap's legs are read on a copy of the chain this arcade keeps or borrows", p.name));
    }
    Ok(p)
}

/// A chain this arcade reads through its lenders (borrowed, and not its own running ARCADE chain).
fn lent(p: &ChainParams) -> bool {
    crate::borrow::is_borrowed(p.key) && !crate::arcsvc::runs(p)
}
pub(crate) fn wallet_key(node: &Node, p: &ChainParams) -> Result<(arcade_wallet::SecretKey, PublicKey), String> {
    let sk = node.app.tag_key(p, 0).map_err(|e| e.to_string())?.1;
    Ok((sk, PublicKey::from_secret_key(SECP256K1, &sk)))
}

/// What a step says when the account a swap or order belongs to is not on this arcade now. Nothing is given up: the
/// swap waits, and its claim or refund goes on once the account is added back.
pub(crate) fn account_gone(id: &str) -> String {
    let who = if id.is_empty() { "this arcade's own wallet".to_string() } else { format!("account {id}") };
    format!("{who}, which this belongs to, is not on this arcade now (signed out?): nothing is signed until it is added back with its words; then its claim or refund goes on")
}

/// The key (tag slot 0, as the wallet's) of account `id` on `p` ("" = this arcade's own wallet), whichever account is
/// active now: a swap or order signs with the keys of the account that placed or took it, never the one switched to
/// since (its locks name that account's key, and its coins are that account's).
pub(crate) fn account_key(node: &Node, p: &ChainParams, id: &str) -> Result<(arcade_wallet::SecretKey, PublicKey), String> {
    match node.app.account_tag_key(id, p, 0) {
        Ok(sk) => Ok((sk, PublicKey::from_secret_key(SECP256K1, &sk))),
        Err(arcade_app::AppError::NoWallet) => Err(account_gone(id)),
        Err(e) => Err(e.to_string()),
    }
}

/// The account an order belongs to: the one active when it was placed (`account`). An order placed before orders
/// named their account belongs to the one active now, as it did then.
pub(crate) fn order_account(node: &Node, o: &Value) -> String {
    o["account"].as_str().map(String::from).unwrap_or_else(|| node.app.active_account())
}

/// The key one side of a swap uses on `p`: an order's own key there (an order placed for somebody else with a key of
/// its own, the website's delegated orders: Martin 2026-11-12, maker side first), else the key of `account` (the
/// account that placed the order or took it).
fn key_of(node: &Node, p: &ChainParams, o: Option<&Value>, account: &str) -> Result<(arcade_wallet::SecretKey, PublicKey), String> {
    if let Some(h) = o.and_then(|o| o["own"]["keys"][p.key].as_str()) {
        let b = hex::decode(h).map_err(|_| "an order's key is 32 bytes of hex")?;
        let sk = arcade_wallet::SecretKey::from_slice(&b).map_err(|_| "an order's key is not a key")?;
        return Ok((sk, PublicKey::from_secret_key(SECP256K1, &sk)));
    }
    account_key(node, p, account)
}

/// The key this side of swap `s` signs with on `p`: [`key_of`] for the account the swap belongs to (`s.account`),
/// whichever account is active now, and only when it is the key the swap's locks name for this side. A swap from
/// before swaps named their account belongs to the account here whose key its locks name (found once, then kept).
fn signer(node: &Node, p: &ChainParams, s: &mut Value, o: Option<&Value>) -> Result<(arcade_wallet::SecretKey, PublicKey), String> {
    let mine = if s["role"] == "taker" { "taker_keys" } else { "maker_keys" };
    let want = s[mine][p.key].as_str().unwrap_or("").to_string();
    let named = |k: &(arcade_wallet::SecretKey, PublicKey)| hex::encode(k.1.serialize()) == want;
    if let Some(a) = s["account"].as_str() {
        let k = key_of(node, p, o, a)?;
        if !named(&k) {
            return Err(format!("this side's key on {} is not the one the swap's locks name: nothing signed", p.name));
        }
        return Ok(k);
    }
    let found = std::iter::once(String::new()).chain(crate::accountsvc::ids(node)).find_map(|a| key_of(node, p, o, &a).ok().filter(|k| named(k)).map(|k| (a, k)));
    let (a, k) = found.ok_or("the account that started this swap is not on this arcade now (signed out?): nothing is signed until it is added back with its words; then its claim or refund goes on")?;
    s["account"] = json!(a);
    Ok(k)
}

/// Where an order's coins and tokens come out on `p`: its payout address there (the person it was placed for), else
/// `own` (this wallet).
fn payout(p: &ChainParams, o: Option<&Value>, own: Vec<u8>) -> Vec<u8> {
    o.and_then(|o| o["own"]["payout"][p.key].as_str()).and_then(|a| arcade_ledger::address::script_for_address(p, a)).unwrap_or(own)
}

/// The maker's operator fee on `p` for `amount` (the order's `maker_fee {bps, to: {chain: address}}`): Martin
/// 2026-11-12, "the maker fee can be in the maker token": a share of what the maker gives, paid with its lock (for an
/// inscription given, of the coins it gets, at its claim). None when there is none, or under the dust line.
fn maker_fee(p: &ChainParams, o: Option<&Value>, amount: u64, dust: u64) -> Option<(u64, Vec<u8>)> {
    let f = &o?["maker_fee"];
    let bps = f["bps"].as_u64().filter(|b| *b > 0 && *b <= MAX_FEE_BPS)?;
    let to = arcade_ledger::address::script_for_address(p, f["to"][p.key].as_str()?)?;
    let fee = (amount as u128 * bps as u128 / 10_000) as u64;
    (fee >= dust).then_some((fee, to))
}

/// The maker fee in a token's own units (an arcade-ledger token: no dust line), to the operator's address on `p`.
fn token_fee(o: Option<&Value>, amount: u64, p: &ChainParams) -> Option<(u64, Vec<u8>)> {
    let f = &o?["maker_fee"];
    let bps = f["bps"].as_u64().filter(|b| *b > 0 && *b <= MAX_FEE_BPS)?;
    let to = arcade_ledger::address::script_for_address(p, f["to"][p.key].as_str()?)?;
    let fee = (amount as u128 * bps as u128 / 10_000) as u64;
    (fee > 0).then_some((fee, to))
}

/// A maker fee in whole units, rounded up (Martin 2026-11-12: "DD cannot be fractionalized", fees on it "Whole
/// dollars, rounded up"; DRC-20 / PRC-20 legs are whole tokens too): ceil(whole * bps / 10000), at least 1 when there is
/// a fee at all. `whole` is the leg in its whole units. The operator's address on `p` with it.
fn whole_fee(o: Option<&Value>, whole: u128, p: &ChainParams) -> Option<(u128, String)> {
    let f = &o?["maker_fee"];
    let bps = f["bps"].as_u64().filter(|b| *b > 0 && *b <= MAX_FEE_BPS)? as u128;
    // Checked by the send that pays it (a DigiDollar address is not a coin address).
    let to = f["to"][p.key].as_str()?.to_string();
    (whole > 0).then(|| ((whole * bps).div_ceil(10_000).max(1), to))
}

/// An order as anybody else sees it: never its own keys or payout addresses, and each leg's chain by
/// its key ([`canon_legs`]).
pub fn public_order(o: &Value) -> Value {
    let mut o = o.clone();
    if let Some(m) = o.as_object_mut() {
        m.remove("own");
        m.remove("account");
    }
    canon_legs(&mut o);
    o
}

/// A leg's chain by its key ("peptest"), not its mesh name ("test"): chains::find takes both, but pages
/// and apps name a chain by its key (an order placed with "test" showed in the Market app as "undefined").
pub fn canon_leg(leg: &mut Value) {
    if let Some(p) = leg["chain"].as_str().and_then(crate::chains::find) {
        leg["chain"] = json!(p.key);
    }
}

/// [`canon_leg`] on an order's give and get.
pub fn canon_legs(o: &mut Value) {
    canon_leg(&mut o["give"]);
    canon_leg(&mut o["get"]);
}

pub(crate) fn p2pkh_of(pk: &PublicKey) -> Vec<u8> {
    arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&pk.serialize()))
}
pub(crate) fn depth(node: &Node, p: &ChainParams, txid: &Hash256) -> u32 {
    // Borrowed (not installed, or catching up): from the block a lender names, checked against our headers.
    if lent(p) {
        return crate::borrow::depth(node, p, txid);
    }
    let Ok(Some((b, _))) = node.chain.tx_location(p, txid) else { return 0 };
    let Some((_, h, _)) = node.chain.block_at(p, b).ok().flatten() else { return 0 };
    node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height).unwrap_or(0).saturating_sub(h) + 1
}
/// [`depth`] as it counts for money: where a block's height proves little (DigiByte, Kotia, Wojakcoin: headers
/// whose work isn't checked here, or whose bits aren't tied to the chain's difficulty), only the checked work above
/// the transaction counts (arcade_chaindb::proven); so too, in usual blocks, on the chains of confirms_by_usual_work.
/// The other side's lock is read with this; this side's own steps use the plain depth.
pub(crate) fn money_depth(node: &Node, p: &ChainParams, txid: &Hash256) -> u32 {
    // Borrowed: in a block of the chain followed here, counted as that chain's colour and checked work allow
    // (crate::borrow::money_depth). Not a staked chain: a staked block's stake can't be checked without the chain in
    // full (confirmable_on).
    if lent(p) {
        return if p.staked_from().is_some() { 0 } else { crate::borrow::money_depth(node, p, txid) };
    }
    let Ok(Some((b, _))) = node.chain.tx_location(p, txid) else { return 0 };
    let Some((_, h, _)) = node.chain.block_at(p, b).ok().flatten() else { return 0 };
    node.chain.money_depth(p).map(|m| m.at(h)).unwrap_or(0)
}

/// Whether a block that counts for money holds `txid`: what a refund needs before the swap says "refunded".
fn held(node: &Node, p: &ChainParams, txid: &Hash256) -> bool {
    money_depth(node, p, txid) >= p.lock_confirms()
}
/// A leg on a chain where nothing can confirm a lock (no checked work at its tip; a staked chain not installed in full
/// here, or whose stake checks are not on yet) is refused before anything is locked: the other side's lock there could
/// never be seen as confirmed.
fn confirmable(node: &Node, leg: &Value) -> Result<(), String> {
    match crate::chains::find(leg["chain"].as_str().unwrap_or("")) {
        Some(p) => {
            read_here(p, leg["kind"].as_str().unwrap_or(""), lent(p))?;
            confirmable_on(node, p)?;
            match behind(node, p) {
                Some(why) => Err(format!("{why}: a swap there would be watched too late, so none starts until it has caught up. Nothing was locked")),
                None => Ok(()),
            }
        }
        None => Ok(()),
    }
}
/// A token or inscription leg needs its chain installed here (docs/MARKET.md): on a borrowed one, that a lock holds the
/// tokens or the inscription would rest on what another arcade says of its index, which nothing in the lock's own
/// transaction shows. Asked where a swap starts; one already locked still claims and refunds.
fn read_here(p: &ChainParams, kind: &str, lent: bool) -> Result<(), String> {
    if lent && matches!(kind, "token" | "token20") {
        return Err(format!("{} is borrowed here: a token swap needs it installed, so this arcade reads the tokens in a lock itself. Nothing was locked", p.name));
    }
    if lent && kind == "ord" {
        return Err(format!("{} is borrowed here: swapping an inscription needs it installed (Chains & Coins), so this arcade sees for itself which coin holds the inscription. Nothing was locked", p.name));
    }
    Ok(())
}
fn confirmable_on(node: &Node, p: &ChainParams) -> Result<(), String> {
    // A chain only one arcade lends: this person decides first whether that arcade may vouch alone (borrow::trust_alone).
    if lent(p) {
        if let Some(one) = crate::borrow::only_holder(node, p) {
            return Err(format!("{} Or trust that arcade for {}, and try again.", one["note"].as_str().unwrap_or(""), p.name));
        }
    }
    // A staked chain: each block's stake is checked here as it connects (arcade_chaindb::stake), which needs the chain
    // in full (its coins and stake modifiers); a borrower can't check one.
    if let Some(from) = p.staked_from() {
        if !crate::staker::full_here(node, p) {
            return Err(format!("{} swaps need {} installed in full here", p.name, p.name));
        }
        let st = node.chain.stake_status(p).map_err(|e| e.to_string())?;
        if st.tip >= from && !st.on {
            let why = st.why.unwrap_or_default();
            return Err(format!("{} can't be a swap leg here yet: this arcade is still checking its staked blocks ({why})", p.name));
        }
    }
    if lent(p) {
        return crate::borrow::confirms(node, p);
    }
    let Ok(m) = node.chain.money_depth(p) else { return Ok(()) };
    if p.confirms_by_proven_work() && m.tip() > 0 && !m.confirms() {
        let why = if p.staked_from().is_some_and(|f| m.tip() >= f) { " (its newest block's stake isn't checked here)" } else { "" };
        return Err(format!("{}'s blocks here carry no work this arcade can check{why}: a lock on it can't be confirmed, so it can't be a swap leg", p.name));
    }
    // Its difficulty fell so far that the last 25 blocks together aren't one of what they were: a lock there would wait too
    // long to count, so none is made.
    if p.confirms_by_usual_work() && m.tip() > 0 && m.at(m.tip().saturating_sub(24)) == 0 {
        return Err(format!("{}'s newest blocks are far easier than its blocks were a while ago: a lock on it can't be confirmed for now, so it can't be a swap leg. Try again later", p.name));
    }
    Ok(())
}
/// How long after its newest block a chain's copy still counts as up to date for a swap (or 30 of its blocks, if those
/// take longer).
const FRESH_SECS: u64 = 3 * 3600;
/// Blocks a copy may be short of its own best header for the same.
const FRESH_BLOCKS: u32 = 6;

/// The most a chain's newest block counts as old in a test (its made-up blocks have fixed times).
#[cfg(test)]
thread_local!(static TEST_AGE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });

/// Why this arcade's copy of a chain (its own or a borrowed one) is behind, if it is. A swap's locks end by the clock,
/// while its claims and refunds are seen on the copy: one that is behind may miss the other side's claim, and the secret
/// in it, until the time to answer it is over.
fn behind(node: &Node, p: &ChainParams) -> Option<String> {
    // The ARCADE chain gone on without this arcade: its copy grows on, but it isn't the network's (crate::arcbehind).
    if crate::arcsvc::runs(p) && crate::arcsvc::left_behind().is_some() {
        return Some(format!("this arcade is left behind on {} until it is updated", p.name));
    }
    let tip = tip_height(node, p);
    let (best, time) = if lent(p) {
        (tip, crate::borrow::header_time(node, p, tip))
    } else {
        let at = |id: Option<Hash256>| id.and_then(|id| node.chain.header(p.chain_no, &id).ok().flatten());
        (at(node.chain.best_header(p.chain_no).ok().flatten()).map_or(tip, |r| r.height), at(node.chain.hash_at(p.chain_no, tip).ok().flatten()).map(|r| r.header.time))
    };
    let age = arcade_app::now().saturating_sub(time? as u64);
    // The tests' chains were made long ago.
    #[cfg(test)]
    let age = age.min(TEST_AGE.get());
    behind_by(p.name, tip, best, age, FRESH_SECS.max(30 * block_secs(node, p) as u64))
}
/// [`behind`] by the numbers: the copy's height and best header, how old its newest block is, and how old it may be.
fn behind_by(name: &str, tip: u32, best: u32, age: u64, fresh: u64) -> Option<String> {
    if best.saturating_sub(tip) > FRESH_BLOCKS {
        return Some(format!("this arcade's copy of {name} is {} blocks behind", best - tip));
    }
    (age > fresh).then(|| format!("the newest {name} block here is {} hours old", age / 3600))
}
pub(crate) fn tx_of(node: &Node, p: &ChainParams, txid: &Hash256) -> Option<Tx> {
    // Borrowed: one sent from here and still waiting, else the lender's, checked against its txid.
    if lent(p) {
        return crate::borrow::pool_txs(p).into_iter().find(|t| &t.txid == txid).or_else(|| crate::borrow::raw_tx(node, p, txid).ok());
    }
    if let Ok(Some((raw, _))) = node.chain.tx_raw(p, txid) {
        return Tx::parse_with(&raw, &p.format).ok();
    }
    if crate::arcsvc::runs(p) {
        return crate::arcsvc::waiting(usize::MAX).into_iter().filter_map(|raw| Tx::parse_with(&raw, &p.format).ok()).find(|t| &t.txid == txid);
    }
    node.chain.mempool(p.chain_no).ok()?.into_iter().filter_map(|(_, raw)| Tx::parse_with(&raw, &p.format).ok()).find(|t| &t.txid == txid)
}
/// The waiting transaction spending `op`, in the chain's own pool.
pub(crate) fn pool_spender(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<Hash256> {
    if crate::arcsvc::runs(p) {
        return crate::arcsvc::spender(op);
    }
    // Borrowed: what this arcade sent through the lenders and still waits.
    if crate::borrow::is_borrowed(p.key) {
        return crate::borrow::pool_spender(p, op);
    }
    node.chain.mempool_spender(p.chain_no, op).ok().flatten()
}
fn spender(node: &Node, p: &ChainParams, op: &OutPoint) -> Option<Tx> {
    if lent(p) {
        return crate::chains::find(p.key).and_then(|p| crate::borrow::spender_of(node, p, op).ok().flatten());
    }
    if let Ok(Some((b, pos, _))) = node.chain.spender(p, op) {
        return tx_of(node, p, &node.chain.txid_at(p, b, pos).ok().flatten()?);
    }
    tx_of(node, p, &pool_spender(node, p, op)?)
}
fn h256(v: &Value) -> Result<Hash256, String> {
    Hash256::from_hex(v.as_str().unwrap_or("")).map_err(|_| "bad txid".to_string())
}

// ---------------- the ARCADE chain ----------------
//
// The ARCADE chain (crates/arcade-arc) runs its own pool, and its time locks are block heights only (it has no
// clock-time locks: arcade-arc script.rs, OP_CHECKLOCKTIMEVERIFY). So a lock on it ends at a height, worked out
// from the clock time the swap gives that lock and the chain's own recent pace, with margins either way:
// a taker's lock (the long one) is made 4 times the order's time and the maker accepts it at 3 times, counting
// blocks twice as fast as lately; a maker's lock is 1 time, while the taker's clock lock is 4, so the maker's
// height comes first unless blocks run 3 times slower than lately. Its signatures are V1.0's legacy ones, so
// the hash lock (htlc.rs) is spent as on the Dogecoin family.

/// A chain whose locks are block heights (the ARCADE chain).
fn by_height(p: &ChainParams) -> bool {
    arcade_chain::params::ARCADE_CHAINS.iter().any(|(_, k)| *k == p.key)
}
/// Whether `p` holds a lock's refund back until its time (CHECKLOCKTIMEVERIFY). Where it doesn't, or this arcade can't say
/// it does (Wojakcoin never does; Kotia's scripts aren't checked here), a refund can be mined at once: no swap starts.
fn time_locks(p: &ChainParams) -> bool {
    by_height(p) || p.block_rules.is_some_and(|r| (r.script_flags)(u32::MAX) & arcade_chain::params::SCRIPT_CHECKLOCKTIMEVERIFY != 0)
}

/// Whether `p` judges a lock's clock time by the median of the last blocks' times (BIP113), which runs about an hour
/// behind. Elsewhere it is the block's own time, which its miner may set up to 2 hours ahead.
fn median_time(node: &Node, p: &ChainParams) -> bool {
    p.block_rules.is_some_and(|r| (r.script_flags)(tip_height(node, p)) & arcade_chain::params::SCRIPT_CHECKSEQUENCEVERIFY != 0)
}

/// An hour of a swap whose maker's lock runs 4 (less with a short test lock).
fn hour() -> u32 {
    maker_secs() / 4
}

/// How much longer the taker's lock must last than the maker's when both end by the clock: 2 hours to claim it in, 2 more
/// where a miner can open the taker's refund that much early, and one where the maker's own refund opens late (until
/// then the taker may still show the secret).
fn lock_gap(get_median: bool, give_median: bool) -> u32 {
    hour() * (2 + if get_median { 0 } else { 2 } + u32::from(give_median))
}

/// When the maker's lock ends: its usual time, or sooner to keep `gap` under the taker's (one from an arcade that locks
/// for 8 hours whatever the chain). None when that would leave the taker too little time to claim it.
fn maker_end(at: u32, taker_time: u32, gap: u32) -> Option<u32> {
    let end = (at + maker_secs()).min(taker_time.saturating_sub(gap));
    (end >= at + hour() * 5 / 2).then_some(end)
}

/// How long a taker locks for when both locks end by the clock: twice the maker's time, or more where the gap asks it,
/// with 2 hours for its lock to be mined and told of.
fn taker_secs(secs: u32, gap: u32) -> u32 {
    (2 * secs).max(secs + gap + 2 * hour())
}

/// The least an inscribed coin in a lock may hold: under it the claim, which pays that coin out whole, is dust the
/// network doesn't pass on, and only the refund's side could wait it out.
fn least_inscribed(p: &ChainParams) -> u64 {
    match p.key {
        "btc" | "btctest" => 546,
        _ if soft_dust(p) => POSTAGE,
        // (A dust relay fee of 30,000 sat/kB: DigiByte, Litecoin, Junkcoin.)
        _ => crate::coinsend::fee_policy(p).dust.max(5_460),
    }
}

/// How many times the order's time a taker's lock lasts: 4 when a leg is on the ARCADE chain (see above), else 2.
fn taker_factor(o: &Value) -> u32 {
    let h = |l: &Value| crate::chains::find(l["chain"].as_str().unwrap_or("")).is_some_and(by_height);
    if h(&o["give"]) || h(&o["get"]) { 4 } else { 2 }
}
fn tip_height(node: &Node, p: &ChainParams) -> u32 {
    if lent(p) {
        return crate::borrow::tip(node, p.key).unwrap_or(0);
    }
    node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height).unwrap_or(0)
}
/// Seconds per block over the last 60 blocks here (at least 1), else the ARCADE chain's 150.
fn block_secs(node: &Node, p: &ChainParams) -> u32 {
    let tip = tip_height(node, p);
    let time = |h: u32| {
        if lent(p) {
            return crate::borrow::header_time(node, p, h);
        }
        node.chain.hash_at(p.chain_no, h).ok().flatten().and_then(|id| node.chain.header(p.chain_no, &id).ok().flatten()).map(|r| r.header.time)
    };
    if tip > 60 {
        if let (Some(a), Some(b)) = (time(tip - 60), time(tip)) {
            return (b.saturating_sub(a) / 60).max(1);
        }
    }
    arcade_arc::params::BLOCK_SECONDS as u32
}
/// The height a lock on `p` ends at for `secs` from now.
fn height_for(node: &Node, p: &ChainParams, secs: u32) -> u32 {
    tip_height(node, p) + secs.div_ceil(block_secs(node, p)).max(6)
}
/// Whether a maker's lock ending at `end` (a height when `by_height`, else a clock time) still leaves the taker time
/// to claim it: half the order's lock time from `at` (the tip's height, or now), and never under 120 s / 3 blocks.
/// The claim puts the secret in the pool; a maker whose lock ends first could refund it and claim the taker's lock
/// with that secret too. An honest maker's lock runs `maker_secs` from when it was told (maker_begin), and the taker
/// sees it within a few blocks, so half of it is a wide margin that an honest swap always has; `secs` is this
/// arcade's own lock time (the taker's constant, not the maker's word). Not claimed, nothing is lost: the taker's own
/// lock refunds after its time.
///
/// `early`: that chain's miners may open a refund up to 2 hours early ([`median_time`]), which half of 4 hours only just
/// covers: an eighth more.
fn claim_time_left(by_height: bool, early: bool, end: u32, at: u32, secs: u32, block_secs: u32) -> bool {
    if by_height {
        end > at + (secs / 2).div_ceil(block_secs.max(1)).max(3)
    } else {
        end >= at + (secs / 2 + if early { secs / 8 } else { 0 }).max(120)
    }
}

/// Whether a lock's end has come: its height is mined over (a refund can go in the next block), or its time is past.
fn ended(node: &Node, p: &ChainParams, spec_time: u32) -> bool {
    if by_height(p) {
        tip_height(node, p) >= spec_time
    } else {
        now() > spec_time + 600
    }
}

/// Send a transaction on a chain: through this arcade's own pool on its home chain, else to the chain's peers. It is
/// remembered and sent again until it is in a block (relay): a peer drops a transaction whose parent it hasn't seen
/// yet, and nothing would ask again (2026-11-10: three swap locks never reached the network).
pub(crate) fn send(node: &Node, p: &ChainParams, tx: &Tx) -> Result<String, String> {
    let txid = relay_once(node, p, tx)?;
    let _ = node.app.store.write(|w| w.put(arcade_app::META, format!("swapsend:{}:{txid}", p.key).as_bytes(), &[now().to_le_bytes().as_slice(), &tx.raw].concat()));
    Ok(txid)
}

/// Every RELAY_EVERY: send again what a swap sent and no block holds yet; forget what is mined (or a day old).
const RELAY_EVERY: u32 = 180;
fn relay(node: &Node) {
    let rows = node.app.store.read(|r| r.scan_prefix(arcade_app::META, b"swapsend:")).unwrap_or_default();
    for (k, v) in rows {
        let name = String::from_utf8_lossy(&k[9..]).to_string();
        let Some((chain, txid)) = name.split_once(':') else { continue };
        let (Some(p), Ok(h)) = (crate::chains::find(chain), Hash256::from_hex(txid)) else { continue };
        let at = u32::from_le_bytes(v[..4].try_into().unwrap_or([0; 4]));
        if depth(node, p, &h) >= 1 || now() > at + 86_400 {
            let _ = node.app.store.write(|w| w.del(arcade_app::META, &k));
            continue;
        }
        if now() < at + RELAY_EVERY {
            continue;
        }
        if let Ok(tx) = Tx::parse_with(&v[4..], &p.format) {
            if crate::arcsvc::runs(p) {
                // Its own pool hands it on; one it holds already is refused, which is fine.
                let _ = crate::ownwait::send_arc(node, &tx);
            } else if crate::borrow::is_borrowed(p.key) {
                // Borrowed: its lenders hold its parents already (they were sent through them too). One still waiting
                // there is left be; one that dropped out is sent again (crate::ownwait puts it back too).
                if !crate::borrow::pooled(p, &h) {
                    let _ = crate::ownwait::send_own(node, p, &tx);
                }
            } else if p.chain_no == node.params.chain_no {
                // Its unconfirmed parents first, oldest first: a peer drops a child whose parent it hasn't seen.
                for parent in ancestors(node, p, &tx) {
                    node.tx_outbox.lock().unwrap().push(parent);
                }
                let _ = crate::mempoolshare::add(node, p, &tx);
                node.tx_outbox.lock().unwrap().push(tx.raw.clone());
            } else {
                let _ = crate::sitesvc::broadcast(node, &json!({"hex": hex::encode(&tx.raw), "chain": p.key}));
            }
            let _ = node.app.store.write(|w| w.put(arcade_app::META, &k, &[now().to_le_bytes().as_slice(), &tx.raw].concat()));
        }
    }
}

/// The unconfirmed transactions in this arcade's own pool that `tx` spends from, oldest first (up to 25).
fn ancestors(node: &Node, p: &ChainParams, tx: &Tx) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut todo: Vec<Hash256> = tx.inputs.iter().map(|i| i.prevout.txid).collect();
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = todo.pop() {
        if out.len() >= 25 || !seen.insert(id) {
            continue;
        }
        let Ok(Some(raw)) = node.chain.mempool_tx(p.chain_no, &id) else { continue };
        if let Ok(t) = Tx::parse_with(&raw, &p.format) {
            todo.extend(t.inputs.iter().map(|i| i.prevout.txid));
        }
        out.push(raw);
    }
    out.reverse();
    out
}

fn relay_once(node: &Node, p: &ChainParams, tx: &Tx) -> Result<String, String> {
    if crate::arcsvc::runs(p) {
        return Ok(crate::ownwait::send_arc(node, &tx)?.0.to_hex());
    }
    // Borrowed, the home chain or another (borrowed = installed, batch 6): through the lenders, remembered until a
    // block has it (crate::ownwait puts it back if it drops out).
    if crate::borrow::is_borrowed(p.key) {
        let p = crate::chains::find(p.key).ok_or_else(|| format!("unknown chain {}", p.key))?;
        crate::ownwait::send_own(node, p, tx).map_err(|e| e.replace("the transaction was refused", "refused"))?;
        return Ok(tx.txid.to_hex());
    }
    if p.chain_no == node.params.chain_no {
        crate::ownwait::send_own(node, node.params, tx).map_err(|e| e.replace("the transaction was refused", "refused"))?;
        return Ok(tx.txid.to_hex());
    }
    let v = crate::sitesvc::broadcast(node, &json!({"hex": hex::encode(&tx.raw), "chain": p.key}))?;
    Ok(v["txid"].as_str().unwrap_or("").to_string())
}
pub(crate) fn send_raw(node: &Node, p: &ChainParams, raw: &[u8]) -> Result<String, String> {
    send(node, p, &Tx::parse_with(raw, &p.format).map_err(|e| e.to_string())?)
}

/// Send a lock's claim or refund: nothing unchecked that says it spends the same lock may keep it from going out.
fn send_spend(node: &Node, p: &ChainParams, tx: &Tx) -> Result<String, String> {
    free_lock(node, p, tx);
    send(node, p, tx)
}
fn free_lock(node: &Node, p: &ChainParams, tx: &Tx) {
    if !crate::arcsvc::runs(p) && !crate::borrow::is_borrowed(p.key) {
        crate::mempoolshare::make_way(node, p, tx);
    }
}

/// This wallet's spendable coins on a chain: its key's P2PKH (and P2WPKH where it receives SegWit), none spent in
/// the pool and none carrying an inscription (a fee must never spend an inscribed coin).
pub(crate) fn coins(node: &Node, p: &'static ChainParams, pk: &PublicKey) -> Vec<Utxo> {
    let legacy = p2pkh_of(pk);
    let out: Vec<Utxo> = crate::coinsend::key_scripts(p, pk).into_iter().flat_map(|(_, script)| script_coins(node, p, &script, &legacy)).collect();
    // Coins carrying an inscription stay out (crate::ordsafe: this arcade's ord index, else the mesh's, else
    // small coins nobody can read), as in every other send.
    crate::ordsafe::keep_free(node, p, out)
}

/// What account `account` ("" = this arcade's own wallet) can pay with on `p`, over every address kind the chain
/// offers (Legacy, nested and native SegWit, Taproot: each kind has its own key, BIP-44/49/84/86): the clean coins
/// (none spent in the pool, none inscribed), the keys that sign them, and the addresses read. Tag slot 0, the one a
/// swap's locks name, and for the active account its other tag slots too, as the Wallet's balance counts them. The
/// first key is slot 0's Legacy key, the account's swap key. Before (2026-12-19, "the swap app is only seeing legacy
/// addresses"), Swap read only that key's own addresses: coins on the others were neither shown nor spent.
pub(crate) struct AccountCoins {
    pub coins: Vec<Utxo>,
    pub keys: Vec<arcade_wallet::SecretKey>,
    pub scripts: Vec<(String, Vec<u8>)>,
}

pub(crate) fn account_coins(node: &Node, p: &'static ChainParams, account: &str) -> Result<AccountCoins, String> {
    let kinds = arcade_wallet::keys::kinds_for(p);
    let mut slots = vec![0u32];
    if account == node.app.active_account() {
        slots.extend(node.app.tag_keys(p.chain_no).unwrap_or_default().iter().map(|k| k.index));
    }
    slots.sort_unstable();
    slots.dedup();
    let (mut keys, mut scripts) = (Vec::new(), Vec::<(String, Vec<u8>)>::new());
    for slot in slots {
        let sks = match node.app.account_kind_keys(account, p, kinds, slot) {
            Ok(k) => k,
            Err(arcade_app::AppError::NoWallet) => return Err(account_gone(account)),
            Err(e) => return Err(e.to_string()),
        };
        for (&kd, sk) in kinds.iter().zip(&sks) {
            for s in crate::coinsend::kind_scripts(p, kd, &PublicKey::from_secret_key(SECP256K1, sk)) {
                if !scripts.iter().any(|x| x.1 == s.1) {
                    scripts.push(s);
                }
            }
        }
        keys.extend(sks);
    }
    let legacy0 = p2pkh_of(&PublicKey::from_secret_key(SECP256K1, &keys[0]));
    let mut out: Vec<Utxo> = Vec::new();
    for (_, sc) in &scripts {
        for u in script_coins(node, p, sc, &legacy0) {
            if !out.iter().any(|x| x.outpoint == u.outpoint) {
                out.push(u);
            }
        }
    }
    Ok(AccountCoins { coins: crate::ordsafe::keep_free(node, p, out), keys, scripts })
}

/// The coins and keys one side of a swap pays its lock and fees with on `p`: its account's every address kind
/// ([`account_coins`]) when `key` is that account's swap key; an order's own key (delegated orders), or a key that
/// isn't the account's, pays from that key's own addresses alone, as before.
fn pay_with(node: &Node, p: &'static ChainParams, o: Option<&Value>, account: Option<&str>, key: &(arcade_wallet::SecretKey, PublicKey)) -> AccountCoins {
    let own_key = o.is_some_and(|o| o["own"]["keys"][p.key].is_string());
    if let (false, Some(a)) = (own_key, account) {
        if let Ok(ac) = account_coins(node, p, a) {
            if ac.keys.first() == Some(&key.0) {
                return ac;
            }
        }
    }
    AccountCoins { coins: coins(node, p, &key.1), keys: vec![key.0], scripts: crate::coinsend::key_scripts(p, &key.1) }
}

/// The coins on one of this wallet's scripts a send may spend: none spent in the pool, no young coinbase or peg-out;
/// on a borrowed chain the ones a lender names (each checked against its block). `legacy0` is the wallet's own
/// key-0 Legacy script, whose home chain coins come from crate::claims. Inscribed coins are NOT taken out here.
pub(crate) fn script_coins(node: &Node, p: &'static ChainParams, script: &[u8], legacy0: &[u8]) -> Vec<Utxo> {
    if crate::borrow::is_borrowed(p.key) && !crate::arcsvc::runs(p) {
        // Borrowed (borrowed = installed, batch 6): the coins a lender's address index names, each checked
        // against its block, with the ones followed here and our own waiting change.
        let mut l = crate::borrow::own_coins(node, p, script);
        l.retain(|u| !node.pending_spent.lock().unwrap().contains(&u.outpoint));
        l
    } else if p.chain_no == node.params.chain_no && script == legacy0 {
        crate::claims::spendable(node, script)
    } else {
        let tip = tip_height(node, p);
        node.chain
            .coins_for_script(p, script)
            .unwrap_or_default()
            .into_iter()
            .filter(|(op, _, _)| pool_spender(node, p, op).is_none())
            .filter(|(op, _, _)| {
                !node.chain.coin(p, op).ok().flatten().is_some_and(|c| c.coinbase && c.height + p.coinbase_maturity > tip || crate::coinsend::young_pegout(node, p, op, c.height, tip))
            })
            .map(|(op, value, _)| Utxo { outpoint: op, value, script: script.to_vec() })
            .collect()
    }
}

pub(crate) fn fee_kb(node: &Node, p: &ChainParams) -> (u64, u64) {
    if p.chain_no == node.params.chain_no {
        return (crate::claims::FEE_PER_KB, crate::claims::DUST);
    }
    let f = crate::coinsend::fee_policy(p);
    (f.fallback_per_kb.max(f.floor_per_kb), f.dust)
}

/// `outs`, then enough of `coins` for them and the fee, change back to `change`: a key-hash transaction signed by
/// `sk`. `first` are inputs that must come first, in order (an inscription's coin as input 0).
pub(crate) fn build(node: &Node, p: &ChainParams, sk: &arcade_wallet::SecretKey, first: Vec<Utxo>, coins: Vec<Utxo>, outs: Vec<TxOutSpec>, change: &[u8]) -> Result<Tx, String> {
    build_keys(node, p, std::slice::from_ref(sk), first, coins, outs, change)
}

/// As [`build`], each input signed by whichever of `keys` it belongs to (a wallet's address kinds each have their
/// own key: Legacy, nested and native SegWit, Taproot).
pub(crate) fn build_keys(node: &Node, p: &ChainParams, keys: &[arcade_wallet::SecretKey], first: Vec<Utxo>, coins: Vec<Utxo>, outs: Vec<TxOutSpec>, change: &[u8]) -> Result<Tx, String> {
    let (per_kb, dust) = fee_kb(node, p);
    // Litecoin's own limit for change is over its policy's 1,000: less than it isn't relayed (crate::doginals' rates).
    let dust = if arcade_ledger::ord::dialect(p) == arcade_ledger::ord::Dialect::Ord { dust.max(arcade_wallet::ordtap::dust_on(p, change)) } else { dust };
    let need: u64 = outs.iter().map(|o| o.value).sum();
    let mut ins = first;
    let mut have: u64 = ins.iter().map(|u| u.value).sum();
    let mut sorted = coins;
    sorted.sort_by(|a, b| b.value.cmp(&a.value));
    let size = |n: usize| (10 + 148 * n + outs.iter().map(|o| 9 + o.script.len()).sum::<usize>() + 34) as u64;
    // The Dogecoin family's soft dust: each output under 0.01 adds 0.01 to the fee a peer asks before it relays the
    // transaction (the node's own RPC doesn't ask, so a short fee looks fine there and is dropped on the network).
    let soft = if soft_dust(p) { outs.iter().filter(|o| o.value > 0 && o.value < SOFT_DUST).count() as u64 * SOFT_DUST } else { 0 };
    // The 0.01 least fee is the Dogecoin family's (what its peers relay), see fee_floor. On Bitcoin and Litecoin,
    // whose inscriptions sit on SegWit and Taproot addresses this can now send from, it would be 0.01 BTC or LTC a
    // send: there, and on the ARCADE chain, the size and the chain's fee policy set the fee.
    let fee = |n: usize| arcade_wallet::tx::fee_for_size(p, size(n), per_kb).max(fee_floor(p)) + soft;
    for c in sorted {
        if have >= need + fee(ins.len()) + dust {
            break;
        }
        have += c.value;
        ins.push(c);
    }
    let f = fee(ins.len());
    if have < need + f {
        return Err(format!("not enough coins on {}: {have} for {}", p.name, need + f));
    }
    let mut outs = outs;
    if have - need - f >= dust {
        outs.push(TxOutSpec { value: have - need - f, script: change.to_vec() });
    }
    let version = if p.format.segwit { 2 } else { 1 };
    let tx = arcade_wallet::tx::sign_keys(p, version, &ins, &outs, keys, now())?;
    if !arcade_wallet::tx::verify_keyhash(p, &tx, &ins) {
        return Err("the transaction didn't verify".into());
    }
    Ok(tx)
}

/// The least [`build`] pays the network on `p`: 0.01 coin where that is the chain's own size of fee (the Dogecoin
/// family's 0.01 per started kB), nothing elsewhere: there the transaction pays for its size at the chain's own rate
/// (crate::coinsend::fee_policy). Before v0.1.206 it was 0.01 coin on every chain, so a swap lock or an inscription
/// send on Bitcoin or Litecoin paid 1,000,000 sat where 4,480 was due. The ARCADE chain has no such floor either: its
/// pool asks params::MIN_FEE_PER_KB by the byte (arcade-arc pool.rs), and every other send on it pays twice that, so
/// a lock there pays 44,800 for its 224 bytes, not 1,000,000.
pub(crate) fn fee_floor(p: &ChainParams) -> u64 {
    if soft_dust(p) { STEP_FEE / 3 } else { 0 }
}

/// Bytes a claim or refund of a coin lock is at most: the lock's input (a signature, the secret and the lock's
/// script: about 260) and two outputs (the payout, and a maker fee when there is one).
const SPEND_SIZE: u64 = 350;

/// Chains where every lock holds the fixed htlc::SPEND_FEE (0.01 coin) for its claim or refund, as every arcade
/// before v0.1.208 locks and checks: the Dogecoin family and Kotia (0.01 coin is their fee for a started kB), DigiByte
/// (0.01 DGB a kB) and the ARCADE chain. Named one by one, so retuning a chain's fee policy never moves a chain in or
/// out. Everywhere else (Bitcoin, Litecoin, Bells, Junkcoin, ...) 0.01 coin is far above the chain's fee, and a
/// swap's locks hold the fee the swap itself names ([`spend_term`]).
pub(crate) fn fixed_spend(p: &ChainParams) -> bool {
    by_height(p) || soft_dust(p) || matches!(p.key, "kot" | "dgb" | "dgbtest")
}

/// What this arcade names as a lock's claim or refund fee on `p`: htlc::SPEND_FEE where that is fixed, else the
/// chain's own rate for [`SPEND_SIZE`] bytes (7,000 sat on Bitcoin, where 0.01 BTC was held before).
pub(crate) fn spend_fee(node: &Node, p: &ChainParams) -> u64 {
    if fixed_spend(p) { htlc::SPEND_FEE } else { arcade_wallet::tx::fee_for_size(p, SPEND_SIZE, fee_kb(node, p).0) }
}

/// The least a payout out of a lock on `p` may be: htlc::DUST (0.01 coin) where the fee is fixed, else the chain's own.
fn spend_dust(p: &ChainParams) -> u64 {
    if fixed_spend(p) { htlc::DUST } else { crate::coinsend::fee_policy(p).dust }
}

/// The fee term of a swap of `o`: {chain key: units} for each leg's chain whose fee is not fixed, as `named` (the
/// maker's quote, echoed by the taker when it tells of its lock) says. Both sides lock, check and spend by these
/// numbers, kept in the swap's record (`spend`), so a later change of a chain's fee policy on one side can't part
/// them. Refused when a chain's fee isn't named (the other arcade is older than v0.1.208 and would lock and check
/// 0.01 coin) or is under the chain's own rate here (coinsend::fee_policy's fallback: a claim that pays only the relay
/// floor can wait until the other side's refund opens) or over ten times what this arcade would name. With `named`
/// None: what this arcade names itself.
fn spend_term(node: &Node, o: &Value, named: Option<&Value>) -> Result<Value, String> {
    let mut out = serde_json::Map::new();
    for leg in [&o["give"], &o["get"]] {
        let p = leg_ok(node, leg)?;
        if fixed_spend(p) {
            continue;
        }
        let own = spend_fee(node, p);
        let f = match named {
            None => own,
            Some(n) => {
                let f = n[p.key].as_u64().ok_or_else(|| format!("the other arcade didn't name the fee its {} lock holds for its claim: it runs a version before v0.1.208, which would hold a fixed 0.01 {} there. Nothing was locked", p.name, crate::explorer::unit(p)))?;
                let rate = crate::coinsend::fee_policy(p);
                let least = arcade_wallet::tx::fee_for_size(p, SPEND_SIZE, rate.fallback_per_kb.max(rate.floor_per_kb)).min(own);
                if f < least || f > 10 * own {
                    return Err(format!("the fee named for a {} lock's claim ({f}) is not one this arcade takes ({least} to {}). Nothing was locked", p.name, 10 * own));
                }
                f
            }
        };
        out.insert(p.key.to_string(), json!(f));
    }
    Ok(Value::Object(out))
}

fn time_lock_ok(p: &ChainParams) -> Result<(), String> {
    if time_locks(p) {
        return Ok(());
    }
    Err(format!("{} can't be swapped: its rules don't hold a lock's refund back until its time, so one side could take both. Nothing was locked", p.name))
}

/// Whether a swap of `leg` may start. A coin or inscription lock holds the fee its swap names, on any chain. A token
/// lock (a transfer note, a ledger token, DigiDollars) is still built around the fixed 0.01 coin, so it starts only
/// where that is the chain's own size of fee ([`fixed_spend`]). Asked only where a swap starts (place, quote, take):
/// a swap already locked still claims and refunds.
pub(crate) fn fee_rule_ok(leg: &Value) -> Result<(), String> {
    let Some(p) = leg["chain"].as_str().and_then(crate::chains::find) else { return Ok(()) };
    time_lock_ok(p)?;
    if fixed_spend(p) || matches!(leg["kind"].as_str(), Some("coin" | "ord")) {
        return Ok(());
    }
    Err(format!("token swaps are not offered on {} yet: each lock would pay a fixed 0.01 {} to the network for its claim or refund, far above that chain's own fee. Nothing was locked", p.name, crate::explorer::unit(p)))
}

/// Whether a lock of `leg` could be paid out again. A coin lock holds the amount and its claim's fee, and its claim
/// or refund pays the amount out only when that is the chain's least payout or more (0.01 coin where the fee is
/// fixed, htlc::pay_out): under it neither can be built, and the coins would stay in the lock. Asked where a swap
/// starts, as [`fee_rule_ok`].
pub(crate) fn coin_leg_ok(leg: &Value) -> Result<(), String> {
    if leg["kind"] != "coin" {
        return Ok(());
    }
    let least = leg["chain"].as_str().and_then(crate::chains::find).map_or(htlc::DUST, spend_dust);
    if units(leg) < least {
        let words = if least == htlc::DUST { "0.01 coin".to_string() } else { format!("{least} units") };
        return Err(format!("a coin leg is at least {words}: a lock of less could be neither claimed nor refunded. Nothing was locked"));
    }
    Ok(())
}

/// About what locking `leg` costs this side in the leg's own coin, beyond the leg itself (for the approval card):
/// the lock transaction's fee, with one coin of the wallet's spent, and what the lock holds for its claim or refund.
pub(crate) fn lock_cost(node: &Node, leg: &Value) -> u64 {
    let Some(p) = leg["chain"].as_str().and_then(crate::chains::find) else { return 0 };
    let per_kb = fee_kb(node, p).0;
    let step = |ins: u64, outs: u64| arcade_wallet::tx::fee_for_size(p, 10 + 148 * ins + 32 * outs + 34, per_kb).max(fee_floor(p));
    match leg["kind"].as_str().unwrap_or("") {
        "coin" => step(1, 1) + spend_fee(node, p),
        // The inscription's coin and a fee coin in; the reserve is the claim's fee. On the Dogecoin family the
        // inscription's coin, under 0.01 as they nearly all are, adds the soft-dust 0.01 to the lock's fee (build_keys).
        "ord" => step(2, 2) + if soft_dust(p) { SOFT_DUST } else { 0 } + if fixed_spend(p) { RESERVE } else { (2 * spend_fee(node, p)).max(spend_dust(p)) },
        // The ledger lock's coin, less the receiver's output.
        "token" => step(1, 2) + LEDGER_COIN - htlc::DUST,
        // The transfer note, the funding step (its small note output pays the soft-dust 0.01), the reveal, the reserve.
        "token20" => 2 * STEP_FEE + step(2, 2) + SOFT_DUST + RESERVE,
        // A DigiDollar lock: its send, and the claim's fee out of the DGB reserve (the rest of it comes back).
        _ => 2 * step(2, 3),
    }
}

pub(crate) const SOFT_DUST: u64 = 1_000_000;
/// Chains with the Dogecoin family's soft-dust fee rule.
pub(crate) fn soft_dust(p: &ChainParams) -> bool {
    arcade_wallet::tx::per_started_kb(p)
}

// ---------------- legs ----------------

/// A lock's terms: the hash, who claims, who refunds (compressed keys on the leg's chain), and when.
#[derive(Clone)]
struct Spec {
    hash: [u8; 32],
    claimer: Vec<u8>,
    refunder: Vec<u8>,
    time: u32,
    /// The claim takes only a 32-byte secret (htlc::Htlc::sized): the maker's lock, when the maker said so.
    sized: bool,
    /// What the lock holds for its claim or refund, and the least a payout out of it: the swap's own term on a chain
    /// whose fee isn't fixed ([`spend_term`]), else htlc::SPEND_FEE and htlc::DUST.
    fee: u64,
    dust: u64,
    /// An inscription lock's second coin, all of it the claim's fee (two inputs): RESERVE where the fee is fixed.
    reserve: u64,
}

impl Spec {
    fn htlc(&self) -> Htlc {
        Htlc { hash: self.hash, claimer: self.claimer.clone(), refunder: self.refunder.clone(), time: self.time, sized: self.sized }
    }
    fn dd(&self) -> Result<Lock, String> {
        let x = |k: &[u8]| XOnlyPublicKey::from_slice(k.get(1..33).ok_or("bad key")?).map_err(|_| "bad key".to_string());
        Ok(Lock { hash: self.hash, claimer: x(&self.claimer)?, refunder: x(&self.refunder)?, time: self.time, sized: self.sized })
    }
    fn script(&self, kind: &str) -> Result<Vec<u8>, String> {
        Ok(if kind == "dd" { self.dd()?.script() } else { self.htlc().script() })
    }
}

fn leg_ok(node: &Node, leg: &Value) -> Result<&'static ChainParams, String> {
    let p = chain(node, leg["chain"].as_str().unwrap_or(""))?;
    let kind = leg["kind"].as_str().unwrap_or("");
    if !KINDS.contains(&kind) {
        return Err(format!("a leg is one of {KINDS:?}"));
    }
    if by_height(p) && kind != "coin" {
        return Err("on the ARCADE chain a leg is its coin".into());
    }
    if kind == "dd" && !matches!(p.key, "dgb" | "dgbtest") {
        return Err("DigiDollars are on dgb or dgbtest".into());
    }
    // (A DigiDollar trade reads the dollar coins off this arcade's own address index: refused before anything locks.)
    if kind == "dd" && lent(p) {
        return Err(format!("{} is borrowed here: a DigiDollar leg needs it installed", p.name));
    }
    if kind == "token" && p.chain_no != node.params.chain_no {
        return Err(format!("an arcade-ledger token leg is on {} (its ledger)", node.params.name));
    }
    // A DRC-20 / PRC-20 leg on any chain kept here with its tokens index (2026-11-12; it was the home chain only).
    if kind == "token20" && !token20_kept(node, p) {
        return Err(format!("{} has no tokens index here: a DRC-20 / PRC-20 leg is read on this arcade's own index", p.name));
    }
    if leg["amount"].as_str().unwrap_or("").is_empty() {
        return Err("a leg names its amount, as a string".into());
    }
    Ok(p)
}

fn token20_kept(node: &Node, p: &ChainParams) -> bool {
    // Borrowed: the tokens index of arcades keeping the chain is read (explorer.token_note; batch 7).
    if lent(p) {
        return arcade_ledger::tokens::protocol(p).is_some();
    }
    arcade_ledger::tokens::protocol(p).is_some()
        && if p.chain_no == node.params.chain_no {
            crate::chains::home_indexes(node).iter().any(|i| i == "tokens")
        } else {
            node.extra.lock().unwrap().get(p.key).is_some_and(|r| r.indexes.iter().any(|i| i == "tokens"))
        }
}

fn units(leg: &Value) -> u64 {
    leg["amount"].as_str().and_then(|a| a.parse().ok()).unwrap_or(0)
}

// ---------------- inscriptions and token notes on a borrowed chain (borrowed = installed, batch 7) ----------------

/// The coin of this key's carrying inscription `id` at its first unit on `p`. Installed: this arcade's ord index.
/// Borrowed: where the arcades keeping the chain's ord index say it sits among this key's coins (each coin from a
/// lender, checked against its block; every keeper that answers must agree, crate::ordsend::locate).
fn own_ord_coin(node: &Node, p: &'static ChainParams, pk: &PublicKey, id: &str) -> Result<Utxo, String> {
    let scripts: Vec<Vec<u8>> = crate::coinsend::key_scripts(p, pk).into_iter().map(|(_, s)| s).chain(std::iter::once(p2pkh_of(pk))).collect();
    ord_coin_on(node, p, &scripts, id).map(|(coin, _)| coin)
}

/// Whether the inscription `leg` gives is alone on its coin, asked before anybody locks: a lock takes the coin whole, and
/// the other side would get every inscription on it. One not found here (yet) is left to the lock step, which refuses too.
fn ord_alone(node: &Node, leg: &Value, o: Option<&Value>, account: &str) -> Result<(), String> {
    if leg["kind"] != "ord" {
        return Ok(());
    }
    let p = leg_ok(node, leg)?;
    let Ok(key) = key_of(node, p, o, account) else { return Ok(()) };
    let mut scripts: Vec<Vec<u8>> = pay_with(node, p, o, Some(account), &key).scripts.into_iter().map(|(_, s)| s).collect();
    scripts.push(p2pkh_of(&key.1));
    match ord_coin_on(node, p, &scripts, leg["asset"].as_str().unwrap_or("")) {
        Ok((_, Some(why))) => Err(why),
        _ => Ok(()),
    }
}

/// Inscription `id`'s coin when it sits on one of `scripts` (this side's addresses, of any kind), at its first unit, and
/// why it may not be given on its own (another inscription on the same coin: crate::ordsend::refused).
fn ord_coin_on(node: &Node, p: &'static ChainParams, scripts: &[Vec<u8>], id: &str) -> Result<(Utxo, Option<String>), String> {
    if lent(p) {
        let mut held: Vec<Utxo> = Vec::new();
        for s in scripts {
            for u in crate::borrow::own_coins(node, p, s) {
                if !held.iter().any(|h| h.outpoint == u.outpoint) {
                    held.push(u);
                }
            }
        }
        let list: Vec<String> = held.iter().take(500).map(|u| format!("{}:{}", u.outpoint.txid.to_hex(), u.outpoint.vout)).collect();
        let q = json!({"chain": p.key, "outpoints": list, "local": true});
        let answers = crate::shares::ask_explorer_each(node, p, "ord", "explorer.ord_outpoints", &q, 3, 6000);
        if answers.is_empty() {
            return Err(format!("no arcade keeping {}'s ord index answered: nothing is locked", p.name));
        }
        let (op, iid, off, on, _) = crate::ordsend::locate(&answers, id.trim().trim_start_matches('#'))?;
        if off != 0 {
            return Err("that inscription isn't at its coin's first unit".into());
        }
        let coin = held.into_iter().find(|u| u.outpoint == op).ok_or("that inscription is not this wallet's")?;
        return Ok((coin, crate::ordsend::refused(&iid, off, &on)));
    }
    let (at, off) = arcade_ledger::ord::location(&node.chain, p, id).ok_or("no such inscription here")?;
    if off != 0 {
        return Err("that inscription isn't at its coin's first unit".into());
    }
    let coin = node.chain.coin(p, &at).ok().flatten().ok_or("its coin is spent")?;
    if !scripts.contains(&coin.script) {
        return Err("that inscription is not this wallet's".into());
    }
    let iid = arcade_ledger::ord::resolve(&node.chain, p.chain_no, id.trim().trim_start_matches('#')).map(|b| arcade_ledger::ord::iid_str(&b)).unwrap_or_else(|| id.to_string());
    let why = crate::ordsend::refused(&iid, off, &arcade_ledger::ord::on_coin(&node.chain, p, &at));
    Ok((Utxo { outpoint: at, value: coin.value, script: coin.script }, why))
}

/// Where inscription `id` sits (its coin and offset) when it should be on `on`: this arcade's ord index, or, borrowed,
/// what the arcades keeping it say of that coin (all that answer agree). Ok(None) while nobody has read that far yet;
/// Err when keepers disagree.
fn ord_at(node: &Node, p: &'static ChainParams, id: &str, on: &OutPoint) -> Result<Option<(OutPoint, u64)>, String> {
    if !lent(p) {
        return arcade_ledger::ord::location(&node.chain, p, id).map(Some).ok_or_else(|| "no such inscription here".to_string());
    }
    let q = json!({"chain": p.key, "outpoints": [format!("{}:{}", on.txid.to_hex(), on.vout)], "local": true});
    let answers = crate::shares::ask_explorer_each(node, p, "ord", "explorer.ord_outpoints", &q, 3, 6000);
    match crate::ordsend::locate(&answers, id.trim().trim_start_matches('#')) {
        Ok((op, _, off, _, _)) => Ok(Some((op, off))),
        Err(e) if e.contains("disagree") => Err(e),
        Err(_) => Ok(None),
    }
}

/// A transfer note on a borrowed chain, as the arcades keeping its tokens index read it (every one that answers must
/// say the same); None while none has it.
fn lent_note(node: &Node, p: &'static ChainParams, iid: &str) -> Result<Option<Value>, String> {
    let q = json!({"chain": p.key, "id": iid, "local": true});
    let answers = crate::shares::ask_explorer_each(node, p, "tokens", "explorer.token_note", &q, 3, 6000);
    agreed_note(&answers)
}

/// The note the answers agree on (those that have one); Err when two differ.
fn agreed_note(answers: &[(Value, String)]) -> Result<Option<Value>, String> {
    let mut found: Option<Value> = None;
    for (v, _) in answers {
        let n = &v["note"];
        if !n.is_object() {
            continue;
        }
        let key = |n: &Value| ["tick", "owner", "amt"].map(|k| n[k].clone());
        match &found {
            Some(f) if key(f) != key(n) => return Err("the arcades keeping the tokens index disagree about that transfer note".into()),
            Some(_) => {}
            None => found = Some(n.clone()),
        }
    }
    Ok(found)
}

/// One step of locking `leg` under `spec` with `key` (this side's, [`signer`]); `st` is the lock's own record. Done
/// when st.step is "locked".
fn lock_step(node: &Node, leg: &Value, spec: &Spec, st: &mut Value, o: Option<&Value>, account: Option<&str>, key: &(arcade_wallet::SecretKey, PublicKey)) -> Result<(), String> {
    let p = leg_ok(node, leg)?;
    let (sk, pk) = *key;
    // What this side pays with: its account's every address kind (pay_with), the lock's key unchanged.
    let pay = || pay_with(node, p, o, account, key);
    let own = crate::coinsend::key_scripts(p, &pk)[0].1.clone();
    let kind = leg["kind"].as_str().unwrap_or("");
    let script = spec.script(kind)?;
    let ready = |k: &str| st[k].as_str().and_then(|x| Hash256::from_hex(x).ok()).is_some_and(|h| depth(node, p, &h) >= 1);
    match (kind, st["step"].as_str().unwrap_or("start")) {
        ("coin", "start") => {
            let mut outs = vec![TxOutSpec { value: units(leg) + spec.fee, script: script.clone() }];
            if let Some((fee, to)) = maker_fee(p, o, units(leg), spec.dust) {
                outs.push(TxOutSpec { value: fee, script: to });
            }
            let w = pay();
            let tx = build_keys(node, p, &w.keys, vec![], w.coins, outs, &own)?;
            st["txid"] = json!(send(node, p, &tx)?);
            st["vout"] = json!(0);
            st["step"] = json!("locked");
        }
        ("dd", "start") => {
            // This side's key's dollars and DGB (the order's own key, or the swap's account's), never the active account's.
            let own_key = Some(sk);
            let (dsk, held, dgb, _, change) = crate::ddsvc::trade_coins_for(node, p, own_key.as_ref())?;
            let tx = ddlock::build_lock(p, &dsk, &held, &dgb, &change, &spec.dd()?, units(leg) as i64)?;
            st["txid"] = json!(send(node, p, &tx)?);
            st["vout"] = json!(0);
            // The maker fee in DigiDollars, whole dollars rounded up: a DD send to the operator, made with the lock.
            if let Some((dollars, to)) = whole_fee(o, (units(leg) / 100) as u128, p) {
                match crate::ddsvc::send_with(node, Some(p.key), &to, (dollars * 100) as i64, true, own_key.as_ref()) {
                    Ok(v) => st["fee_tx"] = v["txid"].clone(),
                    Err(e) => st["fee_error"] = json!(e),
                }
            }
            st["step"] = json!("locked");
        }
        ("token", "start") => {
            let pid: u32 = leg["asset"].as_str().and_then(|a| a.parse().ok()).ok_or("a token leg's asset is its property id")?;
            let mut payload = vec![0, 0, 0, 0];
            payload.extend_from_slice(&pid.to_be_bytes());
            payload.extend_from_slice(&units(leg).to_be_bytes());
            let tx = arcade_wallet::tx::build_arcade(p, &payload, vec![TxOutSpec { value: LEDGER_COIN, script: script.clone() }], &sk, &coins(node, p, &pk), crate::claims::FEE_PER_KB, crate::claims::DUST, now()).map_err(|e| e.to_string())?;
            st["vout"] = json!(tx.outputs.iter().position(|x| x.script_pubkey == script).ok_or("no lock output")?);
            st["txid"] = json!(send(node, p, &tx)?);
            // The maker fee in the token itself: a ledger send of it to the operator, made with the lock.
            if let Some((fee, to)) = token_fee(o, units(leg), p) {
                let mut fp = vec![0, 0, 0, 0];
                fp.extend_from_slice(&pid.to_be_bytes());
                fp.extend_from_slice(&fee.to_be_bytes());
                let left: Vec<Utxo> = coins(node, p, &pk).into_iter().filter(|c| !tx.inputs.iter().any(|i| i.prevout == c.outpoint)).collect();
                match arcade_wallet::tx::build_arcade(p, &fp, vec![TxOutSpec { value: LEDGER_COIN, script: to }], &sk, &left, crate::claims::FEE_PER_KB, crate::claims::DUST, now()) {
                    Ok(t) => st["fee_tx"] = json!(send(node, p, &t)?),
                    Err(e) => st["fee_error"] = json!(e.to_string()),
                }
            }
            st["step"] = json!("locked");
        }
        ("ord", "start") => {
            let w = pay();
            let mut scripts: Vec<Vec<u8>> = w.scripts.iter().map(|(_, s)| s.clone()).collect();
            scripts.push(p2pkh_of(&pk));
            let (coin, shared) = ord_coin_on(node, p, &scripts, leg["asset"].as_str().unwrap_or(""))?;
            if let Some(why) = shared {
                return Err(why);
            }
            // A coin that also holds dunes (Dogecoin): the lock, and then the other side, would take them with the
            // inscription, unsaid (review of PR 105, 2026-12-07; crate::ordsend::dunes_check). Not locked.
            crate::ordsend::dunes_check(node, p, &coin, false).map_err(|e| e.replace("; to send the inscription and its dunes together, give with_dunes: true", ": it is not locked for a swap"))?;
            // (A coin too small for its claim to be passed on is made up to the least that is: the inscription is at its
            // first unit still.)
            let value = coin.value.max(least_inscribed(p));
            let fee_coins: Vec<Utxo> = w.coins.into_iter().filter(|u| u.outpoint != coin.outpoint).collect();
            let tx = build_keys(node, p, &w.keys, vec![coin], fee_coins, vec![TxOutSpec { value, script: script.clone() }, TxOutSpec { value: spec.reserve, script: script.clone() }], &own)?;
            st["txid"] = json!(send(node, p, &tx)?);
            st["vout"] = json!(0);
            st["step"] = json!("locked");
        }
        ("token20", step) => {
            let proto = arcade_ledger::tokens::protocol(p).ok_or("no DRC-20 / PRC-20 here")?.0;
            let note = format!(r#"{{"p":"{proto}","op":"transfer","tick":"{}","amt":"{}"}}"#, leg["asset"].as_str().unwrap_or(""), leg["amount"].as_str().unwrap_or(""));
            let own = p2pkh_of(&pk);
            match step {
                "start" => {
                    let i = arcade_wallet::ordwrite::inscribe(p, &sk, &coins(node, p, &pk), CTYPE, note.as_bytes(), &own, POSTAGE, STEP_FEE, crate::claims::FEE_PER_KB, crate::claims::DUST, now())?;
                    send(node, p, &i.commit)?;
                    st["note1"] = json!(send_raw(node, p, &i.reveal)?);
                    st["step"] = json!("note1");
                    // The maker fee in the token, whole tokens rounded up: a token send to the operator (its own transfer
                    // note, then the note's coin sent: tokensend's job), started with the lock.
                    let whole = leg["amount"].as_str().and_then(|a| a.parse::<u128>().ok()).unwrap_or(0);
                    if let Some((fee, to)) = whole_fee(o, whole, p) {
                        let key = hex::encode(sk.secret_bytes());
                        match crate::tokensend::t20_send_with(node, p.key, leg["asset"].as_str().unwrap_or(""), &fee.to_string(), &to, true, Some(&key)) {
                            Ok(v) => st["fee_job"] = v["id"].clone(),
                            Err(e) => st["fee_error"] = json!(e),
                        }
                    }
                }
                "note1" if ready("note1") => {
                    let note1 = OutPoint { txid: h256(&st["note1"])?, vout: 0 };
                    let (commit, _) = arcade_wallet::ordwrite::commit_lock(&pk, CTYPE, note.as_bytes());
                    let first = vec![Utxo { outpoint: note1, value: POSTAGE, script: own.clone() }];
                    let w = pay();
                    let tx = build_keys(node, p, &w.keys, first, w.coins, vec![TxOutSpec { value: POSTAGE, script: script.clone() }, TxOutSpec { value: POSTAGE + RESERVE + STEP_FEE, script: commit }], &own)?;
                    st["fund"] = json!(send(node, p, &tx)?);
                    st["step"] = json!("funded");
                }
                "funded" if ready("fund") => {
                    let commit = OutPoint { txid: h256(&st["fund"])?, vout: 1 };
                    let raw = arcade_wallet::ordwrite::reveal(p, &sk, commit, CTYPE, note.as_bytes(), vec![(POSTAGE, script.clone()), (RESERVE, script.clone())], now())?;
                    st["txid"] = json!(send_raw(node, p, &raw)?);
                    st["vout"] = json!(0);
                    st["step"] = json!("locked");
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(())
}

/// The DGB beside a dollar lock's dollars (output `dollars`), for its claim or refund: the largest other coin at the
/// lock. (A dollar output that holds DGB itself is no reserve: a claim can't spend one coin twice.)
fn dd_reserve(tx: &Tx, script: &[u8], dollars: usize) -> Option<(u32, u64)> {
    tx.outputs.iter().enumerate().filter(|(i, o)| *i != dollars && o.value > 0 && o.script_pubkey == script).max_by_key(|(_, o)| o.value).map(|(i, o)| (i as u32, o.value))
}

/// Whether a lock's transaction holds what taking the leg out of it needs: the lock at the output a claim spends, and
/// beside the leg enough of the chain's coin to pay for that claim (an arcade's own lock always does: lock_step).
fn lock_pays(kind: &str, units: u64, least: u64, spec: &Spec, tx: &Tx, vout: usize, script: &[u8]) -> Result<(), String> {
    let at = |i: usize| tx.outputs.get(i).filter(|o| o.script_pubkey == script).map(|o| o.value);
    let here = at(vout).ok_or("that transaction doesn't pay the lock computed here")?;
    if matches!(kind, "ord" | "token20") && here < least {
        return Err(format!("the inscribed coin in the lock holds {here} units: under {least} its claim is never passed on"));
    }
    let short = || Err("the lock doesn't hold enough to pay for taking it".to_string());
    match kind {
        "coin" if here < units.saturating_add(spec.fee) => Err("the lock holds less than agreed".into()),
        "dd" if dd_reserve(tx, script, vout).is_none_or(|(_, v)| v < ddlock::RESERVE) => short(),
        "token" if here < LEDGER_COIN => short(),
        // The inscribed coin is output 0 and the claim's fee output 1, always.
        "ord" | "token20" if vout != 0 => Err("the lock is not the transaction's first output".into()),
        "ord" if at(1).is_none_or(|v| v < spec.reserve) => short(),
        // (A token lock's reserve is RESERVE on every chain.)
        "token20" if at(1).is_none_or(|v| v < spec.reserve.min(RESERVE)) => short(),
        _ => Ok(()),
    }
}

/// Whether a lock's transaction, in a block here, is one its chain's own nodes would take: every input signed for (any kind
/// of coin, any hash type) and no more paid out than goes in (arcade_chaindb::txcheck; see BlockRules::enforced).
/// Ok(false): it can't be told here, so the lock doesn't count.
fn signed(node: &Node, p: &ChainParams, tx: &Tx) -> Result<bool, String> {
    use arcade_chaindb::txcheck::TxCheck;
    if lent(p) || by_height(p) || p.block_rules.is_some_and(|r| r.scripts && r.enforced) && p.value_rules.is_none_or(|v| v.enforced) {
        return Ok(true);
    }
    /// What was found of the transactions looked at, by chain, block and txid: asked every few seconds while a lock waits.
    type Known = HashMap<(u16, u32, Hash256), TxCheck>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
    let Ok(Some((b, _))) = node.chain.tx_location(p, &tx.txid) else { return Ok(false) };
    let Some((_, h, _)) = node.chain.block_at(p, b).ok().flatten() else { return Ok(false) };
    let key = (p.chain_no, b, tx.txid);
    // (Test chains share numbers, and each its own store.)
    let known = if cfg!(test) { None } else { KNOWN.lock().unwrap().as_ref().and_then(|m| m.get(&key).cloned()) };
    let found = match known {
        Some(k) => k,
        None => {
            let k = match p.block_rules.is_some_and(|r| r.scripts) {
                true => node.chain.check_tx(p, tx, b, h).map_err(|e| e.to_string())?,
                false => signatures(node, p, tx, b)?,
            };
            let mut m = KNOWN.lock().unwrap();
            let m = m.get_or_insert_with(HashMap::new);
            // (What can't be told now may be later: not kept.)
            if !matches!(k, TxCheck::Unknown(_)) {
                if m.len() >= 1_000 {
                    m.clear();
                }
                m.insert(key, k.clone());
            }
            k
        }
    };
    match found {
        TxCheck::Good => Ok(true),
        TxCheck::Unknown(_) => Ok(false),
        TxCheck::Bad(e) => Err(format!("the lock's transaction isn't one its chain would take: {e}")),
    }
}

/// The same where the chain's scripts can't be run (Kotia's transactions carry a time its signatures hash): each input by
/// arcade_wallet::verify, which knows the usual kinds of coin; one it doesn't know can't be told.
fn signatures(node: &Node, p: &ChainParams, tx: &Tx, b: u32) -> Result<arcade_chaindb::txcheck::TxCheck, String> {
    use arcade_chaindb::txcheck::TxCheck;
    use arcade_wallet::verify::Refused;
    let coins = node.chain.spent_coins(p, tx, b).map_err(|e| e.to_string())?;
    let read: Option<Vec<Utxo>> = coins.into_iter().zip(&tx.inputs).map(|(c, i)| c.map(|c| Utxo { outpoint: i.prevout, value: c.value, script: c.script })).collect();
    let Some(spent) = read else { return Ok(TxCheck::Unknown("a coin it spends can't be read here".into())) };
    let mut unknown = None;
    for i in 0..spent.len() {
        match arcade_wallet::verify::input(p, tx, &spent, i) {
            Ok(()) => {}
            Err(Refused::Bad(e)) => return Ok(TxCheck::Bad(format!("input {i} isn't signed for: {e}"))),
            Err(Refused::Unknown(e)) => unknown = Some(format!("input {i}: {e}")),
        }
    }
    if let Some(why) = unknown {
        return Ok(TxCheck::Unknown(why));
    }
    let paid: u128 = tx.outputs.iter().map(|o| o.value as u128).sum();
    Ok(if spent.iter().map(|u| u.value as u128).sum::<u128>() < paid { TxCheck::Bad("it pays out more than it spends".into()) } else { TxCheck::Good })
}

/// Whether the other side's lock of `leg` under `spec` is there as agreed, read on this arcade's own copy of the
/// chain: Ok(true) good and mined, Ok(false) not yet, Err wrong (never claimed against).
fn seen(node: &Node, leg: &Value, spec: &Spec, st: &Value) -> Result<bool, String> {
    let p = leg_ok(node, leg)?;
    let kind = leg["kind"].as_str().unwrap_or("");
    let Ok(txid) = h256(&st["txid"]) else { return Ok(false) };
    let Some(tx) = tx_of(node, p, &txid) else { return Ok(false) };
    // Mined under work this arcade checked, not just in a block (a made-up block costs nothing on some chains); on a
    // staked chain under ChainParams::lock_confirms checked staked blocks (6).
    if money_depth(node, p, &txid) < p.lock_confirms() {
        return Ok(false);
    }
    let script = spec.script(kind)?;
    let vout = st["vout"].as_u64().unwrap_or(0) as usize;
    lock_pays(kind, units(leg), least_inscribed(p), spec, &tx, vout, &script)?;
    if !signed(node, p, &tx)? {
        return Ok(false);
    }
    match kind {
        "dd" => {
            let rec = arcade_ledger::digidollar::read(&tx).ok_or("not a DigiDollar transaction")?;
            let cents: i64 = rec.outputs.iter().filter(|o| o.0 as usize == vout).map(|o| o.2).sum();
            if cents != units(leg) as i64 {
                return Err(format!("the dollar lock holds {cents} cents, not {}", units(leg)));
            }
        }
        "token" => {
            let pid: u32 = leg["asset"].as_str().and_then(|a| a.parse().ok()).ok_or("bad property")?;
            let addr = arcade_ledger::address::sender_address_of(&script, p).ok_or("bad lock")?;
            // (Borrowed home: what an arcade keeping its ledger says the lock holds, asked now.)
            let held = crate::walletsvc::send_holdings(node, p, &addr).into_iter().find(|(x, _)| *x == pid).map(|x| x.1).unwrap_or(0);
            if held < units(leg) {
                return Ok(false); // the ledger reads the block after the coins: wait for it
            }
        }
        "ord" => {
            let Some((at, off)) = ord_at(node, p, leg["asset"].as_str().unwrap_or(""), &OutPoint { txid, vout: 0 })? else { return Ok(false) };
            if at != (OutPoint { txid, vout: 0 }) || off != 0 {
                return Err("the inscription is not at the lock's first coin".into());
            }
        }
        "token20" => {
            let note = if lent(p) { lent_note(node, p, &arcade_ledger::ord::iid_str(&arcade_ledger::ord::iid_bytes(&txid, 0)))? } else { arcade_ledger::tokens::note(&node.chain, p.chain_no, &arcade_ledger::ord::iid_bytes(&txid, 0)) };
            let want = arcade_ledger::tokens::num(leg["amount"].as_str().unwrap_or("")).and_then(|n| n.units(18)).map(|u| u.to_string());
            let addr = spec.htlc().address(p);
            let ok = note.as_ref().is_some_and(|n| n["tick"] == leg["asset"].as_str().unwrap_or("").to_lowercase() && n["owner"] == addr.as_str() && n["amt"].as_str().map(String::from) == want);
            if !ok {
                return Ok(false); // the token index may not have read it yet
            }
        }
        _ => {}
    }
    Ok(true)
}

/// The lock's coins, in the order a claim or refund spends them.
fn lock_coins(node: &Node, leg: &Value, st: &Value) -> Result<(Tx, Vec<(OutPoint, u64)>), String> {
    let p = leg_ok(node, leg)?;
    let txid = h256(&st["txid"])?;
    let tx = tx_of(node, p, &txid).ok_or("the lock isn't here")?;
    let vout = st["vout"].as_u64().unwrap_or(0) as u32;
    let mut v = vec![(OutPoint { txid, vout }, tx.outputs.get(vout as usize).ok_or("no lock output")?.value)];
    if matches!(leg["kind"].as_str(), Some("token20" | "ord")) {
        v.push((OutPoint { txid, vout: 1 }, tx.outputs.get(1).ok_or("no reserve")?.value));
    }
    Ok((tx, v))
}

/// Claim (with `secret`) or refund (None) a lock of `leg` with `key` (this side's, [`signer`]): the coins to that key.
fn spend(node: &Node, leg: &Value, spec: &Spec, st: &Value, secret: Option<&[u8]>, o: Option<&Value>, key: &(arcade_wallet::SecretKey, PublicKey)) -> Result<String, String> {
    let p = leg_ok(node, leg)?;
    let (sk, pk) = *key;
    let kind = leg["kind"].as_str().unwrap_or("");
    let (tx, cs) = lock_coins(node, leg, st)?;
    // Built only when the coin is held by exactly the lock computed here (2026-11-10, c3c6e1b3).
    if tx.outputs[cs[0].0.vout as usize].script_pubkey != spec.script(kind)? {
        return Err("that coin is not held by the lock as computed here: nothing sent".into());
    }
    let own = crate::coinsend::key_scripts(p, &pk)[0].1.clone();
    if kind == "dd" {
        let lock = spec.dd()?;
        // An own-key order's dollars go to its payout's DigiDollar address (`payout` names it on this chain as "dd").
        let mine = arcade_wallet::taproot::p2tr_script(&arcade_wallet::taproot::output_key(&pk).ok_or("tweak")?);
        let to = o.and_then(|o| o["own"]["payout_dd"][p.key].as_str()).and_then(|a| crate::ddsvc::dd_script_of(p, a)).unwrap_or(mine);
        let (reserve, _) = dd_reserve(&tx, &lock.script(), cs[0].0.vout as usize).ok_or("no reserve")?;
        let d = Utxo { outpoint: cs[0].0, value: 0, script: lock.script() };
        let r = Utxo { outpoint: OutPoint { txid: tx.txid, vout: reserve }, value: tx.outputs[reserve as usize].value, script: lock.script() };
        let secret: Option<[u8; 32]> = match secret {
            Some(s) => Some(s.try_into().map_err(|_| "a DigiDollar lock's secret is 32 bytes")?),
            None => None,
        };
        let t = ddlock::build_spend(p, &sk, &lock, &d, units(leg) as i64, &r, &to, &arcade_ledger::address::p2wpkh_script(&arcade_ledger::address::hash160(&pk.serialize())), secret.as_ref())?;
        return send_spend(node, p, &t);
    }
    let lock = spec.htlc();
    let outs = match kind {
        "token" => {
            // A ledger send out of the lock: the lock is the sender (input 0), the receiver the last output.
            let pid: u32 = leg["asset"].as_str().and_then(|a| a.parse().ok()).ok_or("bad property")?;
            let mut d = arcade_ledger::extract::MARKER.to_vec();
            d.extend_from_slice(&[0, 0, 0, 0]);
            d.extend_from_slice(&pid.to_be_bytes());
            d.extend_from_slice(&units(leg).to_be_bytes());
            vec![(0, arcade_wallet::tx::op_return(&d)), (htlc::DUST, payout(p, o, p2pkh_of(&pk)))]
        }
        // The inscribed coin whole to this wallet (or the order's payout address) as output 0; the reserve is the fee.
        "token20" | "ord" => vec![(cs[0].1, payout(p, o, p2pkh_of(&pk)))],
        _ => {
            let mut outs = htlc::pay_out_least(&cs, &payout(p, o, own.clone()), spec.fee, spec.dust)?;
            // A maker that gave an inscription pays its fee from the coins it gets, as an output of this claim.
            if secret.is_some() && o.is_some_and(|o| o["give"]["kind"] == "ord") {
                if let Some((fee, to)) = maker_fee(p, o, units(leg), spec.dust) {
                    if outs[0].0 >= fee + spec.dust {
                        outs[0].0 -= fee;
                        outs.push((fee, to));
                    }
                }
            }
            outs
        }
    };
    let raw = match secret {
        Some(s) => htlc::claim(p, &lock, &cs, outs, s, &sk)?,
        None => htlc::refund(p, &lock, &cs, outs, &sk)?,
    };
    send_spend(node, p, &Tx::parse_with(&raw, &p.format).map_err(|e| e.to_string())?)
}

/// What spent the lock, in a block or waiting in the pool: its txid, and the secret if it is a claim (none: a
/// refund). None while the lock is unspent.
/// The secret in what other arcades name as spending a lock, when this arcade's copy of its chain is behind and shows
/// the lock unspent. Only one with the lock's own hash is taken, so a wrong answer changes nothing, and the right one
/// can only help: with it the other lock is claimed. Asked once a minute for each lock.
fn told_secret(node: &Node, leg: &Value, spec: &Spec, st: &Value) -> Option<Vec<u8>> {
    static ASKED: std::sync::Mutex<std::collections::BTreeMap<Hash256, u64>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let p = leg_ok(node, leg).ok()?;
    // (Borrowed: always asked. The one lender that says the lock is unspent may be the only one that says so.)
    if !lent(p) {
        behind(node, p)?;
    }
    let op = OutPoint { txid: h256(&st["txid"]).ok()?, vout: st["vout"].as_u64().unwrap_or(0) as u32 };
    {
        let (mut asked, t) = (ASKED.lock().unwrap(), arcade_app::now());
        asked.retain(|_, at| *at + 60 > t);
        if asked.contains_key(&op.txid) {
            return None;
        }
        asked.insert(op.txid, t);
    }
    crate::borrow::told_spenders(node, p, &op).iter().find_map(|t| secret_in(leg, spec, t, &op))
}
/// The secret a transaction spending the lock `op` shows, if it is the one the lock's hash is of.
fn secret_in(leg: &Value, spec: &Spec, t: &Tx, op: &OutPoint) -> Option<Vec<u8>> {
    t.inputs.iter().filter(|i| i.prevout == *op).find_map(|i| {
        let items: Vec<Vec<u8>> = if leg["kind"] == "dd" { i.witness.clone() } else { htlc::secret_opening(&i.script_sig, &spec.hash).into_iter().collect() };
        items.into_iter().find(|w| <[u8; 32]>::from(Sha256::digest(w)) == spec.hash)
    })
}

/// The chains of a running swap whose copy here is [`behind`], while one of its locks is out: what its owner is told.
fn behind_on(node: &Node, s: &Value) -> Vec<String> {
    if settled(s) || !(s["maker_lock"]["txid"].is_string() || s["taker_lock"]["txid"].is_string()) {
        return Vec::new();
    }
    [&s["order"]["give"], &s["order"]["get"]].into_iter().filter_map(|leg| behind(node, crate::chains::find(leg["chain"].as_str()?)?)).collect()
}
/// Told once for each swap while it lasts, in the arcade's event log (kind "swaps").
fn behind_event(node: &Node, s: &Value) {
    static TOLD: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    let (id, why) = (s["id"].as_str().unwrap_or("").to_string(), behind_on(node, s));
    if why.is_empty() {
        TOLD.lock().unwrap().remove(&id);
    } else if TOLD.lock().unwrap().insert(id) {
        let _ = node.app.event("swaps", &format!("a running swap may need you: {}. Keep this arcade on and connected so it can claim or refund in time", why.join("; ")));
    }
}

fn lock_spend(node: &Node, leg: &Value, spec: &Spec, st: &Value) -> Result<Option<(Hash256, Option<Vec<u8>>)>, String> {
    let p = leg_ok(node, leg)?;
    let txid = h256(&st["txid"])?;
    let op = OutPoint { txid, vout: st["vout"].as_u64().unwrap_or(0) as u32 };
    // Borrowed: a lock a lender calls spent whose spender isn't shown yet is neither unspent (no refund is tried) nor
    // claimed (nothing is claimed without the secret): asked again next round.
    let found = if lent(p) { crate::borrow::spender_of(node, p, &op) } else { Ok(spender(node, p, &op)) };
    if let Ok(Some(t)) = &found {
        let secret = secret_in(leg, spec, t, &op);
        if secret.is_some() || !lent(p) || depth(node, p, &t.txid) >= 1 {
            return Ok(Some((t.txid, secret)));
        }
    }
    // A waiting transaction a lender pushed is nobody's word for a spend, but the lock's secret in it is the secret.
    if lent(p) {
        if let Some(x) = crate::borrow::pool_txs(p).iter().find_map(|t| Some((t.txid, Some(secret_in(leg, spec, t, &op)?)))) {
            return Ok(Some(x));
        }
    }
    Ok(found?.map(|t| (t.txid, None)))
}

/// [`lock_spend`] of this side's own lock (`lock`, whose refund this side alone can sign), for deciding on that refund.
/// Only a spend that counts is one: with the secret, in a block, or this side's own refund on its way. Anything else
/// that says it spends the lock can't, so the lock is unspent. And once the lock's time is up, lenders of a borrowed
/// chain that call it spent and can't show by what don't keep the refund from being tried (every
/// [`RESEND_SECS`]): the network refuses it if they were right.
fn own_lock_spend(node: &Node, s: &mut Value, leg: &Value, spec: &Spec, lock: &str) -> Result<Option<(Hash256, Option<Vec<u8>>)>, String> {
    let p = leg_ok(node, leg)?;
    match lock_spend(node, leg, spec, &s[lock]) {
        Ok(Some((txid, None))) if s["refund_tx"].as_str() != Some(txid.to_hex().as_str()) && depth(node, p, &txid) == 0 => Ok(None),
        Err(e) => match told_secret(node, leg, spec, &s[lock]) {
            Some(x) => Ok(Some((Hash256::ZERO, Some(x)))),
            None if lent(p) && s["step"] != "refunded" && ended(node, p, spec.time) && resend_due(s) => {
                s["refund_at"] = json!(arcade_app::now());
                s["last"] = json!(e);
                Ok(None)
            }
            None => Err(e),
        },
        x => x,
    }
}

// ---------------- orders, the maker's answers ----------------

/// Whether the maker's lock of `give` takes only a 32-byte secret: everywhere but the ARCADE chain before its rules
/// version 7 (no OP_SIZE in its script until then), judged for the chain's next block here.
fn sized_on(node: &Node, give: &Value) -> bool {
    leg_ok(node, give).is_ok_and(|p| sizes(p, tip_height(node, p) as u64 + 1))
}

/// Whether a lock on `p` in the block at `height` may take a 32-byte secret only (OP_SIZE 32 OP_EQUALVERIFY): any
/// chain but the ARCADE chain, and the ARCADE chain from rules version 7 by the schedule this arcade follows.
fn sizes(p: &ChainParams, height: u64) -> bool {
    if !by_height(p) {
        return true;
    }
    let net = crate::arcsvc::svc_net().filter(|n| n.key == p.key).or(match p.key {
        "arc" => Some(arcade_arc::params::MAINNET),
        "arctest" => Some(arcade_arc::params::TESTNET),
        _ => None,
    });
    net.is_some_and(|n| arcade_arc::params::rules_v7(&n, height))
}

/// A pair the maker can't be stranded in: the taker makes the secret, and a lock of the maker's that takes any
/// length (the ARCADE chain's before rules version 7) can't be paired with one of the taker's that takes 32 bytes only
/// (DigiDollars).
fn pair_ok(node: &Node, give: &Value, get_leg: &Value) -> Result<(), String> {
    unsized_pair(sized_on(node, give), get_leg)?;
    confirmable(node, give)?;
    confirmable(node, get_leg)
}

/// [`pair_ok`]'s refusal: the maker's lock takes any length (`sized` false) and the taker's is a DigiDollar lock.
fn unsized_pair(sized: bool, get_leg: &Value) -> Result<(), String> {
    if !sized && get_leg["kind"] == "dd" {
        return Err("an ARCADE coin leg can't be swapped for DigiDollars yet".into());
    }
    Ok(())
}

/// The form of the maker's lock in a swap whose taker says what its quote gave (`said`, None from a taker that doesn't
/// say): what this arcade would quote now, unless the ARCADE chain's rules version 7 began between the quote and now
/// (the unsized form the quote gave still holds there, when the taker's leg isn't DigiDollars). A sized ARCADE lock
/// before version 7 is never made: the chain would refuse its claim.
fn maker_form(node: &Node, give: &Value, get_leg: &Value, said: Option<bool>) -> Result<bool, String> {
    let now = sized_on(node, give);
    match said {
        None => Ok(now),
        Some(s) if s == now => Ok(s),
        Some(false) if leg_ok(node, give).is_ok_and(by_height) => unsized_pair(false, get_leg).map(|_| false),
        Some(_) => Err("the lock form quoted (a 32-byte secret only, or any length) isn't the one this arcade makes now: take the order again".into()),
    }
}

/// Place an order: give `give`, get `get` (whole, one fill). `opts` (all optional): `key` {chain: 32-byte secret hex}
/// and `payout` {chain: address}, an order run with its own key for somebody else, its result paid to them (the
/// website's delegated orders; kept here, never in what is shared); `maker_fee` {bps (at most 500), to: {chain:
/// address}}, the maker's operator's fee, paid in what the maker gives.
pub fn place(node: &Node, give: &Value, get_leg: &Value, opts: &Value) -> Result<Value, String> {
    let gp = leg_ok(node, give)?;
    let wp = leg_ok(node, get_leg)?;
    fee_rule_ok(give)?;
    fee_rule_ok(get_leg)?;
    coin_leg_ok(give)?;
    coin_leg_ok(get_leg)?;
    pair_ok(node, give, get_leg)?;
    ord_alone(node, give, opts["key"].is_object().then(|| json!({"own": {"keys": opts["key"]}})).as_ref(), &node.app.active_account())?;
    let id = arcade_mesh::random::hex(8);
    // The account placing it: its keys and coins run the order whichever account is active later.
    let mut o = json!({"id": id, "give": give, "get": get_leg, "status": "open", "created": arcade_app::now(), "node": node.id_hex(),
                       "account": node.app.active_account()});
    // Kept with each chain by its key, whatever name the order came with.
    canon_legs(&mut o);
    if opts["key"].is_object() || opts["payout"].is_object() {
        for p in [gp, wp] {
            let k = opts["key"][p.key].as_str().ok_or_else(|| format!("an order with its own key names its key on {}", p.name))?;
            let b = hex::decode(k).map_err(|_| "an order's key is 32 bytes of hex")?;
            arcade_wallet::SecretKey::from_slice(&b).map_err(|_| "an order's key is not a key")?;
            let a = opts["payout"][p.key].as_str().ok_or_else(|| format!("an order with its own key names where its {} goes", p.name))?;
            crate::coinsend::pay_script(p, a)?;
        }
        // DigiDollars come out to a DigiDollar address: `payout_dd` {chain: DD... / TD...} for a DD leg's chain.
        for (leg, p) in [(give, gp), (get_leg, wp)] {
            if leg["kind"] == "dd" {
                let a = opts["payout_dd"][p.key].as_str().ok_or("an order with its own key that gets or gives DigiDollars names its DigiDollar payout address")?;
                crate::ddsvc::dd_script_of(p, a).ok_or_else(|| format!("{a} is not a DigiDollar address on {}", p.name))?;
            }
        }
        o["own"] = json!({"keys": opts["key"], "payout": opts["payout"], "payout_dd": opts["payout_dd"]});
    }
    if opts["maker_fee"].is_object() {
        let bps = opts["maker_fee"]["bps"].as_u64().ok_or("a maker fee names its bps")?;
        if bps > MAX_FEE_BPS {
            return Err("a maker fee is at most 5%".into());
        }
        // Paid on the chain of what the maker gives (for an inscription given, of the coins it gets).
        let fp = if give["kind"] == "ord" { wp } else { gp };
        let a = opts["maker_fee"]["to"][fp.key].as_str().ok_or_else(|| format!("a maker fee names its address on {}", fp.name))?;
        // A DigiDollar fee goes to a DigiDollar address, which the DD send checks; any other to a coin address.
        if give["kind"] != "dd" {
            crate::coinsend::pay_script(fp, a)?;
        }
        o["maker_fee"] = json!({"bps": bps, "to": opts["maker_fee"]["to"]});
    }
    put(node, "sorder", &o);
    Ok(public_order(&o))
}

/// Give back an open order placed with its own key (`swap.release`): cancelled, and its key and payout addresses
/// forgotten here. One being taken is refused: its swap finishes or refunds by itself.
pub fn release(node: &Node, id: &str) -> Result<Value, String> {
    let mut o = get(node, "sorder", id).ok_or("no such order here")?;
    if o["status"] != "open" {
        return Err(format!("that order is {}: a running swap finishes or refunds by itself", o["status"].as_str().unwrap_or("closed")));
    }
    // What the order's key holds goes back to the payout addresses first (the website's visitor gave it to this key to
    // place the order): an inscription given, whole and first; an arcade token given, by a ledger send; then the coins.
    let mut back = Vec::new();
    if o["own"].is_object() {
        o["status"] = json!("releasing");
        put(node, "sorder", &o);
        for leg in [o["give"].clone(), o["get"].clone()] {
            let p = leg_ok(node, &leg)?;
            if back.iter().any(|b: &Value| b["chain"] == p.key) {
                continue;
            }
            match sweep(node, p, &o, if leg == o["give"] { Some(&leg) } else { None }) {
                Ok(txids) => back.push(json!({"chain": p.key, "txids": txids})),
                Err(e) => back.push(json!({"chain": p.key, "error": e})),
            }
        }
    }
    o["status"] = json!("released");
    o["returned"] = json!(back);
    if let Some(m) = o.as_object_mut() {
        m.remove("own");
    }
    put(node, "sorder", &o);
    Ok(o)
}

/// Everything an own-key order's key holds on `p` back to its payout address there: `give` is the order's own leg on
/// that chain (its inscription or arcade token first), then every coin. The txids sent.
fn sweep(node: &Node, p: &'static ChainParams, o: &Value, give: Option<&Value>) -> Result<Vec<String>, String> {
    let (sk, pk) = key_of(node, p, Some(o), &order_account(node, o))?;
    let own = crate::coinsend::key_scripts(p, &pk)[0].1.clone();
    let to = payout(p, Some(o), own.clone());
    if to == own {
        return Err("no payout address to send it back to".into());
    }
    let mut sent = Vec::new();
    match give.and_then(|g| g["kind"].as_str()) {
        Some("ord") => {
            let id = give.unwrap()["asset"].as_str().unwrap_or("");
            if let Ok(coin) = own_ord_coin(node, p, &pk, id) {
                let value = coin.value;
                let fee_coins: Vec<Utxo> = coins(node, p, &pk).into_iter().filter(|u| u.outpoint != coin.outpoint).collect();
                let tx = build(node, p, &sk, vec![coin], fee_coins, vec![TxOutSpec { value, script: to.clone() }], &to)?;
                sent.push(send(node, p, &tx)?);
                return Ok(sent); // its fee coins went with it, change to the payout address
            }
        }
        Some("dd") => {
            // The dollars back to the payout's DigiDollar address by a DD send from the key (its DGB pays the fee and its
            // change comes back to the key, swept with the coins after).
            let a = o["own"]["payout_dd"][p.key].as_str().ok_or("no DigiDollar payout address")?;
            let cents: i64 = crate::ddsvc::coins_of(node, Some(p.key), &hex::encode(pk.serialize()))?["cents"].as_i64().unwrap_or(0);
            if cents > 0 {
                let v = crate::ddsvc::send_with(node, Some(p.key), a, cents, true, Some(&sk))?;
                sent.push(v["txid"].as_str().unwrap_or("").to_string());
            }
            // Then the key's DGB (what the DD send didn't spend) with the coins below.
        }
        Some("token20") => {
            // The tokens back by a token send from the key (a transfer note, then its coin: tokensend's job, which pays
            // its fees from the key's coins, so those stay with it here).
            let g = give.unwrap();
            let tick = g["asset"].as_str().unwrap_or("");
            let addr = arcade_ledger::address::address_of(&own, p).ok_or("no address")?;
            let held = crate::explorer::handle(node, "explorer.address", &json!({"chain": p.key, "address": addr})).map_err(|e| e.to_string())?;
            let dec = crate::explorer::handle(node, "explorer.token", &json!({"chain": p.key, "tick": tick})).ok().and_then(|v| v["dec"].as_u64()).unwrap_or(18) as u32;
            let row = held["tokens"].as_array().into_iter().flatten().find(|t| t["tick"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(tick)));
            let big = |k: &str| row.and_then(|t| t[k].as_str()).and_then(|x| x.parse::<u128>().ok()).unwrap_or(0);
            let whole = big("overall").saturating_sub(big("transferable")) / 10u128.pow(dec);
            if whole > 0 {
                let a = arcade_ledger::address::address_of(&to, p).ok_or("bad payout")?;
                let v = crate::tokensend::t20_send_with(node, p.key, tick, &whole.to_string(), &a, true, o["own"]["keys"][p.key].as_str())?;
                sent.push(v["note_tx"].as_str().unwrap_or("").to_string());
            }
            return Ok(sent);
        }
        Some("token") => {
            let g = give.unwrap();
            let pid: u32 = g["asset"].as_str().and_then(|a| a.parse().ok()).ok_or("bad property")?;
            let addr = arcade_ledger::address::address_of(&own, p).ok_or("no address")?;
            let held = crate::walletsvc::send_holdings(node, p, &addr).into_iter().find(|(x, _)| *x == pid).map(|x| x.1).unwrap_or(0);
            if held > 0 {
                let mut payload = vec![0, 0, 0, 0];
                payload.extend_from_slice(&pid.to_be_bytes());
                payload.extend_from_slice(&held.to_be_bytes());
                let t = arcade_wallet::tx::build_arcade(p, &payload, vec![TxOutSpec { value: LEDGER_COIN, script: to.clone() }], &sk, &coins(node, p, &pk), crate::claims::FEE_PER_KB, crate::claims::DUST, now()).map_err(|e| e.to_string())?;
                sent.push(send(node, p, &t)?);
            }
        }
        _ => {}
    }
    let left = coins(node, p, &pk);
    if !left.is_empty() {
        let tx = build(node, p, &sk, left, vec![], vec![], &to)?;
        sent.push(send(node, p, &tx)?);
    }
    Ok(sent)
}

/// Take back an open order of this arcade's (a running swap finishes or refunds by itself).
pub fn cancel(node: &Node, id: &str) -> Result<Value, String> {
    let mut o = get(node, "sorder", id).filter(|o| o["status"] == "open").ok_or("that is not an open swap order of this arcade's")?;
    o["status"] = json!("cancelled");
    put(node, "sorder", &o);
    Ok(public_order(&o))
}

/// This arcade's own open orders.
pub fn own_orders(node: &Node) -> Vec<Value> {
    list(node, "sorder").into_iter().filter(|o| o["status"] == "open").map(|o| public_order(&o)).collect()
}

/// As [`own_orders`], each with the account that placed it ("" = this arcade's own wallet; [`order_account`]) and
/// venue "swap": for the Swap app's My orders, which lists every account's and filters them.
pub fn own_orders_all(node: &Node) -> Vec<Value> {
    list(node, "sorder")
        .into_iter()
        .filter(|o| o["status"] == "open")
        .map(|o| {
            let mut v = public_order(&o);
            v["account"] = json!(order_account(node, &o));
            v["venue"] = json!("swap");
            v
        })
        .collect()
}

/// Linked arcades' open orders as each last answered: peer -> (when, orders).
static PEER_BOOKS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, (u32, Vec<Value>)>>> =
    std::sync::LazyLock::new(Default::default);
/// Peers asked now (an ask waits up to 30 s): never two asks of one peer at once.
static ASKING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);
/// How long the book waits for linked arcades before answering with what it has.
const BOOK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// A peer's last answer is shown this long while it doesn't answer again.
const BOOK_KEEP: u32 = 600;

/// The open swap orders here and on every linked arcade. Linked arcades are asked all at once and
/// the book answers within BOOK_WAIT with each one's newest answer: one asked in turn, each up to
/// 30 s, held a page's book for minutes on an arcade with a dozen links (some never answer).
pub fn book(node: &Node) -> Vec<Value> {
    let mut all: Vec<Value> = list(node, "sorder").into_iter().filter(|o| o["status"] == "open").map(|o| public_order(&o)).collect();
    let peers = crate::shares::linked_ids(node);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let mut asked = 0;
    for peer in &peers {
        if !ASKING.lock().unwrap().insert(peer.clone()) {
            continue;
        }
        asked += 1;
        let (peer, tx, net) = (peer.clone(), tx.clone(), node.params.net);
        std::thread::spawn(move || {
            let q = json!({"what": "mk", "net": net, "arg": json!({"op": "sbook", "chain": "dgbtest"}).to_string()});
            if let Ok(a) = crate::shares::ask_linked(&peer, q) {
                PEER_BOOKS.lock().unwrap().insert(peer.clone(), (now(), a["orders"].as_array().cloned().unwrap_or_default()));
            }
            ASKING.lock().unwrap().remove(&peer);
            let _ = tx.send(());
        });
    }
    drop(tx);
    let until = std::time::Instant::now() + BOOK_WAIT;
    for _ in 0..asked {
        if rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now())).is_err() {
            break;
        }
    }
    let books = PEER_BOOKS.lock().unwrap();
    for peer in &peers {
        if let Some((_, orders)) = books.get(peer).filter(|(at, _)| now().saturating_sub(*at) <= BOOK_KEEP) {
            for o in orders {
                let mut o = o.clone();
                o["node"] = json!(peer);
                // An older arcade's order may name a chain by its mesh name.
                canon_legs(&mut o);
                all.push(o);
            }
        }
    }
    all
}

fn keys_for(node: &Node, legs: &[&Value], o: Option<&Value>, account: &str) -> Result<Value, String> {
    let mut m = serde_json::Map::new();
    for leg in legs {
        let p = leg_ok(node, leg)?;
        m.insert(p.key.to_string(), json!(hex::encode(key_of(node, p, o, account)?.1.serialize())));
    }
    Ok(Value::Object(m))
}

/// The keys the other side names for a swap of `o`, one for each leg's chain: compressed public keys, the only form
/// every arcade makes. Another form can lock and spend all the same, and a lock with it was not read back here.
fn keys_ok(o: &Value, keys: &Value) -> Result<(), String> {
    for leg in [&o["give"], &o["get"]] {
        let ch = leg["chain"].as_str().unwrap_or("");
        if !keys[ch].as_str().and_then(|k| hex::decode(k).ok()).is_some_and(|k| htlc::key_ok(&k)) {
            return Err(format!("the other side's key on {ch} is not a compressed public key: nothing was locked"));
        }
    }
    Ok(())
}

/// The arcade a taker name belongs to: the name itself, or the part before ':' (a website's visitor, `outside`).
fn peer_of(who: &str) -> &str {
    who.split(':').next().unwrap_or("")
}

/// Hold open order `o` for taker `who`, asked by arcade `peer` (from the link, never the question's word): one taker
/// at a time, a hold never stretched by asking again, at most HOLDS_PER_PEER orders per arcade at once, and an arcade
/// whose hold ran out without a lock waits HOLD_SECS before holding that order again.
fn hold(node: &Node, o: &mut Value, peer: &str, who: &str) -> Result<(), String> {
    if peer.is_empty() || peer_of(who) != peer {
        return Err("a taker asks for itself (or for its own website's visitors)".into());
    }
    let t = now();
    let held = o["held_by"].as_str().unwrap_or("").to_string();
    let until = o["held_until"].as_u64().unwrap_or(0) as u32;
    if until > t {
        if held == who {
            return Ok(()); // the same taker asking again: the hold it has, no longer
        }
        if !held.is_empty() {
            return Err("somebody is taking that order right now; it comes back if they don't lock in time".into());
        }
    } else if !held.is_empty() && peer_of(&held) == peer && t < until + HOLD_SECS {
        return Err(format!("your hold on that order ran out without a lock; it is open to others for {} more minutes", (until + HOLD_SECS - t).div_ceil(60)));
    }
    let gone = o["let_go_until"].as_u64().unwrap_or(0) as u32;
    if o["let_go_by"].as_str() == Some(peer) && t < gone {
        return Err(format!("your arcade let go of that order just now; ask again in {} minutes", (gone - t).div_ceil(60).max(1)));
    }
    let id = o["id"].as_str().unwrap_or("");
    let holding = list(node, "sorder").iter().filter(|x| x["id"] != id && x["status"] == "open" && x["held_until"].as_u64().unwrap_or(0) as u32 > t && x["held_by"].as_str().is_some_and(|h| peer_of(h) == peer)).count();
    if holding >= HOLDS_PER_PEER {
        return Err(format!("your arcade holds {holding} orders here already: lock one or let it go first"));
    }
    o["held_by"] = json!(who);
    o["held_until"] = json!(t + HOLD_SECS);
    Ok(())
}

/// A swap question from arcade `peer` (the link's node id; this arcade's own for its own asks).
pub fn answer(node: &Node, peer: &str, q: &Value) -> Result<Value, String> {
    match q["op"].as_str().unwrap_or("") {
        "sbook" => Ok(json!({"orders": list(node, "sorder").into_iter().filter(|o| o["status"] == "open").map(|o| {
            let mut o = public_order(&o);
            o["taking"] = json!(o["held_until"].as_u64().unwrap_or(0) as u32 > now());
            o
        }).collect::<Vec<_>>()})),
        "squote" => {
            // One taker at a time (Martin, 2026-11-11: an order must never be filled by two at once): the order is
            // held for the taker asking now, before anybody locks anything; another taker is told it is being taken.
            let mut o = get(node, "sorder", q["order"].as_str().unwrap_or("")).filter(|o| o["status"] == "open").ok_or("that order is not open")?;
            // An order placed before swaps asked for the chain's fee rule: refused before anybody locks.
            fee_rule_ok(&o["give"])?;
            fee_rule_ok(&o["get"])?;
            coin_leg_ok(&o["give"])?;
            coin_leg_ok(&o["get"])?;
            // The fee each lock holds for its claim, on a chain where that isn't the fixed 0.01 coin: named here and
            // echoed by the taker. A taker that doesn't say it reads the term ("spend": true) is older than
            // v0.1.208 and would lock and check 0.01 coin: refused here, before anybody locks.
            let spend = spend_term(node, &o, None)?;
            if spend.as_object().is_some_and(|m| !m.is_empty()) && q["spend"] != true {
                return Err("this order locks on a chain where each lock holds the chain's own fee for its claim, which takes an arcade on v0.1.208 or later. Nothing was locked".into());
            }
            // (Borrowed: asked when it was placed and again at the lock; a quote doesn't wait for other arcades.)
            if !o["give"]["chain"].as_str().and_then(crate::chains::find).is_some_and(lent) {
                ord_alone(node, &o["give"], Some(&o), &order_account(node, &o))?;
            }
            hold(node, &mut o, peer, q["taker"].as_str().unwrap_or(""))?;
            put(node, "sorder", &o);
            pair_ok(node, &o["give"], &o["get"])?;
            // "sized": this maker's lock takes only a 32-byte secret (an older taker doesn't know to look for it:
            // it never finds this side's lock, and both sides refund).
            Ok(json!({"order": public_order(&o), "maker_keys": keys_for(node, &[&o["give"], &o["get"]], Some(&o), &order_account(node, &o))?, "maker_secs": maker_secs(), "sized": sized_on(node, &o["give"]), "spend": spend}))
        }
        // The taker it is held for lets go (its own lock step failed before anything was sent): open to others now,
        // and to this arcade again after LETGO_SECS, not the HOLD_SECS wait of a hold that ran out.
        "sletgo" => {
            let who = q["taker"].as_str().unwrap_or("");
            if who.is_empty() || peer_of(who) != peer {
                return Err("a taker lets go of its own hold only".into());
            }
            let mut o = get(node, "sorder", q["order"].as_str().unwrap_or("")).filter(|o| o["status"] == "open").ok_or("that order is not open")?;
            if o["held_by"].as_str() != Some(who) || o["held_until"].as_u64().unwrap_or(0) as u32 <= now() {
                return Ok(json!({"held": false}));
            }
            o["held_by"] = json!("");
            o["held_until"] = json!(0);
            o["let_go_by"] = json!(peer);
            o["let_go_until"] = json!(now() + LETGO_SECS);
            put(node, "sorder", &o);
            Ok(json!({"held": false, "let_go": true}))
        }
        "slocked" => {
            // A taker tells of its own lock only (or its own website's visitors').
            if peer_of(q["taker"].as_str().unwrap_or("")) != peer {
                return Err("a taker tells of its own lock only".into());
            }
            maker_begin(node, q)
        }
        "sstatus" => {
            let s = get(node, "swap", q["hash"].as_str().unwrap_or("")).ok_or("no such swap here")?;
            let step = if s["step"] == "claiming" { json!("claimed") } else { s["step"].clone() };
            Ok(json!({"step": step, "maker_lock": s["maker_lock"], "last": s["last"]}))
        }
        _ => Err("unknown swap question".into()),
    }
}

/// Both locks' terms for a swap record.
fn specs(s: &Value) -> Result<(Spec, Spec), String> {
    let hash: [u8; 32] = hex::decode(s["id"].as_str().unwrap_or("")).ok().and_then(|b| b.try_into().ok()).ok_or("bad id")?;
    let k = |who: &str, leg: &str| -> Result<Vec<u8>, String> {
        let ch = s["order"][leg]["chain"].as_str().unwrap_or("");
        hex::decode(s[who][ch].as_str().unwrap_or("")).map_err(|_| format!("no {who} key on {ch}"))
    };
    // The taker locks the order's `get`: the maker claims it. The maker locks `give`: the taker claims it.
    // A lock on the ARCADE chain ends at its height, any other at its clock time.
    let end = |leg: &str, clock: &str, height: &str| {
        let h = crate::chains::find(s["order"][leg]["chain"].as_str().unwrap_or("")).is_some_and(by_height);
        s[if h { height } else { clock }].as_u64().unwrap_or(0) as u32
    };
    // The swap's own fee term on a chain it names one for (spend_term); the fixed 0.01 coin everywhere else, and for
    // a swap begun before v0.1.208 on any chain.
    let fees = |leg: &str| {
        let ch = s["order"][leg]["chain"].as_str().unwrap_or("");
        match (s["spend"][ch].as_u64(), crate::chains::find(ch)) {
            (Some(f), Some(p)) => {
                let dust = crate::coinsend::fee_policy(p).dust;
                (f, dust, (2 * f).max(dust))
            }
            _ => (htlc::SPEND_FEE, htlc::DUST, RESERVE),
        }
    };
    let ((tf, td, tr), (mf, md, mr)) = (fees("get"), fees("give"));
    let taker = Spec { hash, claimer: k("maker_keys", "get")?, refunder: k("taker_keys", "get")?, time: end("get", "taker_time", "taker_height"), sized: false, fee: tf, dust: td, reserve: tr };
    let maker = Spec { hash, claimer: k("taker_keys", "give")?, refunder: k("maker_keys", "give")?, time: end("give", "maker_time", "maker_height"), sized: s["sized"] == true, fee: mf, dust: md, reserve: mr };
    Ok((taker, maker))
}

/// The taker's lock is there: check it on this arcade's copy, then start locking the maker's leg.
fn maker_begin(node: &Node, q: &Value) -> Result<Value, String> {
    let id = q["hash"].as_str().unwrap_or("");
    if let Some(s) = get(node, "swap", id) {
        return Ok(json!({"step": s["step"]}));
    }
    let mut o = get(node, "sorder", q["order"].as_str().unwrap_or("")).filter(|o| o["status"] == "open").ok_or("that order is not open")?;
    // Only the taker it is held for; a hold that lapsed is taken back only if nobody else holds it now.
    let held = o["held_by"].as_str().unwrap_or("");
    if held != q["taker"].as_str().unwrap_or("") && (!held.is_empty() && o["held_until"].as_u64().unwrap_or(0) as u32 > now()) {
        return Err("that order is held for somebody else".into());
    }
    pair_ok(node, &o["give"], &o["get"])?;
    fee_rule_ok(&o["give"])?;
    fee_rule_ok(&o["get"])?;
    keys_ok(&o, &q["taker_keys"])?;
    let sized = maker_form(node, &o["give"], &o["get"], q["sized"].as_bool())?;
    let taker_time = q["taker_time"].as_u64().ok_or("give the lock time")? as u32;
    if taker_time < now() + maker_secs() * 3 / 2 {
        return Err("that lock ends too soon".into());
    }
    // The swap belongs to the order's account: every later lock, claim and refund signs with its keys.
    let account = order_account(node, &o);
    let mut s = json!({"id": id, "role": "maker", "order": public_order(&o), "peer": q["taker"], "maker_keys": keys_for(node, &[&o["give"], &o["get"]], Some(&o), &account)?, "account": account,
                       "taker_keys": q["taker_keys"], "taker_time": taker_time, "maker_time": now() + maker_secs(),
                       "taker_lock": q["taker_lock"], "maker_lock": {"step": "start"}, "step": "locking", "at": arcade_app::now(),
                       "sized": sized});
    // The fee term the taker locked by: this maker's quote, echoed (spend_term checks it; none where every fee is fixed).
    // Another number than the quote's is refused: a lower one would be this side's claim's fee, a higher one more of
    // this side's coins in its own lock.
    s["spend"] = spend_term(node, &o, Some(&q["spend"]))?;
    if s["spend"] != spend_term(node, &o, None)? {
        return Err("the claim fee named is not the one this order was quoted with".into());
    }
    // On the ARCADE chain: the taker's height must last 3 times the order's time even with blocks twice as fast as
    // lately; this side's own lock ends at the height of 1 time (see by_height).
    let gp = leg_ok(node, &o["get"])?;
    if by_height(gp) {
        let h = q["taker_height"].as_u64().ok_or("give the lock height")? as u32;
        if h < tip_height(node, gp) + (3 * maker_secs()).div_ceil(block_secs(node, gp)) {
            return Err("that lock ends too soon".into());
        }
        s["taker_height"] = json!(h);
    }
    let gv = leg_ok(node, &o["give"])?;
    if by_height(gv) {
        // This side's lock ends by blocks and the taker's by the clock: the taker's must last 3 times the order's time
        // from now (an honest one makes it 4), so a slow stretch of ARCADE blocks can't open the taker's refund while
        // this side's lock still takes the secret.
        if !by_height(gp) && taker_time < now() + 3 * maker_secs() {
            return Err("that lock ends too soon".into());
        }
        s["maker_height"] = json!(height_for(node, gv, maker_secs()));
    } else if !by_height(gp) {
        // Both by the clock: the taker's refund must open well after this side's, however its chain's miners set their
        // blocks' times.
        let gap = lock_gap(median_time(node, gp), median_time(node, gv));
        s["maker_time"] = json!(maker_end(now(), taker_time, gap).ok_or("that lock ends too soon")?);
    }
    let (tspec, _) = specs(&s)?;
    match seen(node, &o["get"], &tspec, &s["taker_lock"]) {
        Ok(true) => {}
        Ok(false) => return Err("wait: the taker's lock is not mined (or read) here yet".into()),
        Err(e) => return Err(e),
    }
    if lock_spend(node, &o["get"], &tspec, &s["taker_lock"])?.is_some() {
        return Err("the taker's lock is spent already: nothing is locked against it".into());
    }
    o["status"] = json!("taken");
    put(node, "sorder", &o);
    s["order"] = public_order(&o);
    put(node, "swap", &s);
    Ok(json!({"step": "locking"}))
}

// ---------------- the taker ----------------

fn ask(node: &Node, peer: &str, q: Value) -> Result<Value, String> {
    if peer == node.id_hex() {
        return answer(node, peer, &q);
    }
    crate::shares::ask_linked(peer, json!({"what": "mk", "net": node.params.net, "arg": q.to_string()}))
}

/// The least lock time a quote may ask of a taker outside this arcade (the website's visitor).
const OUTSIDE_SECS_LEAST: u64 = 30 * 60;

/// The maker's lock time a quote asks for (`maker_secs`; 4 h when it names none), refused outside `least` to
/// [`MAKER_SECS_MAX`].
fn quote_secs(quote: &Value, least: u64) -> Result<u32, String> {
    match quote["maker_secs"].as_u64() {
        None => Ok(4 * 3600),
        Some(v) if (least..=MAKER_SECS_MAX).contains(&v) => Ok(v as u32),
        Some(v) if v < least => Err(format!("the maker asks for a {v} s lock (at least {least} s): nothing was locked")),
        Some(v) => Err(format!("the maker asks for a {} h lock (at most {} h): nothing was locked", v / 3600, MAKER_SECS_MAX / 3600)),
    }
}

/// Take an order whole: make the secret, start locking the order's `get` leg; the rest runs by itself.
/// `shown`: the order's legs as the person saw them ({give, get}); the maker's terms now must be exactly those, or
/// nothing is locked (a maker can't swap in other terms between the card and the Approve).
pub fn take(node: &Node, maker: &str, order: &str, shown: Option<&Value>) -> Result<Value, String> {
    let quote = ask(node, maker, json!({"op": "squote", "chain": "dgbtest", "order": order, "taker": node.id_hex(), "spend": true}))?;
    // Stopped before anything is locked: the hold is let go, so a retry (or another taker) needn't wait it out.
    take_quoted(node, maker, shown, &quote).inspect_err(|_| {
        let _ = ask(node, maker, json!({"op": "sletgo", "chain": "dgbtest", "order": order, "taker": node.id_hex()}));
    })
}

fn take_quoted(node: &Node, maker: &str, shown: Option<&Value>, quote: &Value) -> Result<Value, String> {
    let o = quote["order"].clone();
    if let Some(sh) = shown {
        if !same_terms(&o, sh) {
            return Err("that order's terms changed since you saw them: nothing was locked".into());
        }
    }
    // An older maker's order on a chain where a lock's fixed 0.01 fee is not the chain's own: nothing is locked.
    fee_rule_ok(&o["give"])?;
    fee_rule_ok(&o["get"])?;
    coin_leg_ok(&o["give"])?;
    coin_leg_ok(&o["get"])?;
    // The fee each lock holds for its claim where it isn't the fixed 0.01 coin, as the maker's quote names it: an
    // older maker names none (it would lock and check 0.01 coin), and nothing is locked.
    let spend = spend_term(node, &o, Some(&quote["spend"]))?;
    confirmable(node, &o["give"])?;
    confirmable(node, &o["get"])?;
    // A maker's ARCADE lock that takes a 32-byte secret only is claimed from rules version 7 (OP_SIZE): before it, as
    // this arcade follows the chain, the claim would be refused, so nothing is locked.
    let gv = leg_ok(node, &o["give"])?;
    if quote["sized"] == true && !sizes(gv, tip_height(node, gv) as u64 + 1) {
        return Err("the maker's ARCADE lock needs ARCADE rules version 7 (OP_SIZE), which this arcade doesn't see started yet: nothing was locked".into());
    }
    ord_alone(node, &o["get"], None, &node.app.active_account())?;
    let secret: [u8; 32] = arcade_mesh::random::bytes();
    let id = hex::encode(Sha256::digest(secret));
    let secs = quote_secs(quote, 1)?;
    keys_ok(&o, &quote["maker_keys"])?;
    let f = taker_factor(&o);
    // The swap belongs to the account taking it now: every later lock, claim and refund signs with its keys.
    let account = node.app.active_account();
    let mut s = json!({"id": id, "role": "taker", "order": o, "peer": maker, "secret": hex::encode(secret), "maker_keys": quote["maker_keys"],
                   "taker_keys": keys_for(node, &[&o["give"], &o["get"]], None, &account)?, "account": account, "taker_time": now() + f * secs,
                   "taker_lock": {"step": "start"}, "step": "locking", "at": arcade_app::now(), "sized": quote["sized"] == true, "spend": spend});
    let gp = leg_ok(node, &o["get"])?;
    if by_height(gp) {
        s["taker_height"] = json!(height_for(node, gp, f * secs));
    } else if !by_height(gv) {
        s["taker_time"] = json!(now() + taker_secs(secs, lock_gap(median_time(node, gp), median_time(node, gv))));
    }
    put(node, "swap", &s);
    Ok(public(&s))
}

/// A taker outside this arcade (the website's visitor, whose browser holds the keys and signs every lock, claim and
/// refund; docs/MARKETPLACE-PLAN.md in arcade-site): this arcade only carries the questions to the maker's arcade,
/// under a taker name of its own plus the visitor's reference, so one website's visitors are held for one at a time
/// like any taker. `op`: quote (the order held for this taker: its terms, the maker's keys and time, sized), told
/// (the taker's lock is on the chain: the maker checks it and locks), status (the maker's side of the swap).
pub fn outside(node: &Node, op: &str, req: &Value) -> Result<Value, String> {
    let maker = req["node"].as_str().filter(|s| !s.is_empty()).ok_or("node required (the maker's arcade)")?;
    let r = req["taker"].as_str().unwrap_or("");
    if r.is_empty() || r.len() > 64 || !r.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("taker required: the visitor's reference (letters, digits, - and _, up to 64)".into());
    }
    let taker = format!("{}:{r}", node.id_hex());
    match op {
        // `spend`: the visitor's page reads the quote's fee term and locks by it (swaps::spend_term); a page that
        // doesn't say so gets no quote for an order on a chain whose claim fee isn't the fixed 0.01 coin.
        "quote" => {
            let quote = ask(node, maker, json!({"op": "squote", "chain": "dgbtest", "order": req["order"], "taker": taker, "spend": req["spend"] == true}))?;
            // The visitor's page locks for a multiple of the maker's time and claims with a margin cut from it: a
            // maker asking for years, or for seconds (no margin left to claim in), is refused here, and the hold let go.
            if let Err(e) = quote_secs(&quote, OUTSIDE_SECS_LEAST) {
                let _ = ask(node, maker, json!({"op": "sletgo", "chain": "dgbtest", "order": req["order"], "taker": taker}));
                return Err(e);
            }
            Ok(quote)
        }
        "told" => {
            let mut q = json!({"op": "slocked", "chain": "dgbtest", "order": req["order"], "hash": req["hash"], "taker": taker,
                               "taker_keys": req["taker_keys"], "taker_time": req["taker_time"], "taker_lock": req["taker_lock"]});
            if !req["taker_height"].is_null() {
                q["taker_height"] = req["taker_height"].clone();
            }
            // The maker's lock form from the quote the visitor took (when the website says it).
            if let Some(sized) = req["sized"].as_bool() {
                q["sized"] = json!(sized);
            }
            // The quote's fee term, as the visitor locked by it.
            if req["spend"].is_object() {
                q["spend"] = req["spend"].clone();
            }
            ask(node, maker, q)
        }
        "status" => ask(node, maker, json!({"op": "sstatus", "chain": "dgbtest", "hash": req["hash"]})),
        // The visitor's lock step failed before anything was sent: let go of the hold (swaps::answer "sletgo").
        "letgo" => ask(node, maker, json!({"op": "sletgo", "chain": "dgbtest", "order": req["order"], "taker": taker})),
        _ => Err("unknown outside-taker question".into()),
    }
}

/// Whether an order's legs are exactly the ones shown (chain, kind, asset and amount of each).
pub fn same_terms(o: &Value, shown: &Value) -> bool {
    let leg = |v: &Value| ["chain", "kind", "asset", "amount"].map(|k| v[k].clone());
    shown["give"].is_object() && shown["get"].is_object() && leg(&o["give"]) == leg(&shown["give"]) && leg(&o["get"]) == leg(&shown["get"])
}

pub fn public(s: &Value) -> Value {
    let mut v = s.clone();
    if let Some(m) = v.as_object_mut() {
        m.remove("secret");
    }
    v
}

pub fn swaps(node: &Node) -> Vec<Value> {
    list(node, "swap")
        .iter()
        .map(|s| {
            let mut v = public(s);
            if !settled(s) {
                v["progress"] = progress(node, s);
                let why = behind_on(node, s);
                if !why.is_empty() {
                    v["behind"] = json!(why);
                }
            }
            v
        })
        .collect()
}

/// A running swap's locks as this arcade counts them for a claim: each sent lock's confirmations (money_depth: under
/// work it checked) and how many it needs (ChainParams::lock_confirms), keyed "maker_lock" / "taker_lock". What
/// Swap's progress bar shows as "n of needed blocks" (2026-12-19), read fresh at each ask; never kept in the record.
fn progress(node: &Node, s: &Value) -> Value {
    let mut out = json!({});
    for (lock, leg) in [("maker_lock", &s["order"]["give"]), ("taker_lock", &s["order"]["get"])] {
        let (Ok(txid), Ok(p)) = (h256(&s[lock]["txid"]), leg_ok(node, leg)) else { continue };
        out[lock] = json!({"depth": money_depth(node, p, &txid), "needs": p.lock_confirms()});
    }
    out
}

/// How many swaps still running and open orders belong to `account`.
pub(crate) fn running_for(node: &Node, account: &str) -> usize {
    let swaps = list(node, "swap").into_iter().filter(|s| s["account"] == account && !settled(s)).count();
    swaps + list(node, "sorder").into_iter().filter(|o| o["account"] == account && o["status"] == "open").count()
}

/// The swaps still running and the open orders that sign with `account`'s keys: (swaps, orders). As [`running_for`],
/// and one that names no account (from before swaps and orders named theirs) counts too: it belongs to whichever
/// account's key its locks name ([`signer`], [`order_account`]), which may be this one. Asked before an account's keys
/// change (a switch of path scheme, crate::pathsvc::set): a lock's claim or refund is signed with the key the lock
/// names, and a key derived on the other scheme is another key.
pub(crate) fn open_for(node: &Node, account: &str) -> (usize, usize) {
    let of = |v: &Value| v["account"].as_str().is_none_or(|a| a == account);
    (list(node, "swap").iter().filter(|s| of(s) && !settled(s)).count(), list(node, "sorder").iter().filter(|o| of(o) && o["status"] == "open").count())
}

/// Whether a swap is over, with nothing left to watch or send: claimed (its claim is in a block), refunded (its refund
/// is in a block) or failed. "claiming" and "refunding" (sent, no block holds it yet) are not: the lock is still watched.
fn settled(s: &Value) -> bool {
    matches!(s["step"].as_str(), Some("claimed" | "refunded" | "failed"))
}

/// A maker's "refunded" swap whose taker's lock has not ended yet. The block that holds the refund can still give way to
/// one that holds the taker's claim; the secret that claim shows takes the taker's lock for as long as it stands. So the
/// maker's lock is looked at until then (`step`: back to "refunding" when nothing spends it, a claim answered).
fn still_watched(node: &Node, s: &Value) -> bool {
    if s["role"] != "maker" || s["step"] != "refunded" || s["at"].as_u64().unwrap_or(0) + REWATCH_SECS < arcade_app::now() {
        return false;
    }
    let (Ok((tspec, _)), Ok(p)) = (specs(s), leg_ok(node, &s["order"]["get"])) else { return false };
    !ended(node, p, tspec.time)
}

/// How long a claim waits for a block before it is sent again paying more, where a payment can be replaced.
const RAISE_SECS: u64 = 30 * 60;

/// Whether this chain's nodes let a waiting transaction be replaced by a better-paying one that spends the same coin,
/// though it never said it could be (Bitcoin Core from v28). Elsewhere the first one seen stays, a refund can't push a
/// claim out either, and the claim is only sent again as it is. (A claim doesn't ask to be replaceable: that would let
/// the other side's refund replace it everywhere.)
fn replaces(p: &ChainParams) -> bool {
    matches!(p.key, "btc" | "btctest")
}

/// The fee a claim that no block took should pay next: half as much again, or what the pool says a transaction pays
/// now if that is more; never over the chain's ceiling rate or a quarter of what the lock pays. None: no more to give.
fn raised_fee(p: &ChainParams, amount: u64, fee: u64, pool_rate: Option<u64>) -> Option<u64> {
    let of = |rate: u64| arcade_wallet::tx::fee_for_size(p, SPEND_SIZE, rate);
    let most = of(crate::coinsend::ceiling_per_kb(p)).min(amount / 4);
    let next = (fee + fee.div_ceil(2)).max(pool_rate.map_or(0, of)).min(most);
    // (A replacement has to pay for its own bytes on top: 1 sat a byte.)
    (next >= fee + of(1_000)).then_some(next)
}

/// Send the claim of the other side's lock (`lock`: "maker_lock" or "taker_lock") paying `fee`, and watch it from now.
fn send_claim(node: &Node, s: &mut Value, leg: &Value, spec: &Spec, lock: &str, secret: &[u8], o: Option<&Value>, fee: u64) -> Result<(), String> {
    let k = signer(node, leg_ok(node, leg)?, s, o)?;
    let paying = Spec { fee, ..spec.clone() };
    let txid = spend(node, leg, &paying, &s[lock], Some(secret), o, &k)?;
    let t = json!(arcade_app::now());
    if s["claim_fee"] != fee || s["claim_fee_at"].is_null() {
        s["claim_fee"] = json!(fee);
        s["claim_fee_at"] = t.clone();
    }
    s["claim_tx"] = json!(txid);
    s["claim_at"] = t;
    // (The maker's comes off the chain, from a claim that may still drop out of the pool. Never shown: `public`.)
    s["secret"] = json!(hex::encode(secret));
    s["step"] = json!("claiming");
    Ok(())
}

/// A sent claim until a block holds it. Sent isn't got: once the lock's time is up the other side's refund can take the
/// same coin, and until 2026-12 a swap was "claimed" the moment its claim was sent and never looked at again. One that
/// dropped out is sent again, one no block takes pays more (where that can replace it), and a refund that won is said:
/// `claim_lost`, back at the step (`lost`) that looks after this side's own lock.
fn watch_claim(node: &Node, s: &mut Value, leg: &Value, spec: &Spec, lock: &str, lost: &str, o: Option<&Value>) -> Result<(), String> {
    let p = leg_ok(node, leg)?;
    let secret = hex::decode(s["secret"].as_str().unwrap_or("")).ok().filter(|x| !x.is_empty()).ok_or("no secret")?;
    // (Lenders that call a borrowed lock spent and can't show by what don't keep the claim from being sent again.)
    let found = match lock_spend(node, leg, spec, &s[lock]) {
        Err(_) if lent(p) => None,
        x => x?,
    };
    // Only this side's key claims this lock: whatever spends it with the secret is this side's claim (an earlier one
    // too), and whatever spends it without is the other side's refund.
    let rival = match &found {
        Some((txid, Some(_))) => {
            if money_depth(node, p, txid) >= p.lock_confirms() {
                s["claim_tx"] = json!(txid.to_hex());
                s["claim_mined"] = json!(true);
                s["step"] = json!("claimed");
                s["last"] = Value::Null;
                return Ok(());
            }
            if depth(node, p, txid) >= 1 {
                return Ok(());
            }
            false
        }
        Some((txid, None)) => {
            // (The maker has nothing else to look after, so it waits until the block counts: one that gives way leaves the
            // lock open to its claim again. The taker turns to its own lock at once.)
            let mined = depth(node, p, txid) >= 1;
            if mined && s["role"] == "maker" && !held(node, p, txid) {
                s["last"] = json!("a block holds the other side's refund of its lock: watched until that block counts");
                return Ok(());
            }
            if mined {
                s["claim_lost"] = json!(true);
                s["last"] = json!("the other side took its lock back before this side's claim got into a block");
                s["step"] = json!(lost);
                return Ok(());
            }
            s["last"] = json!("the other side is taking its lock back while this side's claim waits for a block");
            true
        }
        None => false,
    };
    let t = arcade_app::now();
    let since = |k: &str| t.saturating_sub(s[k].as_u64().unwrap_or(0));
    let fee = s["claim_fee"].as_u64().unwrap_or(spec.fee);
    // (Lenders keep the first one they saw: a borrowed chain's claim can't be replaced through them.)
    let can = leg["kind"] == "coin" && replaces(p) && !lent(p);
    if can && since("claim_fee_at") >= if rival { RESEND_SECS } else { RAISE_SECS } {
        if let Some(more) = raised_fee(p, units(leg), fee, crate::coinsend::pool_rate(node, p)) {
            let old = s["claim_tx"].as_str().and_then(|x| Hash256::from_hex(x).ok());
            // What spends the lock now goes too; only this side's claim (it has the secret) is ever sent again.
            let mine = old.as_ref().and_then(|id| let_go(node, p, id));
            let there = found.as_ref().filter(|f| Some(&f.0) != old.as_ref()).and_then(|f| let_go(node, p, &f.0).filter(|_| f.1.is_some()));
            let sent = send_claim(node, s, leg, spec, lock, &secret, o, more);
            if sent.is_err() {
                // Refused: the one there was stays, and is raised again after as long.
                if let Some(tx) = mine.or(there) {
                    let _ = send(node, p, &tx);
                }
                s["claim_fee_at"] = json!(t);
            }
            return sent;
        }
    }
    if (found.is_none() || rival) && since("claim_at") >= RESEND_SECS {
        s["claim_at"] = json!(t);
        return send_claim(node, s, leg, spec, lock, &secret, o, fee);
    }
    Ok(())
}

/// Take a waiting transaction out of what this arcade holds (its pool, what it passed on, what it sends again), so
/// another that spends the same coin can go out; what it was.
fn let_go(node: &Node, p: &ChainParams, txid: &Hash256) -> Option<Tx> {
    let key = format!("swapsend:{}:{}", p.key, txid.to_hex());
    let sent = node.app.store.read(|r| r.get(arcade_app::META, key.as_bytes())).ok().flatten();
    let tx = sent.and_then(|v| Tx::parse_with(v.get(4..)?, &p.format).ok()).or_else(|| tx_of(node, p, txid));
    let _ = node.app.store.write(|w| w.del(arcade_app::META, key.as_bytes()));
    let _ = node.chain.mempool_remove(p, txid);
    crate::mempoolshare::forget_passed(p, txid);
    crate::ownwait::forget(node, p, txid);
    tx
}

fn step(node: &Node, s: &mut Value) -> Result<(), String> {
    let (tspec, mspec) = specs(s)?;
    let (give, get_leg) = (s["order"]["give"].clone(), s["order"]["get"].clone());
    let t = now();
    if s["role"] == "taker" {
        if s["step"] == "claiming" {
            return watch_claim(node, s, &give, &mspec, "maker_lock", "waiting", None);
        }
        // The taker's own lock comes back after its time if the swap never finished. Sent is "refunding"; it is
        // "refunded" once a block holds the refund (the maker's arm below says why).
        if s["step"] != "claimed" && s["taker_lock"]["step"] == "locked" && ended(node, leg_ok(node, &get_leg)?, tspec.time) {
            let gp = leg_ok(node, &get_leg)?;
            let tried = s["refund_at"].clone();
            match own_lock_spend(node, s, &get_leg, &tspec, "taker_lock")? {
                // Unspent (a refund that dropped out of the pool too): sent, or sent again.
                None if resend_due(s) || s["refund_at"] != tried => {
                    let k = signer(node, gp, s, None)?;
                    s["refund_tx"] = json!(spend(node, &get_leg, &tspec, &s["taker_lock"], None, None, &k)?);
                    s["refund_at"] = json!(arcade_app::now());
                    s["step"] = json!("refunding");
                }
                Some((txid, None)) if held(node, gp, &txid) => s["step"] = json!("refunded"),
                // The maker's claim got in ahead of the refund this side sent: the record says so, not "refunded".
                Some((_, Some(_))) if s["step"] == "refunding" || s["claim_lost"] == true => {
                    s["step"] = json!("failed");
                    s["last"] = json!("the other side claimed this side's lock before the refund got into a block");
                }
                _ => {}
            }
            return Ok(());
        }
        match s["step"].as_str().unwrap_or("") {
            "locking" => {
                let k = signer(node, leg_ok(node, &get_leg)?, s, None)?;
                let mut st = s["taker_lock"].clone();
                let account = s["account"].as_str().map(String::from);
                lock_step(node, &get_leg, &tspec, &mut st, None, account.as_deref(), &k)?;
                s["taker_lock"] = st;
                if s["taker_lock"]["step"] == "locked" {
                    s["step"] = json!("telling");
                }
            }
            "telling" => {
                if !seen(node, &get_leg, &tspec, &s["taker_lock"]).unwrap_or(false) {
                    return Ok(());
                }
                let q = json!({"op": "slocked", "chain": "dgbtest", "order": s["order"]["id"], "hash": s["id"], "taker": node.id_hex(),
                               "taker_keys": s["taker_keys"], "taker_time": s["taker_time"], "taker_height": s["taker_height"], "taker_lock": s["taker_lock"],
                               "sized": s["sized"] == true, "spend": s["spend"]});
                match ask(node, s["peer"].as_str().unwrap_or(""), q) {
                    Ok(_) => s["step"] = json!("waiting"),
                    Err(e) => s["last"] = json!(e),
                }
            }
            // Its claim lost to the maker's refund: only its own lock is left to look after (its refund, above, once
            // its time is up), unless the maker claims that with the secret.
            "waiting" if s["claim_lost"] == true => {
                let gp = leg_ok(node, &get_leg)?;
                if let Some((txid, Some(_))) = lock_spend(node, &get_leg, &tspec, &s["taker_lock"])? {
                    if depth(node, gp, &txid) >= 1 {
                        s["step"] = json!("failed");
                    }
                }
            }
            "waiting" => {
                let a = ask(node, s["peer"].as_str().unwrap_or(""), json!({"op": "sstatus", "chain": "dgbtest", "hash": s["id"]}))?;
                s["maker_lock"] = a["maker_lock"].clone();
                if s["maker_lock"]["step"] != "locked" {
                    return Ok(());
                }
                // The maker's lock time comes from its own record here; never claim too close to it.
                let mut mspec = mspec;
                mspec.time = a["maker_lock"]["time"].as_u64().unwrap_or(0) as u32;
                let gv = leg_ok(node, &give)?;
                s[if by_height(gv) { "maker_height" } else { "maker_time" }] = json!(mspec.time);
                if !claim_time_left(by_height(gv), !median_time(node, gv), mspec.time, if by_height(gv) { tip_height(node, gv) } else { t }, maker_secs(), block_secs(node, gv)) {
                    s["last"] = json!("the maker's lock ends too soon to claim safely: not claimed (this side's own lock refunds after its time)");
                    return Ok(());
                }
                match seen(node, &give, &mspec, &s["maker_lock"]) {
                    // Spent already (its refund): the secret stays here, and this side's own lock refunds after its time.
                    Ok(true) if matches!(lock_spend(node, &give, &mspec, &s["maker_lock"])?, Some((_, None))) => {
                        s["last"] = json!("the maker took its lock back: not claimed (this side's own lock refunds after its time)");
                    }
                    Ok(true) => {
                        let secret = hex::decode(s["secret"].as_str().unwrap_or("")).map_err(|_| "no secret")?;
                        send_claim(node, s, &give, &mspec, "maker_lock", &secret, None, mspec.fee)?;
                    }
                    Ok(false) => {}
                    Err(e) => s["last"] = json!(format!("the maker's lock is wrong, not claimed: {e}")),
                }
            }
            _ => {}
        }
        return Ok(());
    }
    // The maker: with the order's own key and payout addresses when it has them (own_order).
    let order = own_order(node, s);
    let o = order.as_ref();
    match s["step"].as_str().unwrap_or("") {
        // Its lock never started and its time is up: nothing of this wallet's is out; the taker refunds its own.
        "locking" if s["maker_lock"]["step"] == "start" && t > s["maker_time"].as_u64().unwrap_or(0) as u32 => {
            s["step"] = json!("failed");
            s["last"] = json!("this side never locked before its time; nothing was sent");
        }
        "locking" => {
            let k = signer(node, leg_ok(node, &give)?, s, o)?;
            let mut st = s["maker_lock"].clone();
            let account = s["account"].as_str().map(String::from);
            lock_step(node, &give, &mspec, &mut st, o, account.as_deref(), &k)?;
            if st["step"] == "locked" {
                // The lock's end as its script has it: a height on the ARCADE chain, else a clock time.
                st["time"] = json!(mspec.time);
                s["step"] = json!("locked");
            }
            s["maker_lock"] = st;
        }
        // "refunding": the refund is sent, and the lock is watched on until a block holds what spent it. A refund
        // that is only sent can still lose to the taker's claim (sent just before, mined in a block not connected here
        // yet, or mined by the taker); that claim shows the secret, and the taker's lock, which lasts longer, is still
        // there to claim with it. Until 2026-12 a swap was "refunded" the moment its refund was sent and never looked
        // at again: a taker whose late claim won kept both sides.
        // "refunded" is looked at too until the taker's lock ends (`still_watched`).
        "locked" | "refunding" | "refunded" => {
            let tried = s["refund_at"].clone();
            let spent = own_lock_spend(node, s, &give, &mspec, "maker_lock")?.or_else(|| Some((Hash256::ZERO, Some(told_secret(node, &give, &mspec, &s["maker_lock"])?))));
            match spent {
                // The taker's lock is gone (its refund is in a block): nothing to claim with the secret any more.
                Some((txid, Some(_))) if s["claim_lost"] == true => {
                    if depth(node, leg_ok(node, &give)?, &txid) >= 1 {
                        s["step"] = json!("failed");
                    }
                }
                Some((_, Some(secret))) => send_claim(node, s, &get_leg, &tspec, "taker_lock", &secret, o, tspec.fee)?,
                // Spent without the secret: this side's refund. Waiting in the pool, it is sent again by relay().
                Some((txid, None)) => s["step"] = json!(if held(node, leg_ok(node, &give)?, &txid) { "refunded" } else { "refunding" }),
                // Its time is up and nothing spends it (a refund that dropped out of the pool too): sent, or sent again.
                None if ended(node, leg_ok(node, &give)?, mspec.time) && (resend_due(s) || s["refund_at"] != tried) => {
                    let k = signer(node, leg_ok(node, &give)?, s, o)?;
                    s["refund_tx"] = json!(spend(node, &give, &mspec, &s["maker_lock"], None, o, &k)?);
                    s["refund_at"] = json!(arcade_app::now());
                    s["step"] = json!("refunding");
                }
                // The block that held its refund gave way.
                None if s["step"] == "refunded" => s["step"] = json!("refunding"),
                None => {}
            }
        }
        "claiming" => {
            // (One reopened at start, `rewatch`: the secret is still on the taker's claim.)
            if s["secret"].as_str().is_none_or(str::is_empty) {
                if let Some((_, Some(secret))) = lock_spend(node, &give, &mspec, &s["maker_lock"])? {
                    s["secret"] = json!(hex::encode(secret));
                }
            }
            watch_claim(node, s, &get_leg, &tspec, "taker_lock", "locked", o)?;
        }
        _ => {}
    }
    Ok(())
}

/// The order a maker's swap runs, with its own keys and payout addresses (kept in this arcade's order record only; the
/// swap record carries the order as the taker saw it).
fn own_order(node: &Node, s: &Value) -> Option<Value> {
    get(node, "sorder", s["order"]["id"].as_str()?)
}

/// One round: every swap still running takes its next step.
fn tick(node: &Node) {
    for mut s in list(node, "swap") {
        if settled(&s) && !still_watched(node, &s) {
            continue;
        }
        let before = s.clone();
        behind_event(node, &s);
        if let Err(e) = step(node, &mut s) {
            s["last"] = json!(e);
        }
        if s != before {
            put(node, "swap", &s);
            if settled(&s) && s["step"] != before["step"] {
                done_event(node, &s);
            }
        }
    }
}

/// When a swap is over, the arcade's event log says so (kind "swaps"; the window tells its owner from it). Before, a
/// finished swap only left the running list, with no word anywhere (2026-12-07: a DD/PEP test trade, done unnoticed).
fn done_event(node: &Node, s: &Value) {
    let (gave, got) = if s["role"] == "maker" { (&s["order"]["give"], &s["order"]["get"]) } else { (&s["order"]["get"], &s["order"]["give"]) };
    let (gave, got) = (crate::marketsvc::leg_words(gave), crate::marketsvc::leg_words(got));
    let text = match s["step"].as_str() {
        Some("claimed") => format!("swap done: you got {got} for {gave}"),
        Some("refunded") => format!("swap refunded: your {gave} came back (the other side didn't finish)"),
        _ => match s["last"].as_str().filter(|l| !l.is_empty()) {
            Some(why) => format!("swap of {gave} for {got} stopped: {why}"),
            None => format!("swap of {gave} for {got} never started: nothing of yours was locked"),
        },
    };
    let _ = node.app.event("swaps", &text);
}

/// How far back [`rewatch`] looks: a swap's longest lock lasts 4 times the order's 4 hours.
const REWATCH_SECS: u64 = 7 * 86_400;

/// How long a sent refund that nothing shows as the lock's spender is left before it is sent again. On an installed
/// chain other than the home chain a hash-lock spend is passed on without being kept in a pool here, so the lock
/// looks unspent until a block holds the refund: without this it was rebuilt and sent every round (10 s).
const RESEND_SECS: u64 = 10 * 60;

fn resend_due(s: &Value) -> bool {
    s["refund_at"].as_u64().is_none_or(|at| at + RESEND_SECS <= arcade_app::now())
}

/// Once at start: swaps of the last week stored as "refunded" whose refund no block holds go back to "refunding", and
/// those an older build stored as "claimed" when their claim was only sent (no `claim_mined`) back to "claiming".
/// Before the "refunding" step a swap was "refunded" as soon as its refund was sent; one caught at that point by an
/// update is watched again (a claim that won is answered, a refund that dropped out is sent again). One whose refund
/// is in a block stays as it is.
fn rewatch(node: &Node) {
    for mut s in list(node, "swap") {
        let claimed = s["step"] == "claimed" && s["claim_mined"] != true;
        if !(claimed || s["step"] == "refunded") || s["at"].as_u64().unwrap_or(0) + REWATCH_SECS < arcade_app::now() {
            continue;
        }
        // A refund spends this side's own lock, a claim the other side's.
        let leg = &s["order"][if (s["role"] == "taker") != claimed { "get" } else { "give" }];
        let (Ok(p), Ok(txid)) = (leg_ok(node, leg), h256(&s[if claimed { "claim_tx" } else { "refund_tx" }])) else { continue };
        if if claimed { depth(node, p, &txid) == 0 } else { !held(node, p, &txid) } {
            s["step"] = json!(if claimed { "claiming" } else { "refunding" });
            put(node, "swap", &s);
        }
    }
}

pub fn start(node: Arc<Node>) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        rewatch(&node);
        loop {
            relay(&node);
            tick(&node);
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    });
}

#[cfg(test)]
mod arcade_lock_tests {
    use arcade_chain::{Hash256, OutPoint, Tx};
    use arcade_wallet::htlc::{self, Htlc};
    use arcade_wallet::secp256k1::{PublicKey, SecretKey, SECP256K1};
    use sha2::{Digest, Sha256};

    /// The hash lock as swaps make it, spent on the ARCADE chain: its claim and its refund (a height lock) pass
    /// ARCADE's own script rules (arcade-arc script.rs), and a refund before its height doesn't.
    #[test]
    fn hash_lock_spends_by_arcade_rules() {
        let p = arcade_arc::store::chain_params(&arcade_arc::params::TESTNET, &Hash256::ZERO);
        let (a, b) = (SecretKey::from_slice(&[3u8; 32]).unwrap(), SecretKey::from_slice(&[4u8; 32]).unwrap());
        let pk = |k: &SecretKey| PublicKey::from_secret_key(SECP256K1, k).serialize().to_vec();
        let secret = [9u8; 32];
        let lock = Htlc { hash: Sha256::digest(secret).into(), claimer: pk(&a), refunder: pk(&b), time: 1_000, sized: false };
        let coin = [(OutPoint { txid: Hash256([7; 32]), vout: 0 }, 50_000_000u64)];
        let to = arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&pk(&a)));
        let outs = htlc::pay_out(&coin, &to, htlc::SPEND_FEE).unwrap();
        let check = |raw: &[u8]| {
            let tx = Tx::parse_with(raw, &p.format).unwrap();
            let mut n = 0;
            (arcade_arc::script::verify_input(&tx, 0, &lock.script(), &mut n, arcade_arc::script::Rules::BASE), tx)
        };
        let (ok, _) = check(&htlc::claim(p, &lock, &coin, outs.clone(), &secret, &a).unwrap());
        assert!(ok.is_ok(), "claim: {ok:?}");
        let (ok, tx) = check(&htlc::refund(p, &lock, &coin, outs.clone(), &b).unwrap());
        assert!(ok.is_ok(), "refund: {ok:?}");
        assert!(!arcade_arc::coins::unlocked(&tx, 1_000) && arcade_arc::coins::unlocked(&tx, 1_001));
        let early = Htlc { time: 999, ..lock.clone() };
        let (ok, _) = check(&htlc::refund(p, &early, &coin, outs, &b).unwrap());
        assert!(ok.is_err(), "a refund signed for an earlier height must not spend this lock");
    }

    /// A maker's sized ARCADE lock (rules version 7, OP_SIZE): the taker's claim opens it with a 32-byte secret only,
    /// and only under version 7's rules; its refund still goes after its height.
    #[test]
    fn rules_v7_a_sized_arcade_lock_takes_32_bytes_only() {
        use arcade_arc::params::{TESTNET, RULES_V7_HEIGHT};
        use arcade_arc::script::{verify_input, Rules, ScriptError};
        let p = arcade_arc::store::chain_params(&TESTNET, &Hash256::ZERO);
        let (a, b) = (SecretKey::from_slice(&[3u8; 32]).unwrap(), SecretKey::from_slice(&[4u8; 32]).unwrap());
        let pk = |k: &SecretKey| PublicKey::from_secret_key(SECP256K1, k).serialize().to_vec();
        let coin = [(OutPoint { txid: Hash256([7; 32]), vout: 0 }, 50_000_000u64)];
        let to = arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&pk(&a)));
        let outs = htlc::pay_out(&coin, &to, htlc::SPEND_FEE).unwrap();
        let (before, after) = (Rules::at(&TESTNET, RULES_V7_HEIGHT - 1), Rules::at(&TESTNET, RULES_V7_HEIGHT));
        assert_eq!((before, after), (Rules::BASE, Rules::ALL));
        for len in [31usize, 32, 33] {
            let secret = vec![9u8; len];
            let lock = Htlc { hash: Sha256::digest(&secret).into(), claimer: pk(&a), refunder: pk(&b), time: RULES_V7_HEIGHT as u32 + 100, sized: true };
            assert_eq!(Htlc::parse(&lock.redeem()), Some(lock.clone()), "read back sized");
            let claim = Tx::parse_with(&htlc::claim(p, &lock, &coin, outs.clone(), &secret, &a).unwrap(), &p.format).unwrap();
            let got = verify_input(&claim, 0, &lock.script(), &mut 0, after);
            assert_eq!(got, if len == 32 { Ok(()) } else { Err(ScriptError::Verify) }, "{len}-byte secret");
            assert_eq!(verify_input(&claim, 0, &lock.script(), &mut 0, before), Err(ScriptError::UnknownOp(0x82)), "before version 7");
            // The same secret opens the unsized lock (made before version 7) under either rules.
            let plain = Htlc { sized: false, ..lock.clone() };
            let claim = Tx::parse_with(&htlc::claim(p, &plain, &coin, outs.clone(), &secret, &a).unwrap(), &p.format).unwrap();
            assert_eq!(verify_input(&claim, 0, &plain.script(), &mut 0, before), Ok(()));
            assert_eq!(verify_input(&claim, 0, &plain.script(), &mut 0, after), Ok(()));
            let refund = Tx::parse_with(&htlc::refund(p, &lock, &coin, outs.clone(), &b).unwrap(), &p.format).unwrap();
            assert_eq!(verify_input(&refund, 0, &lock.script(), &mut 0, after), Ok(()), "refund");
        }
    }
}

#[cfg(test)]
mod arcade_op_size_tests {
    use super::*;
    use arcade_arc::params::RULES_V7_HEIGHT;

    /// An ARCADE leg is locked sized (and paired with DigiDollars) from rules version 7's height on; before it, the
    /// pair is refused with the plain reason it always had. Other chains are sized at every height.
    #[test]
    fn rules_v7_an_arcade_leg_pairs_with_digidollars_from_its_height() {
        let arc = arcade_arc::store::chain_params(&arcade_arc::params::TESTNET, &Hash256::ZERO);
        let dgb = crate::chains::find("dgbtest").unwrap();
        let dd = json!({"chain": "dgbtest", "kind": "dd", "asset": "DD", "amount": "100"});
        let coin = json!({"chain": "peptest", "kind": "coin", "amount": "1"});
        assert!(!sizes(arc, RULES_V7_HEIGHT - 1) && sizes(arc, RULES_V7_HEIGHT) && sizes(arc, RULES_V7_HEIGHT + 10_000));
        assert!(sizes(dgb, 0) && sizes(dgb, RULES_V7_HEIGHT - 1));
        let main = arcade_arc::store::chain_params(&arcade_arc::params::MAINNET, &Hash256::ZERO);
        // Mainnet runs version 7 (with the testnet's other versions) from block 0.
        let v8 = arcade_arc::params::MAINNET_V8_HEIGHT;
        assert!(sizes(main, 0) && sizes(main, v8), "mainnet sizes ARCADE legs from block 0");
        // Before: refused, saying why; any other leg goes.
        let e = unsized_pair(sizes(arc, RULES_V7_HEIGHT - 1), &dd).unwrap_err();
        assert_eq!(e, "an ARCADE coin leg can't be swapped for DigiDollars yet");
        assert!(unsized_pair(sizes(arc, RULES_V7_HEIGHT - 1), &coin).is_ok());
        // From the height: the pair goes.
        assert!(unsized_pair(sizes(arc, RULES_V7_HEIGHT), &dd).is_ok());
    }
}

/// The other side's lock counts as mined only under work this arcade checked; a chain where nothing is checked any
/// more (Kotia's staked blocks) is refused as a leg before anything is locked.
#[cfg(test)]
#[test]
fn a_lock_counts_only_under_checked_work() {
    use crate::sitesvc::tests::{setup, setup_with};
    let t = setup_with(|p| {
        p.max_easier = false;
        p.digishield_from = None;
    });
    assert_eq!(depth(&t.node, t.p, &t.spend.txid), 1);
    assert_eq!(money_depth(&t.node, t.p, &t.spend.txid), 0, "in a block, under no checked work");
    let why = confirmable_on(&t.node, t.p).unwrap_err();
    assert!(why.contains("no work this arcade can check") && !why.contains("stake"), "{why}");

    let t = setup();
    assert_eq!(money_depth(&t.node, t.p, &t.spend.txid), 1);
    // A copy known not to be the network's (crate::arcbehind) counts nothing, until it is again.
    t.node.chain.hold_money(t.p.chain_no, true);
    assert_eq!((money_depth(&t.node, t.p, &t.spend.txid), depth(&t.node, t.p, &t.spend.txid)), (0, 1));
    assert!(!held(&t.node, t.p, &t.spend.txid));
    t.node.chain.hold_money(t.p.chain_no, false);
    assert_eq!(money_depth(&t.node, t.p, &t.spend.txid), 1);
    assert!(confirmable_on(&t.node, t.p).is_ok());
    assert!(confirmable(&t.node, &json!({"chain": "peptest"})).is_ok());
    // A staked chain not installed in full here (borrowed, or not at all): refused, saying why.
    let why = confirmable(&t.node, &json!({"chain": "kot"})).unwrap_err();
    assert_eq!(why, "Kotia swaps need Kotia installed in full here");
    // A staked chain (Kotia after its last PoW height) whose stake checks are not on: refused, saying why. (These
    // made-up blocks are not staked at all: they break the stake rules, and the checks never go on.)
    let t = setup_with(|p| {
        p.max_easier = false;
        p.digishield_from = None;
        p.pow = arcade_chain::pow::PowRule::PowThenStake { algo: arcade_chain::pow::PowAlgo::Scrypt, last_pow_height: 0, pow_again: None };
    });
    let why = confirmable_on(&t.node, t.p).unwrap_err();
    assert!(why.contains("still checking its staked blocks"), "{why}");
    let st = t.node.chain.stake_step(t.p, 100, std::time::Duration::from_secs(5)).unwrap();
    assert!(!st.on && st.bad == 2, "{st:?}");
    let why = confirmable_on(&t.node, t.p).unwrap_err();
    assert!(why.contains("broke a stake rule"), "{why}");
    assert_eq!(money_depth(&t.node, t.p, &t.spend.txid), 0);
    // A lock there would need 6 checked staked blocks on top; 1 elsewhere.
    assert_eq!(t.p.lock_confirms(), 6);
    assert_eq!(setup().p.lock_confirms(), 1);
}

#[cfg(test)]
mod usual_work_tests {
    use super::*;
    use crate::sitesvc::tests::{block_at, p2pkh, setup_with, tx, T};
    use arcade_chain::pow::{bits_from_target, target_from_bits};

    /// What a block of the test chain is hard as.
    const HARD: u32 = 0x1d00ffff;

    /// Dogecoin's own rules on a made-up chain: `blocks` blocks as hard as each other, on two easy ones.
    fn doge(blocks: u32) -> T {
        let t = setup_with(|p| {
            let g = p.genesis;
            *p = arcade_chain::params::ALL_CHAINS.iter().find(|c| c.key == "doge").map(|c| (*c).clone()).unwrap();
            (p.genesis, p.genesis_header, p.value_rules) = (g, "", None);
        });
        for _ in 0..blocks {
            mine(&t, HARD, vec![]);
        }
        t
    }

    /// One more block on the tip, at `bits`.
    fn mine(t: &T, bits: u32, txs: Vec<Tx>) {
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap();
        let mut all = vec![tx(&[], &[(5000, p2pkh(3))], 100 + tip.height)];
        all.extend(txs);
        t.node.chain.connect_blocks(t.p, &[block_at(tip.hash, all, now(), bits)]).unwrap();
    }

    /// The block of `txid`: its number and height.
    fn node_place(t: &T, txid: &Hash256) -> (u32, u32) {
        let (b, _) = t.node.chain.tx_location(t.p, txid).unwrap().unwrap();
        (b, t.node.chain.block_at(t.p, b).unwrap().unwrap().1)
    }

    /// The bits of a block of a quarter of the work.
    fn easier(bits: u32) -> u32 {
        let t = target_from_bits(bits).unwrap();
        let b = bits_from_target(t.mul_u64(4).unwrap());
        assert!(!arcade_chain::params::too_easy(arcade_chain::params::ALL_CHAINS.iter().find(|c| c.key == "doge").unwrap(), b, bits));
        b
    }

    /// A coin of a key in a block, and a lock of 1 coin paid from it, signed or not; its leg, terms and record.
    fn lock(t: &T, good: bool) -> (Tx, Value, Spec, Value) {
        let sk = arcade_wallet::SecretKey::from_slice(&[5u8; 32]).unwrap();
        let pk = PublicKey::from_secret_key(SECP256K1, &sk);
        let own = p2pkh_of(&pk);
        let fund = tx(&[(t.spend.txid, 0)], &[(900_000_000, own.clone())], 5);
        mine(t, HARD, vec![fund.clone()]);
        let spec = Spec { hash: [1; 32], claimer: pk.serialize().to_vec(), refunder: vec![3; 33], time: now() + 9_000, sized: true, fee: htlc::SPEND_FEE, dust: htlc::DUST, reserve: RESERVE };
        let outs = vec![TxOutSpec { value: 100_000_000 + htlc::SPEND_FEE, script: spec.script("coin").unwrap() }];
        let coin = Utxo { outpoint: OutPoint { txid: fund.txid, vout: 0 }, value: 900_000_000, script: own.clone() };
        let l = match good {
            true => build_keys(&t.node, t.p, &[sk], vec![], vec![coin], outs, &own).unwrap(),
            false => tx(&[(fund.txid, 0)], &[(outs[0].value, outs[0].script.clone())], 6),
        };
        let st = json!({"step": "locked", "txid": l.txid.to_hex(), "vout": 0});
        (l, json!({"chain": "doge", "kind": "coin", "amount": "100000000"}), spec, st)
    }

    /// A lock counts by the work a block of its chain usually has; in a block as hard as the others it counts at one, as it
    /// always did.
    #[test]
    fn a_lock_counts_by_usual_work() {
        let t = doge(110);
        assert!(t.p.confirms_by_usual_work());
        let (l, leg, spec, st) = lock(&t, true);
        let mut bits = easier(HARD);
        mine(&t, bits, vec![l.clone()]);
        assert_eq!((depth(&t.node, t.p, &l.txid), money_depth(&t.node, t.p, &l.txid)), (1, 0));
        assert_eq!(seen(&t.node, &leg, &spec, &st), Ok(false));
        // A website's own taker and an RPC user are told the same.
        let told = || {
            let conf = |m: &str, q: Value| crate::rpc::call_on(&t.node, t.p, m, q.as_array().unwrap()).unwrap()["confirmations"].clone();
            let (_, h) = node_place(&t, &l.txid);
            // (tx.coins and a send's status read this one.)
            let c = json!(t.node.chain.money_depth(t.p).unwrap().at(h));
            [conf("getrawtransaction", json!([l.txid.to_hex(), true])), conf("gettxout", json!([l.txid.to_hex(), 0])), c]
        };
        assert_eq!(told(), [json!(0), json!(0), json!(0)]);
        for _ in 0..9 {
            bits = easier(bits);
            mine(&t, bits, vec![]);
        }
        assert_eq!((depth(&t.node, t.p, &l.txid), money_depth(&t.node, t.p, &l.txid)), (10, 0), "too little work yet");
        assert_eq!(seen(&t.node, &leg, &spec, &st), Ok(false));
        // A usual block on top: enough.
        mine(&t, HARD, vec![]);
        assert_eq!(seen(&t.node, &leg, &spec, &st), Ok(true));
        // (A block and a third by now: twice three fifths of one.)
        assert_eq!(told(), [json!(2), json!(2), json!(2)]);
        for _ in 0..11 {
            t.node.chain.disconnect_tip(t.p.chain_no).unwrap();
        }
        // In an ordinary block: one confirmation, at once. One of five eighths of the usual work too (difficulties
        // drift), but not one of half of it.
        mine(&t, HARD, vec![l.clone()]);
        assert_eq!((money_depth(&t.node, t.p, &l.txid), seen(&t.node, &leg, &spec, &st)), (1, Ok(true)));
        t.node.chain.disconnect_tip(t.p.chain_no).unwrap();
        mine(&t, bits_from_target(target_from_bits(HARD).unwrap().mul_u64(8).unwrap().div_u64(5)), vec![l.clone()]);
        assert_eq!(money_depth(&t.node, t.p, &l.txid), 1);
        t.node.chain.disconnect_tip(t.p.chain_no).unwrap();
        for n in 0..2 {
            // One 1.99 times easier, then a second one.
            mine(&t, bits_from_target(target_from_bits(HARD).unwrap().mul_u64(199).unwrap().div_u64(100)), if n == 0 { vec![l.clone()] } else { vec![] });
            assert_eq!(money_depth(&t.node, t.p, &l.txid), n);
        }
    }

    /// A lock in a block whose undo record is kept in parts is checked like any other: its coins are read from them.
    #[test]
    fn a_lock_in_a_block_with_undo_in_parts_counts() {
        let t = doge(20);
        let (l, leg, spec, st) = lock(&t, true);
        t.node.chain.set_undo_part(1);
        mine(&t, HARD, vec![l.clone()]);
        let (b, h) = node_place(&t, &l.txid);
        let spent = t.node.chain.spent_coins(t.p, &l, b).unwrap();
        assert_eq!(spent[0].as_ref().map(|c| (c.value, c.height)), Some((900_000_000, h - 1)), "from the undo record");
        assert_eq!(seen(&t.node, &leg, &spec, &st), Ok(true));
    }

    /// A chain that got four times easier for good: a lock waits for a few blocks there, not for ever, and swaps go on. One
    /// whose blocks are next to nothing beside what they were starts none.
    #[test]
    fn a_fall_in_difficulty_only_makes_a_lock_wait() {
        let t = doge(110);
        assert!(confirmable_on(&t.node, t.p).is_ok());
        let (l, ..) = lock(&t, true);
        let bits = easier(HARD);
        mine(&t, bits, vec![l.clone()]);
        assert_eq!(money_depth(&t.node, t.p, &l.txid), 0);
        // (Two are half a block of before; three are three quarters.)
        mine(&t, bits, vec![]);
        assert_eq!(money_depth(&t.node, t.p, &l.txid), 0);
        mine(&t, bits, vec![]);
        assert_eq!(money_depth(&t.node, t.p, &l.txid), 1);
        for _ in 0..30 {
            mine(&t, bits, vec![]);
        }
        assert!(confirmable_on(&t.node, t.p).is_ok());
        let least = (0..6).fold(bits, |b, _| easier(b));
        for _ in 0..25 {
            mine(&t, least, vec![]);
        }
        let why = confirmable_on(&t.node, t.p).unwrap_err();
        assert!(why.contains("far easier"), "{why}");
        // A chain whose exact difficulty is checked here, and a test chain, count blocks as before.
        for k in ["pep", "peptest", "ltctest", "dgb", "kot"] {
            assert!(!crate::chains::find(k).unwrap().confirms_by_usual_work(), "{k}");
        }
        for k in ["ltc", "btc", "doge", "bel", "lky", "jkc", "shic", "flop"] {
            assert!(crate::chains::find(k).unwrap().confirms_by_usual_work(), "{k}");
        }
    }

    /// A lock's transaction is checked input by input, and what it pays against what it spends. One whose coins can't be
    /// read doesn't count, but another input that is wrong still refuses it.
    #[test]
    fn a_locks_transaction_is_checked() {
        use arcade_chaindb::txcheck::{check, TxCheck};
        use arcade_wallet::legacy;
        let t = doge(20);
        let owner = PublicKey::from_secret_key(SECP256K1, &arcade_wallet::SecretKey::from_slice(&[6u8; 32]).unwrap());
        let other = arcade_wallet::SecretKey::from_slice(&[5u8; 32]).unwrap();
        let custom = [0x51u8, 0x52, 0x87]; // 1 2 EQUAL: never true
        let fund = tx(&[(t.spend.txid, 0)], &[(900_000_000, p2pkh_of(&owner)), (900_000_000, arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(&custom))), (900_000_000, p2pkh_of(&PublicKey::from_secret_key(SECP256K1, &other)))], 5);
        mine(&t, HARD, vec![fund.clone()]);
        let spec = Spec { hash: [1; 32], claimer: vec![2; 33], refunder: vec![3; 33], time: now() + 9_000, sized: true, fee: htlc::SPEND_FEE, dust: htlc::DUST, reserve: RESERVE };
        let leg = json!({"chain": "doge", "kind": "coin", "amount": "100000000"});
        let to = spec.script("coin").unwrap();
        let push = |v: &[u8]| [&[v.len() as u8][..], v].concat();
        let lock_of = |vout: u32, value: u64, script_sig: Vec<u8>| {
            let shape = legacy::Shape { version: 1, time: None, prefix: None, inputs: vec![legacy::In { prevout: OutPoint { txid: fund.txid, vout }, sequence: u32::MAX }], outputs: vec![(value, to.clone())], lock_time: 0 };
            Tx::parse(&legacy::serialize(&shape, &[script_sig])).unwrap()
        };
        let refused = |l: Tx, why: &str| {
            mine(&t, HARD, vec![l.clone()]);
            let e = seen(&t.node, &leg, &spec, &json!({"txid": l.txid.to_hex(), "vout": 0})).unwrap_err();
            assert!(e.contains(why), "{e}");
            t.node.chain.disconnect_tip(t.p.chain_no).unwrap();
        };
        let least = 100_000_000 + htlc::SPEND_FEE;
        for ht in [0x01u32, 0x02, 0x03, 0x81, 0x82, 0x83] {
            let wrong_sig = legacy::sign(&other, &[9; 32], ht);
            refused(lock_of(0, least, [push(&wrong_sig), push(&owner.serialize())].concat()), "isn't signed for");
        }
        refused(lock_of(1, least, push(&custom)), "isn't signed for");
        // Signed as it should be, with the coin's own key, and paying out more than the coin holds.
        let own = |value: u64| {
            let shape = legacy::Shape { version: 1, time: None, prefix: None, inputs: vec![legacy::In { prevout: OutPoint { txid: fund.txid, vout: 2 }, sequence: u32::MAX }], outputs: vec![(value, to.clone())], lock_time: 0 };
            let pk = PublicKey::from_secret_key(SECP256K1, &other);
            let d = legacy::sighash(&shape, 0, &p2pkh_of(&pk), legacy::ALL).unwrap();
            Tx::parse(&legacy::serialize(&shape, &[[push(&legacy::sign(&other, &d, legacy::ALL)), push(&pk.serialize())].concat()])).unwrap()
        };
        refused(own(900_000_001), "pays out");
        let good = own(least);
        mine(&t, HARD, vec![good.clone()]);
        assert_eq!(seen(&t.node, &leg, &spec, &json!({"txid": good.txid.to_hex(), "vout": 0})), Ok(true));
        // A coin that can't be read is not a good one, and hides nothing of the others.
        let coin = |vout: usize| Some(arcade_chaindb::Coin { value: 900_000_000, height: 23, coinbase: false, script: fund.outputs[vout].script_pubkey.clone() });
        let two = tx(&[(fund.txid, 1), (Hash256([8; 32]), 0)], &[(least, to.clone())], 7);
        assert!(matches!(check(t.p, &good, 30, &[None]), TxCheck::Unknown(_)));
        assert!(matches!(check(t.p, &two, 30, &[coin(1), None]), TxCheck::Bad(_)));
    }

    /// A lock whose transaction isn't signed is refused.
    #[test]
    fn an_unsigned_lock_is_refused() {
        let t = doge(20);
        let (l, leg, spec, st) = lock(&t, false);
        mine(&t, HARD, vec![l.clone()]);
        let why = seen(&t.node, &leg, &spec, &st).unwrap_err();
        assert!(why.contains("isn't signed for"), "{why}");
    }
}

#[cfg(test)]
#[test]
fn a_take_goes_ahead_only_on_the_terms_shown() {
    let shown = json!({"give": {"chain": "dgbtest", "kind": "coin", "asset": null, "amount": "100"}, "get": {"chain": "peptest", "kind": "coin", "asset": null, "amount": "5"}});
    let mut o = shown.clone();
    o["id"] = json!("x");
    o["status"] = json!("open");
    assert!(same_terms(&o, &shown));
    o["get"]["amount"] = json!("5000");
    assert!(!same_terms(&o, &shown), "a bigger price");
    let mut o2 = shown.clone();
    o2["give"]["chain"] = json!("dgb");
    assert!(!same_terms(&o2, &shown), "another chain");
    assert!(!same_terms(&shown, &json!({"order": "x"})), "nothing shown matches nothing");
}

#[cfg(test)]
mod own_key_tests {
    use super::*;

    /// The secret is taken from a transaction another arcade names only when it is the one the lock's hash is of.
    #[test]
    fn a_told_secret_must_be_the_locks() {
        use arcade_wallet::htlc;
        let t = crate::sitesvc::tests::setup();
        let (a, b) = (arcade_wallet::SecretKey::from_slice(&[1; 32]).unwrap(), arcade_wallet::SecretKey::from_slice(&[2; 32]).unwrap());
        let pk = |k: &arcade_wallet::SecretKey| PublicKey::from_secret_key(SECP256K1, k).serialize().to_vec();
        let secret = vec![9u8; 32];
        let spec = Spec { hash: Sha256::digest(&secret).into(), claimer: pk(&a), refunder: pk(&b), time: 1_700_000_000, sized: true, fee: htlc::SPEND_FEE, dust: htlc::DUST, reserve: htlc::SPEND_FEE };
        let lock = spec.htlc();
        let op = OutPoint { txid: Hash256([7; 32]), vout: 1 };
        let coin = [(op, 500_000_000u64)];
        let outs = htlc::pay_out(&coin, &p2pkh_of(&PublicKey::from_secret_key(SECP256K1, &a)), htlc::SPEND_FEE).unwrap();
        let claim = Tx::parse_with(&htlc::claim(t.p, &lock, &coin, outs.clone(), &secret, &a).unwrap(), &t.p.format).unwrap();
        let leg = json!({"chain": t.p.key, "kind": "coin"});
        assert_eq!(secret_in(&leg, &spec, &claim, &op), Some(secret));
        let other = Spec { hash: [3; 32], claimer: pk(&a), refunder: pk(&b), ..spec };
        assert_eq!(secret_in(&leg, &other, &claim, &op), None, "another lock's");
        assert_eq!(secret_in(&leg, &other, &claim, &OutPoint { txid: op.txid, vout: 0 }), None, "another coin");
        let refund = Tx::parse_with(&htlc::refund(t.p, &lock, &coin, outs, &b).unwrap(), &t.p.format).unwrap();
        assert_eq!(secret_in(&leg, &other, &refund, &op), None, "a refund shows none");
    }

    /// A chain whose copy here is behind starts no swap; the copy that is up to date does.
    #[test]
    fn a_copy_that_is_behind_starts_no_swap() {
        assert_eq!(behind_by("Dogecoin", 100, 106, 60, 10_800), None);
        assert_eq!(behind_by("Dogecoin", 100, 107, 60, 10_800).unwrap(), "this arcade's copy of Dogecoin is 7 blocks behind");
        assert_eq!(behind_by("Dogecoin", 100, 100, 10_800, 10_800), None);
        assert_eq!(behind_by("Dogecoin", 100, 100, 18_000, 10_800).unwrap(), "the newest Dogecoin block here is 5 hours old");
        let t = crate::sitesvc::tests::setup();
        let (give, get_leg) = legs(&t);
        TEST_AGE.set(u64::MAX);
        let why = place(&t.node, &give, &get_leg, &Value::Null).unwrap_err();
        assert!(why.contains("hours old") && why.contains("Nothing was locked"), "{why}");
        // A running swap with a lock out says so; one with nothing out, or over, doesn't.
        let mut s = json!({"id": "b1", "step": "locked", "role": "maker", "order": {"give": give, "get": get_leg}, "maker_lock": {"txid": "11"}, "taker_lock": {}});
        assert_eq!(behind_on(&t.node, &s).len(), 2);
        s["maker_lock"] = json!({});
        assert!(behind_on(&t.node, &s).is_empty());
        TEST_AGE.set(0);
        s["maker_lock"] = json!({"txid": "11"});
        assert!(behind_on(&t.node, &s).is_empty());
        assert!(place(&t.node, &give, &get_leg, &Value::Null).is_ok());
    }

    fn legs(t: &crate::sitesvc::tests::T) -> (Value, Value) {
        let k = t.p.key;
        (json!({"chain": k, "kind": "coin", "asset": "", "amount": "500000000"}), json!({"chain": k, "kind": "coin", "asset": "", "amount": "100000000"}))
    }

    #[test]
    fn an_order_with_its_own_key_keeps_it_here_only() {
        let t = crate::sitesvc::tests::setup();
        let (give, get_leg) = legs(&t);
        let sk = [9u8; 32];
        let pay_to = arcade_ledger::address::base58check(t.p.p2pkh_version, &[4u8; 20]);
        let k = t.p.key;
        let opts = json!({"key": {k: hex::encode(sk)}, "payout": {k: pay_to}, "maker_fee": {"bps": 100, "to": {k: pay_to}}});
        let shown = place(&t.node, &give, &get_leg, &opts).unwrap();
        assert!(shown.get("own").is_none(), "what place answers carries no key");
        let id = shown["id"].as_str().unwrap();
        let kept = get(&t.node, "sorder", id).unwrap();
        assert_eq!(kept["own"]["keys"][k], hex::encode(sk), "kept here");
        assert!(own_orders(&t.node).iter().all(|o| o.get("own").is_none()));
        assert!(book(&t.node).iter().all(|o| o.get("own").is_none()));
        let sbook = answer(&t.node, "x", &json!({"op": "sbook"})).unwrap();
        assert!(!sbook.to_string().contains(&hex::encode(sk)), "the shared book never carries the key");
        // The order's key is the maker's key it shows, not this wallet's.
        let (_, pk) = key_of(&t.node, t.p, Some(&kept), "").unwrap();
        assert_eq!(pk, PublicKey::from_secret_key(SECP256K1, &arcade_wallet::SecretKey::from_slice(&sk).unwrap()));
        assert_eq!(payout(t.p, Some(&kept), vec![1]), arcade_ledger::address::script_for_address(t.p, &pay_to).unwrap());
        // 1% of 5 coins.
        assert_eq!(maker_fee(t.p, Some(&kept), 500_000_000, htlc::DUST).map(|f| f.0), Some(5_000_000));
        // Released: cancelled, key forgotten.
        let r = release(&t.node, id).unwrap();
        assert_eq!(r["status"], "released");
        assert!(get(&t.node, "sorder", id).unwrap().get("own").is_none());
    }

    #[test]
    fn an_order_with_its_own_key_is_checked() {
        let t = crate::sitesvc::tests::setup();
        let (give, get_leg) = legs(&t);
        let k = t.p.key;
        let addr = arcade_ledger::address::base58check(t.p.p2pkh_version, &[4u8; 20]);
        assert!(place(&t.node, &give, &get_leg, &json!({"key": {k: "00"}, "payout": {k: addr}})).is_err(), "a bad key");
        assert!(place(&t.node, &give, &get_leg, &json!({"key": {k: hex::encode([9u8; 32])}})).is_err(), "no payout");
        assert!(place(&t.node, &give, &get_leg, &json!({"maker_fee": {"bps": 900, "to": {k: addr}}})).is_err(), "over 5%");
        assert!(place(&t.node, &give, &get_leg, &Value::Null).is_ok(), "a plain order as before");
        // DigiDollars to an own-key order come out to a DigiDollar address it names.
        let dd = json!({"chain": k, "kind": "dd", "asset": "DD", "amount": "2500"});
        let opts = json!({"key": {k: hex::encode([9u8; 32])}, "payout": {k: addr}});
        assert!(place(&t.node, &dd, &get_leg, &opts).is_err(), "no DigiDollar payout address");
    }
}

#[cfg(test)]
mod canon_leg_tests {
    use super::*;

    /// A leg named by the chain's mesh name ("test") is shown by its key; unknown names stay as they are.
    #[test]
    fn legs_name_chains_by_key() {
        let mut o = json!({"give": {"chain": "dgbtest", "kind": "dd"}, "get": {"chain": "test", "kind": "coin"}, "own": {"keys": {}}});
        let p = public_order(&o);
        assert_eq!((p["give"]["chain"].as_str(), p["get"]["chain"].as_str()), (Some("dgbtest"), Some("peptest")));
        assert!(p.get("own").is_none());
        o["get"]["chain"] = json!("nosuchchain");
        assert_eq!(public_order(&o)["get"]["chain"], "nosuchchain");
    }
}

#[cfg(test)]
mod whole_fee_tests {
    use super::*;

    #[test]
    fn whole_unit_fees_round_up() {
        let t = crate::sitesvc::tests::setup();
        let to = arcade_ledger::address::base58check(t.p.p2pkh_version, &[4u8; 20]);
        let o = json!({"maker_fee": {"bps": 100, "to": {t.p.key: to}}});
        assert_eq!(whole_fee(Some(&o), 25, t.p).map(|f| f.0), Some(1), "1% of $25 is $1, rounded up");
        assert_eq!(whole_fee(Some(&o), 250, t.p).map(|f| f.0), Some(3), "1% of $250 is $3 (2.5 up)");
        assert_eq!(whole_fee(Some(&o), 200, t.p).map(|f| f.0), Some(2), "exact stays");
        assert_eq!(whole_fee(Some(&o), 0, t.p), None);
        assert_eq!(whole_fee(None, 100, t.p), None, "no fee on an order without one");
    }
}

#[cfg(test)]
mod account_tests {
    use super::*;

    const B_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

    /// This arcade's own wallet ("") and an added account "b" (in the account list), the own wallet active.
    fn two_accounts(t: &crate::sitesvc::tests::T) -> (String, String) {
        let app = &t.node.app;
        app.create_wallet(None).unwrap();
        app.set_active_account("b").unwrap();
        app.create_wallet(Some(B_WORDS)).unwrap();
        app.set_active_account("").unwrap();
        let _ = app.store.write(|w| w.put(arcade_app::META, b"accounts", json!([{"id": "b"}]).to_string().as_bytes()));
        let hexkey = |id: &str| hex::encode(account_key(&t.node, t.p, id).unwrap().1.serialize());
        (hexkey(""), hexkey("b"))
    }

    fn legs(t: &crate::sitesvc::tests::T) -> (Value, Value) {
        let k = t.p.key;
        (json!({"chain": k, "kind": "coin", "asset": "", "amount": "500000000"}), json!({"chain": k, "kind": "coin", "asset": "", "amount": "100000000"}))
    }

    /// An order placed under one account keeps showing (and later signing with) that account's key after a switch;
    /// a swap taken under another account belongs to that one.
    #[test]
    fn orders_and_swaps_keep_the_account_that_started_them() {
        let t = crate::sitesvc::tests::setup();
        let (a, b) = two_accounts(&t);
        assert_ne!(a, b);
        let (give, get_leg) = legs(&t);
        let shown = place(&t.node, &give, &get_leg, &Value::Null).unwrap();
        let id = shown["id"].as_str().unwrap();
        assert!(shown.get("account").is_none(), "what others see names no account");
        assert_eq!(get(&t.node, "sorder", id).unwrap()["account"], "", "placed under this arcade's own wallet");
        t.node.app.set_active_account("b").unwrap();
        let me = t.node.id_hex();
        let q = answer(&t.node, &me, &json!({"op": "squote", "order": id, "taker": me})).unwrap();
        assert_eq!(q["maker_keys"][t.p.key], a, "the order's key, not the active account's");
        // Taken while "b" is active: the swap is b's.
        let s = take(&t.node, &me, id, Some(&shown)).unwrap();
        assert_eq!(s["account"], "b");
        assert_eq!(s["taker_keys"][t.p.key], b);
        t.node.app.set_active_account("").unwrap();
        let mut rec = get(&t.node, "swap", s["id"].as_str().unwrap()).unwrap();
        assert_eq!(hex::encode(signer(&t.node, t.p, &mut rec, None).unwrap().1.serialize()), b, "b signs b's swap while the own wallet is active");
        // The maker's side of a swap of the own wallet's order, with b active.
        t.node.app.set_active_account("b").unwrap();
        let mut m = json!({"role": "maker", "account": "", "maker_keys": {t.p.key: a}});
        assert_eq!(hex::encode(signer(&t.node, t.p, &mut m, None).unwrap().1.serialize()), a);
    }

    /// A key the swap's locks don't name is never used; a swap from before swaps named their account finds its own.
    #[test]
    fn a_swap_signs_only_with_the_key_its_locks_name() {
        let t = crate::sitesvc::tests::setup();
        let (a, b) = two_accounts(&t);
        let mut wrong = json!({"role": "taker", "account": "", "taker_keys": {t.p.key: b}});
        assert!(signer(&t.node, t.p, &mut wrong, None).unwrap_err().contains("not the one"));
        let mut old = json!({"role": "taker", "taker_keys": {t.p.key: b}});
        assert_eq!(hex::encode(signer(&t.node, t.p, &mut old, None).unwrap().1.serialize()), b);
        assert_eq!(old["account"], "b", "found once, then kept");
        let mut old_own = json!({"role": "maker", "maker_keys": {t.p.key: a}});
        signer(&t.node, t.p, &mut old_own, None).unwrap();
        assert_eq!(old_own["account"], "");
    }

    /// The account signed out: its swap says so plainly and signs nothing; added back, it signs again.
    #[test]
    fn a_swap_of_a_signed_out_account_waits_for_it() {
        let t = crate::sitesvc::tests::setup();
        let (_, b) = two_accounts(&t);
        let mut s = json!({"role": "taker", "account": "b", "taker_keys": {t.p.key: b}, "step": "waiting"});
        t.node.app.drop_account("b").unwrap();
        let e = signer(&t.node, t.p, &mut s, None).unwrap_err();
        assert!(e.contains("not on this arcade now") && e.contains("refund"), "{e}");
        assert_eq!(s["step"], "waiting", "nothing given up");
        t.node.app.set_active_account("b").unwrap();
        t.node.app.create_wallet(Some(B_WORDS)).unwrap();
        t.node.app.set_active_account("").unwrap();
        assert_eq!(hex::encode(signer(&t.node, t.p, &mut s, None).unwrap().1.serialize()), b);
        // A legacy order (no account named) runs as the active account, as it did.
        assert_eq!(order_account(&t.node, &json!({})), "");
        assert_eq!(order_account(&t.node, &json!({"account": "b"})), "b");
    }

    /// A taker claims the maker's lock only with half the order's time left (at least 120 s / 3 blocks).
    #[test]
    fn a_taker_claims_only_with_time_to_spare() {
        let (secs, at) = (4 * 3600, 1_000_000);
        assert!(claim_time_left(false, false, at + 7200, at, secs, 150));
        assert!(!claim_time_left(false, false, at + 7199, at, secs, 150));
        assert!(!claim_time_left(false, false, at + 121, at, secs, 150), "2 minutes was enough before; not now");
        assert!(claim_time_left(false, false, at + 120, at, 60, 150), "a short test lock: 120 s still the floor");
        assert!(!claim_time_left(false, false, at + 119, at, 60, 150));
        // The ARCADE chain: 48 blocks of 150 s for 4 hours' half; 3 blocks at least.
        assert!(claim_time_left(true, false, 1000 + 49, 1000, secs, 150));
        assert!(!claim_time_left(true, false, 1000 + 48, 1000, secs, 150));
        assert!(!claim_time_left(true, false, 1000 + 4, 1000, secs, 150), "3 blocks was enough before; not now");
        assert!(claim_time_left(true, false, 1000 + 4, 1000, 300, 150));
        assert!(!claim_time_left(true, false, 1000 + 3, 1000, 300, 150));
    }

    /// On a chain whose miners set the time a refund opens by, 2 hours aren't enough: they may be 2 hours early.
    #[test]
    fn locks_leave_time_for_a_clock_set_ahead() {
        let (h, at) = (3_600, 1_000_000);
        assert!(claim_time_left(false, true, at + 9_000, at, 4 * h, 150) && !claim_time_left(false, true, at + 8_999, at, 4 * h, 150));
        assert_eq!([lock_gap(false, false), lock_gap(false, true), lock_gap(true, true), lock_gap(true, false)], [4 * h, 5 * h, 3 * h, 2 * h]);
        // A taker's own lock leaves the maker its whole time and the gap, with 2 hours to be mined and told of.
        for gap in [2 * h, 3 * h, 4 * h, 5 * h] {
            let t = at + taker_secs(4 * h, gap);
            assert!(t >= at + 8 * h);
            assert_eq!(maker_end(at + 2 * h, t, gap), Some(at + 6 * h));
        }
        // An older arcade's 8 hours, told of half an hour later: the maker's lock ends sooner instead.
        assert_eq!(maker_end(at + h / 2, at + 8 * h, 4 * h), Some(at + 4 * h));
        // What was taken before (6 hours left): the maker's refund would open as the taker's could.
        assert_eq!(maker_end(at, at + 6 * h, 4 * h), None);
        assert_eq!(taker_secs(24 * h, 5 * h), 48 * h, "a maker's longer time: twice that, as before");
    }

    #[test]
    fn a_token_or_inscription_leg_needs_its_chain_installed() {
        let p = crate::chains::find("doge").unwrap();
        for kind in ["token", "token20", "ord"] {
            assert!(read_here(p, kind, true).unwrap_err().contains("installed") && read_here(p, kind, false).is_ok());
        }
        assert!(read_here(p, "coin", true).is_ok() && read_here(p, "dd", true).is_ok());
    }

    #[test]
    fn a_chain_without_time_locks_is_not_swapped() {
        let of = |key: &str| fee_rule_ok(&json!({"chain": key, "kind": "coin"}));
        for key in ["wjk", "kot"] {
            assert!(of(key).unwrap_err().contains("can't be swapped"), "{key}");
        }
        for key in ["doge", "dogetest", "pep", "peptest", "flop", "shic", "lky", "bel", "jkc", "dgb", "dgbtest", "btc", "btctest", "ltc", "ltctest", "arctest"] {
            assert!(of(key).is_ok(), "{key}: {:?}", of(key));
        }
    }

    /// Holds belong to the asking arcade: never for a taker name of another, never stretched by asking again, a few per
    /// arcade, and an arcade whose hold ran out waits its turn.
    #[test]
    fn order_holds_are_bound_to_the_asking_arcade() {
        let t = crate::sitesvc::tests::setup();
        two_accounts(&t);
        let (give, get_leg) = legs(&t);
        let ids: Vec<String> = (0..4).map(|_| place(&t.node, &give, &get_leg, &Value::Null).unwrap()["id"].as_str().unwrap().to_string()).collect();
        let quote = |peer: &str, taker: &str, id: &str| answer(&t.node, peer, &json!({"op": "squote", "order": id, "taker": taker}));
        assert!(quote("pa", "pb", &ids[0]).is_err(), "a hold for another arcade's name");
        assert!(quote("", "", &ids[0]).is_err());
        quote("pa", "pa", &ids[0]).unwrap();
        assert!(quote("pc", "pc", &ids[0]).unwrap_err().contains("taking that order"), "one taker at a time");
        // Asking again keeps the hold it has.
        let mut o = get(&t.node, "sorder", &ids[0]).unwrap();
        let until = now() + 100;
        o["held_until"] = json!(until);
        put(&t.node, "sorder", &o);
        quote("pa", "pa", &ids[0]).unwrap();
        assert_eq!(get(&t.node, "sorder", &ids[0]).unwrap()["held_until"], json!(until), "not stretched");
        // A website's visitors count as its own takers, up to HOLDS_PER_PEER orders at once.
        quote("pa", "pa:v1", &ids[1]).unwrap();
        quote("pa", "pa:v2", &ids[2]).unwrap();
        assert!(quote("pa", "pa:v3", &ids[3]).unwrap_err().contains("holds 3 orders"));
        quote("pc", "pc", &ids[3]).unwrap();
        // pa's hold on order 0 ran out: pa waits, others may hold it.
        let mut o = get(&t.node, "sorder", &ids[0]).unwrap();
        o["held_until"] = json!(now() - 1);
        put(&t.node, "sorder", &o);
        assert!(quote("pa", "pa", &ids[0]).unwrap_err().contains("ran out"));
        quote("pd", "pd", &ids[0]).unwrap();
        // A taker tells of its own lock only.
        let told = answer(&t.node, "pc", &json!({"op": "slocked", "order": ids[0], "hash": "00", "taker": "pd"}));
        assert!(told.unwrap_err().contains("own lock"));
    }

    /// A taker whose lock step failed lets go of its hold: open to others at once, to its own arcade (a website's next
    /// visitor too) after LETGO_SECS, never another taker's hold.
    #[test]
    fn a_taker_lets_go_of_its_hold() {
        let t = crate::sitesvc::tests::setup();
        two_accounts(&t);
        let (give, get_leg) = legs(&t);
        let id = place(&t.node, &give, &get_leg, &Value::Null).unwrap()["id"].as_str().unwrap().to_string();
        let quote = |peer: &str, taker: &str| answer(&t.node, peer, &json!({"op": "squote", "order": id, "taker": taker}));
        let letgo = |peer: &str, taker: &str| answer(&t.node, peer, &json!({"op": "sletgo", "order": id, "taker": taker}));
        quote("pa", "pa:v1").unwrap();
        assert!(letgo("pc", "pa:v1").is_err(), "only its own arcade lets go");
        assert_eq!(letgo("pa", "pa:v2").unwrap()["let_go"], Value::Null, "another visitor's hold stays");
        assert!(quote("pc", "pc").unwrap_err().contains("taking that order"));
        assert_eq!(letgo("pa", "pa:v1").unwrap()["let_go"], true);
        assert!(quote("pa", "pa:v2").unwrap_err().contains("let go of that order just now"));
        quote("pc", "pc").unwrap();
        // pc lets go too; once pa's short wait is over it holds it again.
        letgo("pc", "pc").unwrap();
        let mut o = get(&t.node, "sorder", &id).unwrap();
        o["let_go_by"] = json!("pa");
        o["let_go_until"] = json!(now() - 1);
        put(&t.node, "sorder", &o);
        quote("pa", "pa:v2").unwrap();
    }
}

#[cfg(test)]
mod borrowed_tests {
    use super::*;

    /// Borrowed = installed, batch 7: a token lock on a borrowed chain is checked against the transfer note the arcades
    /// keeping the tokens index read; those that have it must agree (tick, owner, amount), and none having it means wait.
    #[test]
    fn a_lent_transfer_note_is_taken_where_the_keepers_agree() {
        let n = |amt: &str| json!({"note": {"tick": "pepe", "owner": "Lock1", "amt": amt}});
        let a = |v: Value, by: &str| (v, by.to_string());
        let got = agreed_note(&[a(n("100"), "x"), a(json!({"note": null}), "y"), a(n("100"), "z")]).unwrap().unwrap();
        assert_eq!(got["amt"], "100");
        assert!(agreed_note(&[a(n("100"), "x"), a(n("90"), "y")]).unwrap_err().contains("disagree"));
        assert!(agreed_note(&[a(json!({"note": null}), "x")]).unwrap().is_none(), "nobody has read it yet");
        assert!(agreed_note(&[]).unwrap().is_none());
    }

    /// A leg on a chain this arcade neither keeps nor borrows is still refused, saying so; the home chain kept here goes.
    #[test]
    fn a_leg_is_on_a_chain_kept_or_borrowed() {
        let t = crate::sitesvc::tests::setup();
        let other = crate::chains::all().into_iter().find(|p| p.key != t.p.key && !crate::chains::kept(&t.node, p) && !crate::borrow::is_borrowed(p.key)).unwrap();
        let e = leg_ok(&t.node, &json!({"chain": other.key, "kind": "coin", "amount": "1"})).unwrap_err();
        assert!(e.contains("neither installed nor borrowed"), "{e}");
        assert!(leg_ok(&t.node, &json!({"chain": t.p.key, "kind": "coin", "amount": "1"})).is_ok());
    }
}

#[cfg(test)]
mod fee_tests {
    use super::*;

    fn lock_fee(node: &Node, key: &str) -> (u64, u64) {
        let p = crate::chains::find(key).unwrap();
        let sk = arcade_wallet::SecretKey::from_slice(&[7; 32]).unwrap();
        let own = p2pkh_of(&PublicKey::from_secret_key(SECP256K1, &sk));
        let coin = Utxo { outpoint: OutPoint { txid: Hash256([9; 32]), vout: 0 }, value: 100_000_000, script: own.clone() };
        // What lock_step makes for a 100,000-unit coin leg: the amount and the claim's fee, to a P2SH script.
        let mut lock = vec![0xa9, 0x14];
        lock.extend_from_slice(&[3; 20]);
        lock.push(0x87);
        let tx = build(node, p, &sk, vec![], vec![coin], vec![TxOutSpec { value: 100_000 + htlc::SPEND_FEE, script: lock }], &own).unwrap();
        let size = 10 + 148 + 9 + 23 + 34;
        let f = crate::coinsend::fee_policy(p);
        (100_000_000 - tx.outputs.iter().map(|o| o.value).sum::<u64>(), arcade_wallet::tx::fee_for_size(p, size, f.fallback_per_kb.max(f.floor_per_kb)))
    }

    /// A lock transaction (and an inscription or token send, which use the same `build`) pays the chain's own fee
    /// for its size on Bitcoin and Litecoin, not a flat 0.01 coin; on the Dogecoin family 0.01 is the chain's fee.
    #[test]
    fn build_pays_the_chains_own_fee() {
        let t = crate::sitesvc::tests::setup();
        for key in ["btc", "ltc"] {
            let (paid, policy) = lock_fee(&t.node, key);
            assert_eq!(paid, policy, "{key}");
            assert_eq!(paid, 4_480, "{key}");
        }
        assert_eq!(lock_fee(&t.node, "doge"), (1_000_000, 1_000_000));
        // The ARCADE chain: no 0.01 floor (its pool asks MIN_FEE_PER_KB by the byte); a lock pays twice the pool's
        // least for its size, and swaps go on there.
        let arc = arcade_arc::store::chain_params(&arcade_arc::params::TESTNET, &Hash256::ZERO);
        assert_eq!(fee_floor(arc), 0);
        assert!(fixed_spend(arc) && spend_fee(&t.node, arc) == htlc::SPEND_FEE);
        let sk = arcade_wallet::SecretKey::from_slice(&[7; 32]).unwrap();
        let own = p2pkh_of(&PublicKey::from_secret_key(SECP256K1, &sk));
        let coin = Utxo { outpoint: OutPoint { txid: Hash256([9; 32]), vout: 0 }, value: 100_000_000, script: own.clone() };
        let mut lock = vec![0xa9, 0x14];
        lock.extend_from_slice(&[3; 20]);
        lock.push(0x87);
        let tx = build(&t.node, arc, &sk, vec![], vec![coin], vec![TxOutSpec { value: 100_000 + htlc::SPEND_FEE, script: lock }], &own).unwrap();
        let paid = 100_000_000 - tx.outputs.iter().map(|o| o.value).sum::<u64>();
        assert_eq!(paid, 44_800);
        assert!(paid * 1_000 >= arcade_arc::params::MIN_FEE_PER_KB * tx.encode_legacy().len() as u64);
    }

    /// A lock holds the fixed 0.01 coin for its claim only where that is the chain's own size of fee; elsewhere the
    /// chain's own rate for a claim's size. A token lock is still built around 0.01 coin, so it starts only there.
    #[test]
    fn a_claim_fee_is_fixed_only_where_0_01_coin_is_the_chains_own() {
        let t = crate::sitesvc::tests::setup();
        for key in ["doge", "pep", "peptest", "lky", "wjk", "flop", "shic", "kot", "dgb", "dgbtest"] {
            let p = crate::chains::find(key).unwrap();
            assert!(fixed_spend(p) && spend_fee(&t.node, p) == htlc::SPEND_FEE && spend_dust(p) == htlc::DUST, "{key}");
            // The list is the chains whose own rate for a kB is 0.01 coin or more (what v0.1.207 worked out).
            assert!(crate::coinsend::fee_policy(p).fallback_per_kb >= htlc::SPEND_FEE, "{key}");
        }
        for (key, fee) in [("btc", 7_000), ("ltc", 7_000), ("bel", 3_500), ("jkc", 70_000)] {
            let p = crate::chains::find(key).unwrap();
            assert!(!fixed_spend(p) && crate::coinsend::fee_policy(p).fallback_per_kb < htlc::SPEND_FEE, "{key}");
            assert_eq!(spend_fee(&t.node, p), fee, "{key}");
            assert!(fee_rule_ok(&json!({"chain": key, "kind": "coin"})).is_ok() && fee_rule_ok(&json!({"chain": key, "kind": "ord"})).is_ok());
            let e = fee_rule_ok(&json!({"chain": key, "kind": "token20"})).unwrap_err();
            assert!(e.contains("token swaps are not offered on") && e.contains("Nothing was locked"), "{e}");
        }
        assert!(fee_rule_ok(&json!({"chain": "doge", "kind": "token20"})).is_ok());
    }

    /// A swap with a leg on Litecoin: the maker's quote names the fee its locks hold for a claim, the taker checks
    /// it and both lock, check and spend by it. An arcade that doesn't know the term (before v0.1.208) is refused
    /// before anybody locks, as a taker and as a maker.
    #[test]
    fn a_swap_names_the_claim_fee_where_it_is_not_fixed() {
        let t = crate::sitesvc::tests::setup();
        crate::borrow::mark_for_test("ltc", true);
        crate::borrow::put_state_for_test(&t.node, "ltc", &json!({"floor": 2_900_000, "tip": 2_900_200}));
        let ltc = json!({"chain": "ltc", "kind": "coin", "asset": null, "amount": "100000"});
        let home = json!({"chain": t.p.key, "kind": "coin", "asset": null, "amount": "100000000"});
        let run = || -> Result<(), String> {
            let placed = place(&t.node, &ltc, &home, &Value::Null)?;
            let id = placed["id"].as_str().unwrap().to_string();
            // An older taker asks without saying it reads the term: no quote, no hold.
            let old = answer(&t.node, "pc", &json!({"op": "squote", "order": id, "taker": "pc"})).unwrap_err();
            assert!(old.contains("v0.1.208 or later") && old.contains("Nothing was locked"), "{old}");
            assert!(get(&t.node, "sorder", &id).unwrap()["held_by"].as_str().unwrap_or("").is_empty());
            // What the quote names (the quote itself needs a wallet's keys, which this test has none of).
            let o = get(&t.node, "sorder", &id).unwrap();
            let quote = json!({"order": public_order(&o), "maker_keys": {}, "maker_secs": 3600, "spend": spend_term(&t.node, &o, None)?});
            assert_eq!(quote["spend"], json!({"ltc": 7_000}));
            // The taker: an older maker's quote names no fee; one far off this arcade's own is refused too.
            let mut q = quote.clone();
            q["spend"] = Value::Null;
            assert!(take_quoted(&t.node, "maker", None, &q).unwrap_err().contains("a version before v0.1.208"));
            for bad in [300, 70_001, 1_000_000] {
                q["spend"] = json!({"ltc": bad});
                assert!(take_quoted(&t.node, "maker", None, &q).unwrap_err().contains("is not one this arcade takes"), "{bad}");
            }
            // The relay floor is enough to be passed on, not to be mined before a refund opens.
            q["spend"] = json!({"ltc": 6_999});
            assert!(take_quoted(&t.node, "maker", None, &q).unwrap_err().contains("is not one this arcade takes"));
            assert!(list(&t.node, "swap").is_empty());
            // The term as the maker checks it when the taker tells of its lock.
            assert_eq!(spend_term(&t.node, &o, Some(&json!({"ltc": 9_000})))?, json!({"ltc": 9_000}));
            assert!(spend_term(&t.node, &o, Some(&Value::Null)).is_err());
            Ok(())
        };
        let r = run();
        crate::borrow::mark_for_test("ltc", false);
        r.unwrap();
        // Both locks' terms: the named fee and the chain's own dust on Litecoin, the fixed 0.01 coin on the home chain;
        // a swap begun before v0.1.208 (no term) keeps 0.01 coin on both.
        let k = hex::encode([2u8; 33]);
        let mut s = json!({"id": hex::encode([5u8; 32]), "order": {"give": ltc, "get": home}, "maker_keys": {"ltc": k, t.p.key: k}, "taker_keys": {"ltc": k, t.p.key: k},
                           "taker_time": 9, "maker_time": 8, "spend": {"ltc": 9_000}});
        let (taker, maker) = specs(&s).unwrap();
        assert_eq!((maker.fee, maker.dust, maker.reserve), (9_000, 1_000, 18_000));
        assert_eq!((taker.fee, taker.dust, taker.reserve), (htlc::SPEND_FEE, htlc::DUST, RESERVE));
        s["spend"] = Value::Null;
        let (_, maker) = specs(&s).unwrap();
        assert_eq!((maker.fee, maker.dust, maker.reserve), (htlc::SPEND_FEE, htlc::DUST, RESERVE));
        // A claim out of a Litecoin lock of 100,000 and the named fee pays the 100,000 out; under the dust line, nothing.
        let op = OutPoint { txid: Hash256([9; 32]), vout: 0 };
        assert_eq!(htlc::pay_out_least(&[(op, 109_000)], &[0x51], 9_000, 1_000).unwrap()[0].0, 100_000);
        assert!(htlc::pay_out_least(&[(op, 9_999)], &[0x51], 9_000, 1_000).is_err());
        // A coin leg is at least the chain's own dust there, not 0.01 coin.
        assert!(coin_leg_ok(&json!({"chain": "ltc", "kind": "coin", "amount": "1000"})).is_ok());
        assert!(coin_leg_ok(&json!({"chain": "ltc", "kind": "coin", "amount": "999"})).unwrap_err().contains("at least 1000 units"));
    }

    /// A coin leg under 0.01 coin starts no swap: its lock (the amount and SPEND_FEE) could not pay for its own claim
    /// or refund, so the coins would stay in it.
    #[test]
    fn a_coin_leg_under_the_least_a_lock_pays_out_starts_no_swap() {
        let t = crate::sitesvc::tests::setup();
        let op = OutPoint { txid: Hash256([9; 32]), vout: 0 };
        assert!(htlc::pay_out(&[(op, 999_999 + htlc::SPEND_FEE)], &[0x51], htlc::SPEND_FEE).is_err());
        assert!(htlc::pay_out(&[(op, 1_000_000 + htlc::SPEND_FEE)], &[0x51], htlc::SPEND_FEE).is_ok());
        let leg = |amount: &str| json!({"chain": t.p.key, "kind": "coin", "asset": null, "amount": amount});
        for (give, get_leg) in [(leg("999999"), leg("100000000")), (leg("100000000"), leg("999999"))] {
            assert!(place(&t.node, &give, &get_leg, &Value::Null).unwrap_err().contains("at least 0.01 coin"));
            let quote = json!({"order": {"id": "aa", "give": give, "get": get_leg}, "maker_keys": {}, "maker_secs": 3600});
            assert!(take_quoted(&t.node, "maker", None, &quote).unwrap_err().contains("at least 0.01 coin"));
        }
        assert!(list(&t.node, "sorder").is_empty() && list(&t.node, "swap").is_empty());
        assert!(place(&t.node, &leg("1000000"), &leg("100000000"), &Value::Null).is_ok());
    }

    /// The approval card's fee for a swap: the lock transaction's fee and what the lock holds for its claim.
    #[test]
    fn a_swap_card_shows_its_lock_and_claim_fees() {
        let t = crate::sitesvc::tests::setup();
        let leg = |chain: &str, kind: &str| json!({"chain": chain, "kind": kind, "asset": "x", "amount": "100000"});
        assert_eq!(lock_cost(&t.node, &leg("doge", "coin")), 1_000_000 + htlc::SPEND_FEE);
        // An inscription's lock: its small coin as an output adds the soft-dust 0.01 to the 0.01 fee (as build pays).
        assert_eq!(lock_cost(&t.node, &leg("doge", "ord")), 1_000_000 + SOFT_DUST + RESERVE);
        assert_eq!(lock_cost(&t.node, &leg("dgb", "ord")), 404_000 + RESERVE);
        assert!(lock_cost(&t.node, &leg("dgb", "coin")) > htlc::SPEND_FEE);
        // Off the fixed-fee chains: the lock's own fee and the chain's fee for the claim, not 0.01 BTC.
        assert_eq!(lock_cost(&t.node, &leg("btc", "coin")), 4_480 + 7_000);
        assert_eq!(lock_cost(&t.node, &leg("btc", "ord")), arcade_wallet::tx::fee_for_size(crate::chains::find("btc").unwrap(), 10 + 296 + 64 + 34, 20_000) + 14_000);
        let place = json!({"op": "swap_place", "give": leg("doge", "coin"), "get": leg(t.p.key, "coin")});
        assert_eq!(crate::marketsvc::build_request(&t.node, &place, false).unwrap().1, 2_000_000);
    }
}

#[cfg(test)]
mod refund_watch_tests {
    use super::*;
    use crate::sitesvc::tests::{block, p2pkh, setup, tx, T};
    use arcade_chain::Block;

    const SECRET: [u8; 32] = [9u8; 32];

    /// A maker's swap at "locked" whose lock ended 700 s ago, both locks in block 3 (the maker's 5 coins at output 0,
    /// the taker's 1 coin at output 1, lasting two more hours). The swap, block 3 and the taker's key.
    fn ended_swap(t: &T) -> (Value, Block, arcade_wallet::SecretKey) {
        ended_swap_as(t, false)
    }

    /// [`ended_swap`]; `long`: the taker named its key's uncompressed form (65 bytes), as arcades before v0.1.246 took it.
    fn ended_swap_as(t: &T, long: bool) -> (Value, Block, arcade_wallet::SecretKey) {
        t.node.app.create_wallet(None).unwrap();
        let k = t.p.key;
        let (_, mpk) = account_key(&t.node, t.p, "").unwrap();
        let tsk = arcade_wallet::SecretKey::from_slice(&[5u8; 32]).unwrap();
        let tpk = PublicKey::from_secret_key(SECP256K1, &tsk);
        let leg = |amount: &str| json!({"chain": k, "kind": "coin", "asset": "", "amount": amount});
        let mut s = json!({"id": hex::encode(Sha256::digest(SECRET)), "role": "maker", "peer": "x", "account": "", "sized": true,
                           "order": {"id": "o1", "give": leg("500000000"), "get": leg("100000000")},
                           "maker_keys": {k: hex::encode(mpk.serialize())}, "taker_keys": {k: if long { hex::encode(tpk.serialize_uncompressed()) } else { hex::encode(tpk.serialize()) }},
                           "maker_time": now() - 700, "taker_time": now() + 7200, "step": "locked"});
        let (tspec, mspec) = specs(&s).unwrap();
        let locks = tx(&[(t.spend.txid, 0)], &[(500_000_000, mspec.script("coin").unwrap()), (100_000_000, tspec.script("coin").unwrap())], 7);
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap().hash;
        let b3 = block(tip, vec![tx(&[], &[(5000, p2pkh(3))], 3), locks.clone()], now());
        t.node.chain.connect_blocks(t.p, &[b3.clone()]).unwrap();
        s["maker_lock"] = json!({"step": "locked", "txid": locks.txid.to_hex(), "vout": 0, "time": mspec.time});
        s["taker_lock"] = json!({"step": "locked", "txid": locks.txid.to_hex(), "vout": 1});
        (s, b3, tsk)
    }

    /// One more block on `prev` holding `txs`.
    fn mine(t: &T, prev: &Block, txs: Vec<Tx>) {
        let mut all = vec![tx(&[], &[(5000, p2pkh(3))], 4)];
        all.extend(txs);
        t.node.chain.connect_blocks(t.p, &[block(prev.hash(), all, now())]).unwrap();
    }

    /// The taker's claim of the maker's lock, signed with the taker's key: it shows the secret.
    fn taker_claim(t: &T, s: &Value, tsk: &arcade_wallet::SecretKey) -> Tx {
        let (_, mspec) = specs(s).unwrap();
        let coins = [(OutPoint { txid: h256(&s["maker_lock"]["txid"]).unwrap(), vout: 0 }, 500_000_000u64)];
        let outs = htlc::pay_out(&coins, &p2pkh(8), htlc::SPEND_FEE).unwrap();
        Tx::parse_with(&htlc::claim(t.p, &mspec.htlc(), &coins, outs, &SECRET, tsk).unwrap(), &t.p.format).unwrap()
    }

    /// The maker's refund is sent, and a claim by the taker is mined instead (2026-12-03 review, apps-3): the maker
    /// keeps watching its lock after the refund is sent, reads the secret off the claim and takes the taker's lock.
    /// Before, the swap was "refunded" the moment the refund was sent and never looked at again: the taker kept both.
    #[test]
    fn a_claim_that_wins_over_the_makers_refund_is_answered() {
        let t = setup();
        let (mut s, b3, tsk) = ended_swap(&t);
        step(&t.node, &mut s).unwrap();
        assert!(s["refund_tx"].is_string(), "the refund is sent: {s}");
        assert_eq!(s["step"], "refunding", "sent is not yet refunded");
        assert!(!settled(&s), "still watched");
        // Still only waiting: nothing changes.
        step(&t.node, &mut s).unwrap();
        assert_eq!((&s["step"], &s["claim_tx"]), (&json!("refunding"), &Value::Null));
        mine(&t, &b3, vec![taker_claim(&t, &s, &tsk)]);
        assert_eq!(depth(&t.node, t.p, &h256(&s["refund_tx"]).unwrap()), 0, "the refund lost");
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "claiming", "{s}");
        // The maker's claim spends the taker's lock with the secret from the chain.
        let claim = tx_of(&t.node, t.p, &h256(&s["claim_tx"]).unwrap()).unwrap();
        assert_eq!(claim.inputs[0].prevout, OutPoint { txid: h256(&s["taker_lock"]["txid"]).unwrap(), vout: 1 });
    }

    /// The taker's claim pushes the secret with OP_PUSHDATA4 (consensus takes it; only relay policy wants minimal
    /// pushes, so a miner can put it in a block). The maker reads the secret off it all the same and takes the taker's
    /// lock; before, it found no secret, called the swap "refunded" and the taker kept both (2026-12-03 review, wallet-3).
    #[test]
    fn a_claim_with_a_pushdata4_secret_is_answered() {
        let t = setup();
        let (mut s, b3, tsk) = ended_swap(&t);
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "refunding");
        let mut claim = taker_claim(&t, &s, &tsk);
        let ss = claim.inputs[0].script_sig.clone();
        let at = ss.windows(33).position(|w| w[0] == 32 && w[1..] == SECRET[..]).expect("the secret's direct push");
        let mut odd = ss[..at].to_vec();
        odd.extend_from_slice(&[0x4e, 32, 0, 0, 0]);
        odd.extend_from_slice(&ss[at + 1..]);
        claim.inputs[0].script_sig = odd;
        mine(&t, &b3, vec![claim]);
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "claiming", "{s}");
    }

    /// A claim by a 65-byte key shows its secret like any other: a swap begun with one is answered.
    #[test]
    fn a_claim_by_an_uncompressed_key_is_answered() {
        let t = setup();
        let (mut s, b3, tsk) = ended_swap_as(&t, true);
        mine(&t, &b3, vec![taker_claim(&t, &s, &tsk)]);
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "claiming", "{s}");
    }

    #[test]
    fn the_other_sides_keys_are_compressed_points() {
        let o = json!({"give": {"chain": "ltc"}, "get": {"chain": "pep"}});
        let k = PublicKey::from_secret_key(SECP256K1, &arcade_wallet::SecretKey::from_slice(&[5u8; 32]).unwrap());
        let (short, long) = (hex::encode(k.serialize()), hex::encode(k.serialize_uncompressed()));
        assert!(keys_ok(&o, &json!({"ltc": short, "pep": short})).is_ok());
        for bad in [json!({"ltc": short, "pep": long}), json!({"ltc": long, "pep": short}), json!({"ltc": short}), json!({"ltc": short, "pep": format!("02{}", "ff".repeat(32))}), json!({"ltc": short, "pep": format!("04{}", &short[2..])}), Value::Null] {
            assert!(keys_ok(&o, &bad).is_err(), "{bad}");
        }
    }

    /// A spend of the taker's lock that doesn't check out doesn't keep this side's claim from going out, whatever form
    /// the lock has; nor does the taker's own refund signed long before its time.
    #[test]
    fn a_worthless_spend_does_not_hold_up_a_claim() {
        for long in [false, true] {
            let t = setup();
            let (mut s, b3, tsk) = ended_swap_as(&t, long);
            let (tspec, _) = specs(&s).unwrap();
            let coins = [(OutPoint { txid: h256(&s["taker_lock"]["txid"]).unwrap(), vout: 1 }, 100_000_000u64)];
            let outs = htlc::pay_out(&coins, &p2pkh(8), htlc::SPEND_FEE).unwrap();
            let early = Tx::parse_with(&htlc::refund(t.p, &tspec.htlc(), &coins, outs.clone(), &tsk).unwrap(), &t.p.format).unwrap();
            let other = arcade_wallet::SecretKey::from_slice(&[6u8; 32]).unwrap();
            let bad = Tx::parse_with(&htlc::refund(t.p, &tspec.htlc(), &coins, outs, &other).unwrap(), &t.p.format).unwrap();
            // As a linked arcade relays them (coreshare): what can't be checked here is passed on and remembered.
            for x in [&early, &bad] {
                match crate::mempoolshare::sort(&t.node, t.p, x) {
                    Ok(Some(_)) => crate::mempoolshare::pass_on(&t.node, t.p, x.raw.clone()),
                    Ok(None) => assert!(!crate::mempoolshare::add(&t.node, t.p, x), "one that isn't valid yet is not pooled"),
                    Err(_) => {}
                }
            }
            mine(&t, &b3, vec![taker_claim(&t, &s, &tsk)]);
            step(&t.node, &mut s).unwrap();
            assert_eq!(s["step"], "claiming", "{s}");
            // The claim as an installed chain sends it, which checks it first.
            let claim = tx_of(&t.node, t.p, &h256(&s["claim_tx"]).unwrap()).unwrap();
            let _ = t.node.chain.mempool_remove(t.p, &claim.txid);
            free_lock(&t.node, t.p, &claim);
            assert!(crate::mempoolshare::sort(&t.node, t.p, &claim).is_ok(), "{:?}", crate::mempoolshare::sort(&t.node, t.p, &claim).err());
        }
    }

    /// On a borrowed chain a lender's word that something waits which spends this side's lock, with no secret in it,
    /// doesn't stand in for this side's refund; one that shows the secret is used at once.
    #[test]
    fn a_pushed_spend_is_not_this_sides_refund() {
        let t = setup();
        let (mut s, _, tsk) = ended_swap(&t);
        let p = crate::chains::find("bel").unwrap();
        crate::borrow::mark_for_test(p.key, true);
        for side in ["maker_keys", "taker_keys"] {
            s[side][p.key] = s[side][t.p.key].clone();
        }
        let leg = json!({"chain": p.key, "kind": "coin", "asset": "", "amount": "500000000"});
        s["order"]["give"] = leg.clone();
        let (_, spec) = specs(&s).unwrap();
        let op = OutPoint { txid: Hash256([0xb1; 32]), vout: 0 };
        let st = json!({"step": "locked", "txid": op.txid.to_hex(), "vout": 0});
        let mut fake = tx(&[(op.txid, 0)], &[(400_000_000, p2pkh(0x5a))], 1);
        fake.raw = { let mut x = fake.clone(); x.inputs[0].script_sig = vec![0x51]; x.raw };
        crate::borrow::push_for_test(p, &p2pkh(0x5a), &fake.raw);
        assert!(!matches!(lock_spend(&t.node, &leg, &spec, &st), Ok(Some(_))), "a spend nobody checked");
        assert!(!crate::borrow::waiting_spent(p.key).contains(&op), "nor is the lock spent by it");
        // The other side's real claim, pushed the same way.
        let coins = [(op, 500_000_000u64)];
        let outs = htlc::pay_out(&coins, &p2pkh(0x5a), htlc::SPEND_FEE).unwrap();
        let claim = htlc::claim(p, &spec.htlc(), &coins, outs, &SECRET, &tsk).unwrap();
        crate::borrow::push_for_test(p, &p2pkh(0x5a), &claim);
        assert_eq!(lock_spend(&t.node, &leg, &spec, &st).unwrap().and_then(|x| x.1), Some(SECRET.to_vec()));
        crate::borrow::mark_for_test(p.key, false);
    }

    /// The refund itself gets into a block: only then is the swap "refunded".
    #[test]
    fn a_refund_counts_once_a_block_holds_it() {
        let t = setup();
        let (mut s, b3, _) = ended_swap(&t);
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "refunding");
        let refund = tx_of(&t.node, t.p, &h256(&s["refund_tx"]).unwrap()).unwrap();
        mine(&t, &b3, vec![refund]);
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "refunded");
        assert!(settled(&s) && s["claim_tx"].is_null());
    }

    /// The block that held the maker's refund gives way to one that holds the taker's claim: answered, as long as the
    /// taker's lock stands, without a restart; and said once in the event log.
    #[test]
    fn a_refund_whose_block_gives_way_is_watched_again() {
        let t = setup();
        let (mut s, b3, tsk) = ended_swap(&t);
        s["at"] = json!(arcade_app::now());
        put(&t.node, "swap", &s);
        let id = s["id"].as_str().unwrap().to_string();
        let kept = || get(&t.node, "swap", &id).unwrap();
        tick(&t.node);
        let refund = tx_of(&t.node, t.p, &h256(&kept()["refund_tx"]).unwrap()).unwrap();
        mine(&t, &b3, vec![refund]);
        tick(&t.node);
        assert_eq!(kept()["step"], "refunded");
        assert!(still_watched(&t.node, &kept()));
        let said = || t.node.app.events_after(None, 2000).unwrap().iter().filter(|(_, e)| e.kind == "swaps").count();
        tick(&t.node);
        assert_eq!((kept()["step"].clone(), said()), (json!("refunded"), 1), "said once");
        // Watched no longer once the taker's lock has ended, or a week on; a taker's own refund isn't.
        for (k, v) in [("taker_time", json!(now() - 700)), ("at", json!(1)), ("role", json!("taker"))] {
            let mut x = kept();
            x[k] = v;
            assert!(!still_watched(&t.node, &x), "{k}");
        }
        t.node.chain.disconnect_tip(t.p.chain_no).unwrap();
        mine(&t, &b3, vec![taker_claim(&t, &s, &tsk)]);
        tick(&t.node);
        assert_eq!(kept()["step"], "claiming", "{}", kept());
        mine_claim(&t, &kept());
        tick(&t.node);
        assert_eq!(kept()["step"], "claimed");
    }

    /// The loop's round takes a "refunding" swap on (it is not skipped as over), from the stored record.
    #[test]
    fn a_refunding_swap_is_not_skipped() {
        let t = setup();
        let (s, b3, tsk) = ended_swap(&t);
        put(&t.node, "swap", &s);
        let id = s["id"].as_str().unwrap();
        tick(&t.node);
        let kept = get(&t.node, "swap", id).unwrap();
        assert_eq!(kept["step"], "refunding");
        assert_eq!(running_for(&t.node, ""), 1, "still running for its account");
        mine(&t, &b3, vec![taker_claim(&t, &s, &tsk)]);
        tick(&t.node);
        let kept = get(&t.node, "swap", id).unwrap();
        assert_eq!(kept["step"], "claiming", "{kept}");
        assert_eq!(running_for(&t.node, ""), 1, "sent is not yet claimed");
        mine_claim(&t, &kept);
        tick(&t.node);
        assert_eq!(get(&t.node, "swap", id).unwrap()["step"], "claimed");
        assert_eq!(running_for(&t.node, ""), 0);
    }

    /// A block holding the claim `s` sent, on the tip.
    fn mine_claim(t: &T, s: &Value) {
        let claim = tx_of(&t.node, t.p, &h256(&s["claim_tx"]).unwrap()).unwrap();
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap().hash;
        t.node.chain.connect_blocks(t.p, &[block(tip, vec![tx(&[], &[(5000, p2pkh(3))], 9), claim], now())]).unwrap();
    }

    /// The maker's claim is sent and the taker's refund gets into a block instead: the swap says so and stops, never
    /// "swap done" (it was "claimed" from the moment the claim was sent).
    #[test]
    fn a_claim_that_loses_to_a_refund_is_not_a_done_swap() {
        let t = setup();
        let (mut s, b3, tsk) = ended_swap(&t);
        // The taker's own lock has ended too.
        mine(&t, &b3, vec![taker_claim(&t, &s, &tsk)]);
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "claiming", "{s}");
        let sent = s["claim_tx"].clone();
        step(&t.node, &mut s).unwrap();
        assert_eq!((&s["step"], &s["claim_tx"]), (&json!("claiming"), &sent), "waits for its block");
        let (tspec, _) = specs(&s).unwrap();
        let coins = [(OutPoint { txid: h256(&s["taker_lock"]["txid"]).unwrap(), vout: 1 }, 100_000_000u64)];
        let outs = htlc::pay_out(&coins, &p2pkh(8), htlc::SPEND_FEE).unwrap();
        let refund = Tx::parse_with(&htlc::refund(t.p, &tspec.htlc(), &coins, outs, &tsk).unwrap(), &t.p.format).unwrap();
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap().hash;
        let after = tspec.time + 1; // (a block past the taker's lock)
        t.node.chain.connect_blocks(t.p, &[block(tip, vec![tx(&[], &[(5000, p2pkh(3))], 9), refund], after)]).unwrap();
        for _ in 0..2 {
            step(&t.node, &mut s).unwrap();
        }
        assert_eq!(s["step"], "failed", "{s}");
        assert!(s["last"].as_str().unwrap().contains("took its lock back"), "{s}");
    }

    /// What a claim no block takes pays next.
    #[test]
    fn a_waiting_claim_pays_more_within_bounds() {
        let p = crate::chains::find("btc").unwrap();
        assert!(replaces(p) && !replaces(crate::chains::find("ltc").unwrap()));
        assert_eq!(raised_fee(p, 10_000_000, 7_000, None), Some(10_500));
        // What the pool pays now, when that is more: 100 sat/vB.
        assert_eq!(raised_fee(p, 10_000_000, 7_000, Some(100_000)), Some(35_000));
        // Never over 500 sat/vB or a quarter of the swap, and not again once there.
        assert_eq!(raised_fee(p, 10_000_000, 170_000, Some(900_000)), Some(175_000));
        assert_eq!(raised_fee(p, 10_000_000, 175_000, Some(900_000)), None);
        assert_eq!(raised_fee(p, 40_000, 7_000, Some(100_000)), Some(10_000));
        assert_eq!(raised_fee(p, 40_000, 10_000, None), None);
    }

    /// A swap an older build stored as "refunded" when its refund was only sent is watched again from the start; one
    /// whose refund is in a block, or that is older than a week, is left alone.
    #[test]
    fn a_swap_marked_refunded_too_early_is_watched_again() {
        let t = setup();
        let (mut s, b3, tsk) = ended_swap(&t);
        s["at"] = json!(arcade_app::now());
        step(&t.node, &mut s).unwrap();
        // As the older build left it.
        s["step"] = json!("refunded");
        put(&t.node, "swap", &s);
        let mut old = s.clone();
        old["id"] = json!(hex::encode([7u8; 32]));
        old["at"] = json!(arcade_app::now() - REWATCH_SECS - 60);
        put(&t.node, "swap", &old);
        rewatch(&t.node);
        let id = s["id"].as_str().unwrap();
        assert_eq!(get(&t.node, "swap", id).unwrap()["step"], "refunding");
        assert_eq!(get(&t.node, "swap", old["id"].as_str().unwrap()).unwrap()["step"], "refunded", "over a week old");
        // The taker's claim won meanwhile: answered on the next round.
        mine(&t, &b3, vec![taker_claim(&t, &s, &tsk)]);
        tick(&t.node);
        let kept = get(&t.node, "swap", id).unwrap();
        assert_eq!(kept["step"], "claiming");
        // An older build called it claimed here: watched again from the start, until a block holds the claim.
        let mut old = kept.clone();
        old["step"] = json!("claimed");
        old.as_object_mut().unwrap().remove("secret");
        put(&t.node, "swap", &old);
        rewatch(&t.node);
        assert_eq!(get(&t.node, "swap", id).unwrap()["step"], "claiming");
        mine_claim(&t, &kept);
        tick(&t.node);
        assert_eq!(get(&t.node, "swap", id).unwrap()["step"], "claimed");
        rewatch(&t.node);
        assert_eq!(get(&t.node, "swap", id).unwrap()["step"], "claimed", "in a block: left alone");
        // Over: the event log says so, once (the window's notice comes from it).
        let swaps: Vec<String> = t.node.app.events_after(None, 2000).unwrap().into_iter().filter(|(_, e)| e.kind == "swaps").map(|(_, e)| e.text).collect();
        assert_eq!(swaps.len(), 1, "{swaps:?}");
        assert!(swaps[0].starts_with("swap done: you got "), "{swaps:?}");
        tick(&t.node);
        assert_eq!(t.node.app.events_after(None, 2000).unwrap().iter().filter(|(_, e)| e.kind == "swaps").count(), 1, "a settled swap isn't stepped again");

        // A refund a block holds: "refunded" stays.
        let t = setup();
        let (mut s, b3, _) = ended_swap(&t);
        s["at"] = json!(arcade_app::now());
        step(&t.node, &mut s).unwrap();
        mine(&t, &b3, vec![tx_of(&t.node, t.p, &h256(&s["refund_tx"]).unwrap()).unwrap()]);
        s["step"] = json!("refunded");
        put(&t.node, "swap", &s);
        rewatch(&t.node);
        assert_eq!(get(&t.node, "swap", s["id"].as_str().unwrap()).unwrap()["step"], "refunded");
    }

    /// The taker's own refund the same way: "refunding" when sent, "refunded" once a block holds it.
    #[test]
    fn the_takers_refund_counts_once_a_block_holds_it() {
        let t = setup();
        t.node.app.create_wallet(None).unwrap();
        let k = t.p.key;
        let (_, tpk) = account_key(&t.node, t.p, "").unwrap();
        let mpk = PublicKey::from_secret_key(SECP256K1, &arcade_wallet::SecretKey::from_slice(&[5u8; 32]).unwrap());
        let leg = |amount: &str| json!({"chain": k, "kind": "coin", "asset": "", "amount": amount});
        let mut s = json!({"id": hex::encode(Sha256::digest(SECRET)), "role": "taker", "peer": "x", "account": "", "sized": true,
                           "order": {"id": "o1", "give": leg("500000000"), "get": leg("100000000")},
                           "maker_keys": {k: hex::encode(mpk.serialize())}, "taker_keys": {k: hex::encode(tpk.serialize())},
                           "taker_time": now() - 700, "step": "waiting"});
        let (tspec, _) = specs(&s).unwrap();
        let lock = tx(&[(t.spend.txid, 0)], &[(100_000_000, tspec.script("coin").unwrap())], 7);
        let tip = t.node.chain.tip(t.p.chain_no).unwrap().unwrap().hash;
        let b3 = block(tip, vec![tx(&[], &[(5000, p2pkh(3))], 3), lock.clone()], now());
        t.node.chain.connect_blocks(t.p, &[b3.clone()]).unwrap();
        s["taker_lock"] = json!({"step": "locked", "txid": lock.txid.to_hex(), "vout": 0});
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "refunding", "{s}");
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "refunding", "waiting in the pool");
        mine(&t, &b3, vec![tx_of(&t.node, t.p, &h256(&s["refund_tx"]).unwrap()).unwrap()]);
        step(&t.node, &mut s).unwrap();
        assert_eq!(s["step"], "refunded");
    }
}

#[cfg(test)]
mod quote_time_tests {
    use super::*;

    fn quote(t: &crate::sitesvc::tests::T, secs: Value) -> Value {
        let leg = |amount: &str| json!({"chain": t.p.key, "kind": "coin", "asset": null, "amount": amount});
        json!({"order": {"id": "o1", "give": leg("500000000"), "get": leg("100000000")}, "maker_keys": {}, "maker_secs": secs})
    }

    /// A maker's quote sets how long the taker's own lock runs (twice its time, four times with an ARCADE leg), and
    /// the taker's refund is closed until then. A quote asking for more than 24 h is refused before anything is
    /// locked; before, a quote of 500,000,000 s froze the taker's coins for 31 years, and 3,000,000,000 s overflowed
    /// (2026-12-03 review, wallet-4).
    #[test]
    fn a_quote_asking_for_too_long_a_lock_is_refused() {
        let t = crate::sitesvc::tests::setup();
        for secs in [json!(500_000_000u64), json!(3_000_000_000u64), json!(MAKER_SECS_MAX + 1), json!(0)] {
            let e = take_quoted(&t.node, "maker", None, &quote(&t, secs.clone())).unwrap_err();
            assert!(e.contains("nothing was locked") && (e.contains("at most 24 h") || e.contains("at least 1 s")), "{secs}: {e}");
        }
        assert!(list(&t.node, "swap").is_empty(), "no swap was started");
        // A website visitor's quote (swap.quote) also has a least: its page cuts its claim margin from the maker's time.
        assert!(quote_secs(&json!({"maker_secs": OUTSIDE_SECS_LEAST - 1}), OUTSIDE_SECS_LEAST).unwrap_err().contains("at least 1800 s"));
        assert_eq!(quote_secs(&json!({"maker_secs": OUTSIDE_SECS_LEAST}), OUTSIDE_SECS_LEAST), Ok(1800));
        assert_eq!(quote_secs(&json!({}), OUTSIDE_SECS_LEAST), Ok(4 * 3600));
        // A sent refund nothing shows as the lock's spender is sent again only after RESEND_SECS.
        assert!(resend_due(&json!({})) && !resend_due(&json!({"refund_at": arcade_app::now()})));
        assert!(resend_due(&json!({"refund_at": arcade_app::now() - RESEND_SECS})));
        // An honest 4 h (and the 24 h limit itself) passes the time check: what stops it here is only that this test
        // arcade has no wallet signed in.
        for secs in [json!(4 * 3600), json!(MAKER_SECS_MAX)] {
            let r = take_quoted(&t.node, "maker", None, &quote(&t, secs.clone()));
            assert!(r.as_ref().err().is_none_or(|e| !e.contains("at most 24 h")), "{secs}: {r:?}");
        }
    }
}

#[cfg(test)]
mod address_kind_tests {
    use super::*;
    use arcade_wallet::keys::AddrKind;

    /// Swap reads and spends every address kind of the wallet (2026-12-19: "the swap app is only seeing legacy
    /// addresses"): a coin on each of Legacy, nested and native SegWit and Taproot is counted, a lock bigger than any
    /// one of them spends several, each input signed by its own kind's key, change back to the Legacy address. An
    /// order's own key still pays from its own addresses alone.
    #[test]
    fn swap_pays_from_every_address_kind() {
        use crate::sitesvc::tests::{block, setup_with, tx};
        let t = setup_with(|p| {
            p.key = "ltcregtest";
            p.net = "dgbreg";
            p.format.segwit = true;
            p.bech32_hrp = Some("rltc");
            p.p2sh_version = 58;
        });
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
        let k0 = node.app.tag_key(p, 0).unwrap().0;
        let addrs = crate::coinsend::own_addresses(node, p, &k0);
        let addr = |kd: AddrKind| addrs.iter().find(|(k, _)| *k == kd).unwrap().1[0].clone();
        // 0.3 on each kind's receiving address.
        let outs: Vec<(u64, Vec<u8>)> = AddrKind::ALL.iter().map(|&kd| (30_000_000, addr(kd).1)).collect();
        let fund = tx(&[(t.spend.txid, 0)], &outs, 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, crate::sitesvc::tests::p2pkh(3))], 4), fund.clone()], 4)]).unwrap();

        let ac = account_coins(node, p, "").unwrap();
        let mut seen: Vec<u32> = ac.coins.iter().filter(|u| u.outpoint.txid == fund.txid).map(|u| u.outpoint.vout).collect();
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2, 3], "every kind's coin is read");
        assert_eq!(ac.keys.len(), AddrKind::ALL.len());
        for kd in AddrKind::ALL {
            assert!(ac.scripts.iter().any(|(a, _)| *a == addr(kd).0), "{kd:?}'s address is listed");
        }
        // Before: the Legacy key's own addresses only (its P2PKH and P2WPKH), so 1 of the 4.
        let (sk, pk) = wallet_key(node, p).unwrap();
        assert_eq!(ac.keys[0], sk, "slot 0's Legacy key first: the swap key");
        assert_eq!(coins(node, p, &pk).iter().filter(|u| u.outpoint.txid == fund.txid).count(), 1);

        // A lock of 1 coin: more than any one kind holds, so it spends several kinds, each input verified.
        let w = pay_with(node, p, None, Some(""), &(sk, pk));
        assert_eq!(w.keys.len(), AddrKind::ALL.len());
        let own = crate::coinsend::key_scripts(p, &pk)[0].1.clone();
        let mut lock = vec![0xa9, 0x14];
        lock.extend_from_slice(&[3; 20]);
        lock.push(0x87);
        let tx = build_keys(node, p, &w.keys, vec![], w.coins.clone(), vec![TxOutSpec { value: 100_000_000, script: lock.clone() }], &own).unwrap();
        let spent: Vec<Utxo> = tx.inputs.iter().map(|i| w.coins.iter().find(|u| u.outpoint == i.prevout).unwrap().clone()).collect();
        let kinds_spent = spent.iter().filter(|u| u.outpoint.txid == fund.txid).count();
        assert!(kinds_spent >= 2, "spent {kinds_spent} of the kinds' coins");
        assert_eq!(arcade_wallet::verify::all(p, &tx, &spent), Ok(()));
        assert_eq!(tx.outputs[0].script_pubkey, lock);

        // An order with its own key pays from that key's addresses alone.
        let other = arcade_wallet::SecretKey::from_slice(&[5; 32]).unwrap();
        let o = json!({"own": {"keys": {p.key: hex::encode(other.secret_bytes())}}});
        let ow = pay_with(node, p, Some(&o), Some(""), &(other, PublicKey::from_secret_key(SECP256K1, &other)));
        assert_eq!((ow.keys.len(), ow.coins.len()), (1, 0));
        // A key that isn't the account's swap key: the same.
        let nw = pay_with(node, p, None, Some(""), &(other, PublicKey::from_secret_key(SECP256K1, &other)));
        assert_eq!(nw.keys, vec![other]);
    }

    /// A running swap's list entry says how far each sent lock is (confirmations, of how many a claim needs); a
    /// finished one doesn't, and the secret never shows.
    #[test]
    fn a_running_swap_lists_its_locks_confirmations() {
        use crate::sitesvc::tests::setup;
        let t = setup();
        let (node, p) = (&t.node, t.p);
        let leg = json!({"chain": p.key, "kind": "coin", "asset": "", "amount": "1000"});
        let s = json!({"id": "s1", "step": "waiting", "role": "taker", "secret": "00", "order": {"give": leg, "get": leg},
                       "taker_lock": {"step": "locked", "txid": t.spend.txid.to_hex(), "vout": 0}, "maker_lock": {"step": "start"}});
        let v = progress(node, &s);
        assert_eq!(v["taker_lock"]["needs"], json!(p.lock_confirms()));
        assert_eq!(v["taker_lock"]["depth"], json!(money_depth(node, p, &t.spend.txid)));
        assert!(v["maker_lock"].is_null(), "no lock sent yet: nothing said");
        put(node, "swap", &s);
        let mut done = s.clone();
        done["id"] = json!("s2");
        done["step"] = json!("claimed");
        put(node, "swap", &done);
        let all = swaps(node);
        let one = |id: &str| all.iter().find(|x| x["id"] == id).unwrap().clone();
        assert!(one("s1")["progress"]["taker_lock"].is_object() && one("s2")["progress"].is_null());
        assert!(all.iter().all(|x| x.get("secret").is_none()));
    }

    /// My orders lists every open swap order with its account and venue; taken, cancelled and released ones don't.
    #[test]
    fn my_orders_list_every_open_swap_order_with_its_account() {
        use crate::sitesvc::tests::setup;
        let t = setup();
        let node = &t.node;
        let leg = json!({"chain": t.p.key, "kind": "coin", "asset": "", "amount": "1000"});
        for (id, st, acct) in [("o1", "open", Some("acct2")), ("o2", "open", None), ("o3", "cancelled", None)] {
            let mut o = json!({"id": id, "give": leg, "get": leg, "status": st, "created": 1, "own": {"keys": {}}});
            if let Some(a) = acct {
                o["account"] = json!(a);
            }
            put(node, "sorder", &o);
        }
        let all = own_orders_all(node);
        let ids: Vec<&str> = all.iter().map(|o| o["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["o1", "o2"]);
        assert_eq!((all[0]["account"].as_str(), all[1]["account"].as_str()), (Some("acct2"), Some(node.app.active_account().as_str())));
        assert!(all.iter().all(|o| o["venue"] == "swap" && o.get("own").is_none()));
    }

    /// A lock that couldn't pay for its own claim is refused before this side locks anything.
    #[test]
    fn a_lock_too_small_to_claim_is_refused() {
        use crate::sitesvc::tests::{p2pkh, tx};
        let (lock, other) = (p2pkh(8), p2pkh(9));
        let spec = |reserve: u64| Spec { hash: [1; 32], claimer: vec![2; 33], refunder: vec![3; 33], time: 0, sized: false, fee: htlc::SPEND_FEE, dust: htlc::DUST, reserve };
        let t = |outs: &[(u64, &Vec<u8>)]| tx(&[(Hash256([7; 32]), 0)], &outs.iter().map(|(v, s)| (*v, (*s).clone())).collect::<Vec<_>>(), 0);
        let ok = |kind: &str, vout: usize, outs: &[(u64, &Vec<u8>)]| lock_pays(kind, 1_000, 546, &spec(RESERVE), &t(outs), vout, &lock).is_ok();
        // Dollars: the reserve an arcade locks, whichever output it is; the largest is what a claim spends.
        assert!(ok("dd", 0, &[(0, &lock), (ddlock::RESERVE, &lock)]));
        assert!(!ok("dd", 0, &[(0, &lock), (21_000_000, &lock)]));
        assert!(!ok("dd", 0, &[(0, &lock), (ddlock::RESERVE, &other)]));
        let two = t(&[(0, &lock), (1_000, &lock), (ddlock::RESERVE, &lock)]);
        assert_eq!(dd_reserve(&two, &lock, 0), Some((2, ddlock::RESERVE)));
        // The dollar output's own DGB doesn't count as the reserve, even when it is the larger.
        assert!(!ok("dd", 0, &[(ddlock::RESERVE, &lock)]));
        assert!(!ok("dd", 1, &[(1_000, &lock), (ddlock::RESERVE, &lock)]));
        assert_eq!(dd_reserve(&t(&[(2 * ddlock::RESERVE, &lock), (ddlock::RESERVE, &lock)]), &lock, 0), Some((1, ddlock::RESERVE)));
        // An inscription or a token note: first output, with the claim's fee beside it.
        for kind in ["ord", "token20"] {
            assert!(ok(kind, 0, &[(POSTAGE, &lock), (RESERVE, &lock)]));
            assert!(!ok(kind, 0, &[(POSTAGE, &lock), (POSTAGE, &lock)]));
            assert!(!ok(kind, 0, &[(POSTAGE, &lock)]));
            assert!(!ok(kind, 1, &[(POSTAGE, &lock), (RESERVE, &lock)]), "{kind}: another output named as the lock");
        }
        // A chain whose fee isn't fixed: an inscription lock holds the swap's own reserve.
        assert!(lock_pays("ord", 1, 546, &spec(4_000), &t(&[(546, &lock), (4_000, &lock)]), 0, &lock).is_ok());
        assert!(lock_pays("ord", 1, 546, &spec(4_000), &t(&[(546, &lock), (3_999, &lock)]), 0, &lock).is_err());
        // An inscribed coin whose claim the network wouldn't pass on.
        for kind in ["ord", "token20"] {
            assert!(lock_pays(kind, 1, 546, &spec(4_000), &t(&[(545, &lock), (RESERVE, &lock)]), 0, &lock).unwrap_err().contains("never passed on"));
        }
        let least = |k: &str| least_inscribed(crate::chains::find(k).unwrap());
        assert_eq!([least("btc"), least("dgb"), least("jkc"), least("ltc"), least("doge"), least("pep")], [546, 5_460, 5_460, 5_460, 100_000, 100_000]);
        // A ledger token's coin, and a coin leg's fee.
        assert!(ok("token", 0, &[(LEDGER_COIN, &lock)]) && !ok("token", 0, &[(LEDGER_COIN - 1, &lock)]));
        assert!(ok("coin", 0, &[(1_000 + htlc::SPEND_FEE, &lock)]) && !ok("coin", 0, &[(1_000, &lock)]));
        assert!(!ok("coin", 0, &[(9_000_000, &other)]) && !ok("coin", 5, &[(9_000_000, &lock)]));
    }
}
