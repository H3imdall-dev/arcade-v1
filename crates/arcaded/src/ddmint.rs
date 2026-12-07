//! DigiDollar mints and redeems in the Wallet (dd.stats, dd.mint, dd.vaults, dd.redeem), with no DigiByte Core:
//! the price, the system's health and the minting rules come from DigiByte's own blocks, as DigiByte Core 9.26.7's
//! consensus reads them (arcade_wallet::ddmint for the transactions; ~/dd-mint/SPEC.md for the rules and sources).
//!
//! - Price: the oracle bundle in a block's coinbase. Consensus prices a mint or a redeem with the bundle of the very
//!   block it is in, so what is shown is the newest one on the chain; a new 40-block epoch may bring another, and a
//!   mint locks a margin over the least for that.
//! - Health: the open vaults' DGB at that price over the dollars they minted, from a scan of every block since
//!   DigiDollar began (installed DigiByte only; kept and carried forward block by block). Borrowed DigiByte doesn't
//!   hold those blocks: health shows as not read there, and a mint assumes 150% or more (the network refuses one
//!   that is short; nothing is lost).
//! - Rules: no mint under 100% health, none while the price is 20% or more off its recent median (the volatility
//!   rule), $100 to $100,000, tiers 0 to 9. A redeem burns the minted dollars (more under 100% health).

use crate::node::Node;
use arcade_chain::params::{by_key, ChainParams};
use arcade_chain::{Block, Hash256, OutPoint, Tx};
use arcade_ledger::digidollar::{mint_vault, oracle_bundle, reference_price, volatility_paused, OracleBundle};
use arcade_wallet::ddmint::{self as dm, Vault, TIERS};
use arcade_wallet::secp256k1::XOnlyPublicKey;
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

type R = Result<Value, String>;

/// The margin a mint locks over the least collateral at the newest price: the next block may carry a newer bundle
/// (DigiByte Core's own wallet adds 1%).
const MARGIN_PCT: u64 = 3;

/// DigiDollarHeight: where open-vault accounting starts (Core kernel/chainparams.cpp).
fn start_height(p: &ChainParams) -> u32 {
    if p.key == "dgb" {
        23_869_440
    } else {
        600
    }
}

fn chain_of(key: Option<&str>) -> Result<&'static ChainParams, String> {
    let p = by_key(key.filter(|k| !k.is_empty()).unwrap_or("dgb")).ok_or("unknown chain")?;
    if !matches!(p.key, "dgb" | "dgbtest") {
        return Err("DigiDollar lives on DigiByte (dgb) and its test chain (dgbtest)".into());
    }
    Ok(p)
}

fn installed(node: &Node, p: &ChainParams) -> bool {
    !crate::borrow::is_borrowed(p.key) && (p.chain_no == node.params.chain_no || node.extra.lock().unwrap().contains_key(p.key))
}

fn tip(node: &Node, p: &ChainParams) -> Result<u32, String> {
    if crate::borrow::is_borrowed(p.key) {
        return crate::borrow::tip(node, p.key).ok_or_else(|| format!("{} isn't followed here yet", p.name));
    }
    Ok(node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.ok_or_else(|| format!("{} has no blocks here yet", p.name))?.height)
}

/// Blocks by height, from this arcade's copy or (borrowed, or a pruned body) from the arcades and peers that hold them.
fn blocks(node: &Node, p: &'static ChainParams, heights: &[u32]) -> Result<Vec<(u32, Block)>, String> {
    if crate::borrow::is_borrowed(p.key) {
        return crate::borrow::checked_blocks(node, p, heights);
    }
    let mut out = Vec::new();
    let mut fetch = Vec::new();
    for &h in heights {
        let Some(hash) = node.chain.hash_at(p.chain_no, h).map_err(|e| e.to_string())? else { continue };
        match node.chain.block_raw(p.chain_no, &hash).map_err(|e| e.to_string())? {
            Some(raw) => out.push((h, Block::parse_with(&raw, &p.format).map_err(|e| e.to_string())?)),
            None => fetch.push((h, hash)),
        }
    }
    for part in fetch.chunks(40) {
        let got = crate::shares::fetch_blocks(node, p, &part.iter().map(|x| x.1).collect::<Vec<_>>())?;
        for (b, (h, _)) in got.into_iter().zip(part) {
            out.push((*h, b));
        }
    }
    // In height order, whichever came from this arcade's copy and whichever was fetched: the vault scan applies a
    // spend only after its mint.
    out.sort_by_key(|x| x.0);
    Ok(out)
}

/// Bundles read so far: (chain, height) -> (block hash, its bundle if any).
fn bundle_cache() -> std::sync::MutexGuard<'static, HashMap<(&'static str, u32), (Hash256, Option<OracleBundle>)>> {
    static C: OnceLock<Mutex<HashMap<(&'static str, u32), (Hash256, Option<OracleBundle>)>>> = OnceLock::new();
    C.get_or_init(Default::default).lock().unwrap()
}

/// The bundles of these heights (None where a block has none), cached by block hash (a reorg reads again).
fn bundles(node: &Node, p: &'static ChainParams, heights: &[u32]) -> Result<Vec<(u32, Option<OracleBundle>)>, String> {
    let mut need = Vec::new();
    let mut out = HashMap::new();
    for &h in heights {
        let hash = if crate::borrow::is_borrowed(p.key) { crate::borrow::header_id(node, p, h) } else { node.chain.hash_at(p.chain_no, h).map_err(|e| e.to_string())? };
        match (hash, bundle_cache().get(&(p.key, h))) {
            (Some(x), Some((y, b))) if x == *y => {
                out.insert(h, *b);
            }
            _ => need.push(h),
        }
    }
    for (h, b) in blocks(node, p, &need)? {
        let bundle = b.txs.first().and_then(oracle_bundle);
        bundle_cache().insert((p.key, h), (b.id, bundle));
        out.insert(h, bundle);
    }
    Ok(heights.iter().filter_map(|h| out.get(h).map(|b| (*h, *b))).collect())
}

/// What the chain says now: the newest bundle (its height), the volatility reference for the next block, and how
/// many of the last 240 blocks carried a bundle.
struct Oracle {
    tip: u32,
    newest: Option<(u32, OracleBundle)>,
    reference: Option<u64>,
    recent: usize,
}

fn oracle(node: &Node, p: &'static ChainParams) -> Result<Oracle, String> {
    let tip = tip(node, p)?;
    let floor = start_height(p);
    // The newest bundle: the last 240 blocks, newest first.
    let recent: Vec<u32> = (tip.saturating_sub(239).max(floor)..=tip).rev().collect();
    let got = bundles(node, p, &recent)?;
    let newest = got.iter().find_map(|(h, b)| b.map(|b| (*h, b)));
    let count = got.iter().filter(|(_, b)| b.is_some()).count();
    // The reference for block tip+1: bundle prices from (tip+1)-240 down to (tip+1)-1440, at most 15 (volatility.cpp).
    let next = tip + 1;
    let (hi, lo) = (next.saturating_sub(240), next.saturating_sub(1440).max(floor));
    let mut prices = Vec::new();
    let mut h = hi;
    while h >= lo && prices.len() < 15 && hi >= lo {
        let from = h.saturating_sub(59).max(lo);
        let range: Vec<u32> = (from..=h).rev().collect();
        for (_, b) in bundles(node, p, &range)? {
            if let Some(b) = b {
                prices.push(b.price);
                if prices.len() == 15 {
                    break;
                }
            }
        }
        if from == lo || from == 0 {
            break;
        }
        h = from - 1;
    }
    Ok(Oracle { tip, newest, reference: reference_price(&prices), recent: count })
}

// ---------------- open vaults (system health) ----------------

/// The open vaults of a chain as of a block, carried forward block by block from DigiDollarHeight.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Scan {
    height: u32,
    hash: String,
    /// "txid:vout" -> [cents, sats, lock height, tier, owner hex]
    vaults: HashMap<String, (i64, u64, i64, i64, String)>,
}

fn scan_key(p: &ChainParams) -> Vec<u8> {
    format!("dd_vaults_scan:{}", p.key).into_bytes()
}

fn load_scan(node: &Node, p: &ChainParams) -> Scan {
    node.app.store.read(|r| r.get(arcade_app::META, &scan_key(p))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn save_scan(node: &Node, p: &ChainParams, s: &Scan) {
    if let Ok(v) = serde_json::to_vec(s) {
        let _ = node.app.store.write(|w| w.put(arcade_app::META, &scan_key(p), &v));
    }
}

fn scanning() -> std::sync::MutexGuard<'static, HashMap<&'static str, String>> {
    static S: OnceLock<Mutex<HashMap<&'static str, String>>> = OnceLock::new();
    S.get_or_init(Default::default).lock().unwrap()
}

/// Carry the scan forward to the tip (installed DigiByte), in the background; a reorg under it starts it again.
fn advance(node: &Node, p: &'static ChainParams) {
    if !installed(node, p) || scanning().contains_key(p.key) {
        return;
    }
    scanning().insert(p.key, "starting".into());
    let Some(node) = crate::borrow::node_handle() else {
        scanning().remove(p.key);
        return;
    };
    std::thread::spawn(move || {
        let r = run_scan(&node, p);
        if let Err(e) = r {
            let _ = node.app.event("wallet", &format!("DigiDollar vault scan on {} stopped: {e}", p.name));
        }
        scanning().remove(p.key);
    });
}

fn run_scan(node: &Node, p: &'static ChainParams) -> Result<(), String> {
    let mut s = load_scan(node, p);
    let floor = start_height(p);
    // A block under the kept height that isn't the one it was kept at: start again.
    if s.height > 0 {
        let at = node.chain.hash_at(p.chain_no, s.height).map_err(|e| e.to_string())?.map(|h| h.to_hex());
        if at.as_deref() != Some(s.hash.as_str()) {
            s = Scan::default();
        }
    }
    let tip = tip(node, p)?;
    let mut h = if s.height == 0 { floor } else { s.height + 1 };
    while h <= tip {
        let to = (h + 499).min(tip);
        let hs: Vec<u32> = (h..=to).collect();
        for (height, b) in blocks(node, p, &hs)? {
            for tx in b.txs.iter().skip(1) {
                for i in &tx.inputs {
                    s.vaults.remove(&format!("{}:{}", i.prevout.txid.to_hex(), i.prevout.vout));
                }
                if let Some(v) = mint_vault(tx) {
                    s.vaults.insert(format!("{}:{}", tx.txid.to_hex(), v.vout), (v.cents, v.collateral, v.lock_height, v.tier, hex::encode(v.owner)));
                }
            }
            s.height = height;
            s.hash = b.id.to_hex();
        }
        h = to + 1;
        scanning().insert(p.key, format!("{} of {}", h.saturating_sub(floor), tip.saturating_sub(floor) + 1));
        if (h - floor) % 5_000 < 500 || h > tip {
            save_scan(node, p, &s);
        }
    }
    save_scan(node, p, &s);
    Ok(())
}

/// Health at `price` from the scan, if it is at the tip (or one block behind).
fn health_of(node: &Node, p: &'static ChainParams, price: u64, tip: u32) -> (Option<u64>, Value) {
    if !installed(node, p) {
        return lent_health(node, p, price);
    }
    advance(node, p);
    let s = load_scan(node, p);
    let (c, d): (u128, u128) = s.vaults.values().fold((0, 0), |(c, d), v| (c + v.1 as u128, d + v.0 as u128));
    let h = dm::health(c, d, price);
    // Within a few blocks of the tip counts as read: health moves slowly, and the scan catches up in the background.
    let current = s.height + 10 >= tip;
    let doing = scanning().get(p.key).cloned();
    let info = json!({"state": if current { "read" } else { "reading" }, "progress": doing, "as_of": s.height, "vaults": s.vaults.len(),
                      "collateral": c.to_string(), "minted_cents": d.to_string(), "health": h});
    (current.then_some(h), info)
}

// ---------------- borrowed: lenders' vault sums ----------------

/// What this arcade answers a borrower (crate::rpc `arcade_ddvaults`): its vault scan's sums, and the vaults of one
/// owner key (x-only, hex) when asked. Only from a scan read to within 10 blocks of the tip.
pub fn lent(node: &Node, p: &'static ChainParams, owner: Option<&str>) -> Result<Value, String> {
    if !installed(node, p) {
        return Err(format!("{} isn't installed here", p.name));
    }
    advance(node, p);
    let tip = tip(node, p)?;
    let s = load_scan(node, p);
    if s.height == 0 || s.height + 10 < tip {
        return Err(format!("the vault scan here is at block {} of {tip}", s.height));
    }
    let (c, d): (u128, u128) = s.vaults.values().fold((0, 0), |(c, d), v| (c + v.1 as u128, d + v.0 as u128));
    let mine: Vec<&String> = owner.map(|o| s.vaults.iter().filter(|(_, v)| v.4 == o).map(|(k, _)| k).take(500).collect()).unwrap_or_default();
    Ok(json!({"node": node.id_hex(), "height": s.height, "hash": s.hash, "vaults": s.vaults.len(), "collateral": c.to_string(), "minted_cents": d.to_string(), "mine": mine}))
}

/// Lenders' answers to `arcade_ddvaults` (up to three, one per network), kept a minute.
fn lent_answers(node: &Node, p: &'static ChainParams, owner: Option<&str>) -> Vec<(String, Value)> {
    type Kept = HashMap<(&'static str, Option<String>), (std::time::Instant, Vec<(String, Value)>)>;
    static K: OnceLock<Mutex<Kept>> = OnceLock::new();
    let key = (p.key, owner.map(String::from));
    if let Some((at, v)) = K.get_or_init(Default::default).lock().unwrap().get(&key) {
        if at.elapsed().as_secs() < 60 {
            return v.clone();
        }
    }
    let params = json!([owner.map(|o| json!({"owner": o})).unwrap_or(json!({}))]);
    // One answer per arcade: a lender reached directly and through another arcade ("via:") is still one.
    let mut arcades = std::collections::HashSet::new();
    let got: Vec<(String, Value)> = crate::borrow::ask_each(node, p, "arcade_ddvaults", params, 3).into_iter()
        .filter_map(|(a, r)| r.ok().map(|v| (a, v)))
        .filter(|(a, v)| arcades.insert(v["node"].as_str().map(String::from).unwrap_or_else(|| a.clone())))
        .collect();
    K.get_or_init(Default::default).lock().unwrap().insert(key, (std::time::Instant::now(), got.clone()));
    got
}

/// Health on a borrowed chain: each lender's vault sums at the newest price. Green when two networks agree within two
/// points, yellow from one, red when they differ; the lowest is used (a mint then locks more, never less).
fn lent_health(node: &Node, p: &'static ChainParams, price: u64) -> (Option<u64>, Value) {
    let mut each = Vec::new();
    for (who, v) in lent_answers(node, p, None) {
        let num = |k: &str| v[k].as_str().and_then(|x| x.parse::<u128>().ok());
        if let (Some(c), Some(d)) = (num("collateral"), num("minted_cents")) {
            each.push((who, dm::health(c, d, price), v));
        }
    }
    let (Some(lo), Some(hi)) = (each.iter().map(|x| x.1).min(), each.iter().map(|x| x.1).max()) else {
        return (None, json!({"state": "not read here", "why": format!("{} is borrowed here, and no lender answered with its vault sums (an older arcade, or one still reading its blocks)", p.name)}));
    };
    let trust = if each.len() < 2 { "yellow" } else if hi - lo <= 2 { "green" } else { "red" };
    let low = &each.iter().find(|x| x.1 == lo).unwrap().2;
    (Some(lo), json!({"state": "lent", "trust": trust, "health": lo, "as_of": low["height"], "vaults": low["vaults"],
        "collateral": low["collateral"], "minted_cents": low["minted_cents"],
        "from": each.iter().map(|(w, h, v)| json!({"lender": w, "health": h, "as_of": v["height"], "vaults": v["vaults"]})).collect::<Vec<_>>()}))
}

// ---------------- dd.stats ----------------

/// dd.stats: the oracle price, the system's health, and whether a mint can be made now.
pub fn stats(node: &Node, chain: Option<&str>) -> R {
    let p = chain_of(chain)?;
    let o = oracle(node, p)?;
    let borrowed = crate::borrow::is_borrowed(p.key);
    let mut out = json!({"chain": p.key, "tip": o.tip, "bundles_last_240": o.recent, "borrowed": borrowed,
        "price_from": if borrowed { "lenders' blocks, each checked against the block headers this arcade follows" } else { "this arcade's own blocks" }});
    let Some((at, b)) = o.newest else {
        out["minting"] = json!({"open": false, "why": "no oracle price in the last 240 blocks: a mint or a redeem needs a block that carries one"});
        return Ok(out);
    };
    let next_epoch = (o.tip + 1) / 40;
    out["price"] = json!({"micro_usd": b.price, "usd": b.price as f64 / 1e6, "height": at, "epoch": b.epoch, "signed_at": b.timestamp,
                          "signers": b.signers, "may_change": next_epoch as i32 != b.epoch});
    out["reference"] = json!(o.reference);
    let (health, hinfo) = health_of(node, p, b.price, o.tip);
    out["health"] = hinfo;
    let paused = volatility_paused(b.price, o.reference);
    let why = if paused {
        Some(format!("the price is 20% or more away from its recent median (${:.6}): DigiByte pauses minting until it settles", o.reference.unwrap_or(0) as f64 / 1e6))
    } else if health.is_some_and(|h| h < 100) {
        Some("the system is under 100% backed: DigiByte allows no mints until it recovers (redeems burn more meanwhile)".to_string())
    } else {
        None
    };
    out["minting"] = json!({"open": why.is_none(), "why": why});
    out["tiers"] = json!(TIERS.iter().enumerate().map(|(i, t)| json!({"tier": i, "blocks": t.0, "name": t.2, "ratio": dm::effective_ratio(i, health.unwrap_or(30_000))})).collect::<Vec<_>>());
    Ok(out)
}

// ---------------- own vaults ----------------

fn kept_key(p: &ChainParams) -> Vec<u8> {
    format!("dd_my_vaults:{}", p.key).into_bytes()
}

/// Vaults this arcade minted ("txid:vout" -> [cents, sats, lock height, tier]), kept when each mint was sent.
fn kept(node: &Node, p: &ChainParams) -> HashMap<String, (i64, u64, i64, i64)> {
    node.app.store.read(|r| r.get(arcade_app::META, &kept_key(p))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn keep(node: &Node, p: &ChainParams, id: String, v: (i64, u64, i64, i64)) {
    let mut all = kept(node, p);
    all.insert(id, v);
    if let Ok(b) = serde_json::to_vec(&all) {
        let _ = node.app.store.write(|w| w.put(arcade_app::META, &kept_key(p), &b));
    }
}

struct Mine {
    op: OutPoint,
    vault: Vault,
    tier: i64,
    sats: u64,
}

/// This wallet's vaults: those minted here, those the scan holds with this key as owner, and the mints behind its
/// own DigiDollar coins. Each with whether it is still open (its coin unspent).
fn my_vaults(node: &Node, p: &'static ChainParams, owner: &XOnlyPublicKey, held: &[arcade_wallet::dd::Held]) -> Result<Vec<(Mine, Option<bool>)>, String> {
    let mut found: HashMap<String, (i64, u64, i64, i64)> = kept(node, p);
    let me = hex::encode(owner.serialize());
    for (id, v) in load_scan(node, p).vaults {
        if v.4 == me {
            found.insert(id, (v.0, v.1, v.2, v.3));
        }
    }
    // Borrowed: the vaults lenders' scans hold for this key, each read back from its own mint (a lender can leave one
    // out, so up to three are asked; one it adds must be a mint to this key, though whether it is mined and still open
    // is the lender's word: a redeem of a vault that isn't there is refused by DigiByte).
    if !installed(node, p) {
        for (_, v) in lent_answers(node, p, Some(&me)) {
            // At most 500 from a lender (what an honest one sends): each is a fetch of its own.
            for id in v["mine"].as_array().into_iter().flatten().filter_map(Value::as_str).take(500) {
                let Some(txid) = id.split_once(':').and_then(|(t, _)| Hash256::from_hex(t).ok()) else { continue };
                if found.keys().any(|k| k.starts_with(&txid.to_hex())) {
                    continue;
                }
                if let Some(v) = crate::borrow::raw_tx(node, p, &txid).ok().as_ref().and_then(mint_vault).filter(|v| v.owner == owner.serialize()) {
                    found.insert(format!("{}:{}", txid.to_hex(), v.vout), (v.cents, v.collateral, v.lock_height, v.tier));
                }
            }
        }
    }
    for h in held {
        let txid = h.coin.outpoint.txid;
        if found.keys().any(|k| k.starts_with(&txid.to_hex())) {
            continue;
        }
        let tx = if installed(node, p) {
            node.chain.tx_raw(p, &txid).ok().flatten().and_then(|(raw, _)| Tx::parse_with(&raw, &p.format).ok())
        } else {
            crate::borrow::raw_tx(node, p, &txid).ok()
        };
        if let Some(v) = tx.as_ref().and_then(mint_vault).filter(|v| v.owner == owner.serialize()) {
            found.insert(format!("{}:{}", txid.to_hex(), v.vout), (v.cents, v.collateral, v.lock_height, v.tier));
        }
    }
    let mut out = Vec::new();
    for (id, (cents, sats, lock, tier)) in found {
        let (t, v) = id.split_once(':').ok_or("bad vault id")?;
        let op = OutPoint { txid: Hash256::from_hex(t).map_err(|e| e.to_string())?, vout: v.parse().map_err(|_| "bad vault id")? };
        let vault = Vault { cents, lock_height: lock, owner: *owner };
        out.push((Mine { op, vault, tier, sats }, is_open(node, p, &vault, &op)));
    }
    out.sort_by_key(|(m, _)| m.vault.lock_height);
    Ok(out)
}

/// Whether a vault's coin is unspent: this arcade's address index (installed) or a lender's (borrowed).
fn is_open(node: &Node, p: &'static ChainParams, vault: &Vault, op: &OutPoint) -> Option<bool> {
    let script = vault.script();
    if installed(node, p) {
        let coins = node.chain.coins_for_script(p, &script).ok()?;
        let unspent = coins.iter().any(|c| c.0 == *op);
        let pending = unspent && node.chain.mempool_spender(p.chain_no, op).ok().flatten().is_some();
        return Some(unspent && !pending);
    }
    let addr = arcade_ledger::address::wallet_address_of(&script, p)?;
    let coins = crate::borrow::lender_dd_coins(node, p, &[addr]).ok()?;
    Some(coins.iter().any(|c| c.op == *op))
}

/// dd.vaults: this wallet's vaults, open or redeemed, and when each unlocks.
pub fn vaults(node: &Node, chain: Option<&str>) -> R {
    let p = chain_of(chain)?;
    let (sk, held, _, _, _, _) = crate::ddsvc::own_coins(node, p)?;
    let owner = dm::owner_of(&sk);
    let tip = tip(node, p)?;
    let list = my_vaults(node, p, &owner, &held)?;
    Ok(json!({"chain": p.key, "tip": tip, "vaults": list.iter().map(|(m, open)| json!({
        "id": format!("{}:{}", m.op.txid.to_hex(), m.op.vout), "txid": m.op.txid.to_hex(), "cents": m.vault.cents, "collateral": m.sats,
        "lock_height": m.vault.lock_height, "tier": m.tier, "tier_name": TIERS.get(m.tier as usize).map(|t| t.2),
        "open": open, "unlocked": tip as i64 >= m.vault.lock_height, "blocks_left": (m.vault.lock_height - tip as i64).max(0),
    })).collect::<Vec<_>>()}))
}

// ---------------- dd.mint ----------------

fn broadcast(node: &Node, p: &'static ChainParams, borrowed: bool, tx: &Tx) -> R {
    if borrowed {
        crate::borrow::broadcast_tx(node, p, tx).map_err(|(why, _)| why)
    } else {
        crate::sitesvc::broadcast_own(node, &json!({"hex": hex::encode(&tx.raw), "chain": p.key}))
    }
}

/// dd.mint: mint `cents` DigiDollars at `tier`, locking the least collateral at the newest price plus a margin.
/// Without send: the quote and the built transaction's fee, nothing sent.
/// Whether mints and redeems are built on `p`. Mainnet is off: the transactions were accepted by a DigiByte Core on
/// regtest for a tier-0 mint and an exact-burn redeem only, and a mainnet vault locks DGB for 30 days to 10 years.
/// On until a round trip on the test chain covers the other shapes (dollars back from a redeem, the longer tiers).
fn switched_on(p: &ChainParams) -> Result<(), String> {
    if p.key == "dgb" {
        return Err("minting and redeeming DigiDollars here is on DigiByte's test chain only for now: on mainnet a vault locks DGB for 30 days or more, and this wallet's mint and redeem haven't been proven there yet. Nothing was built".into());
    }
    Ok(())
}

/// How old the newest oracle price may be for a mint or redeem built here: older means this arcade's DigiByte is
/// behind (still catching up, or stalled), and the price and health it reads are not the chain's now.
const PRICE_MAX_AGE_SECS: i64 = 2 * 3600;

fn price_fresh(s: &serde_json::Value) -> Result<(), String> {
    let at = s["price"]["signed_at"].as_i64().ok_or("no oracle price")?;
    let age = arcade_app::now() as i64 - at;
    if age > PRICE_MAX_AGE_SECS {
        return Err(format!("the newest DigiDollar price this arcade has read is {} hours old: its DigiByte isn't caught up with the network. Nothing was built", age / 3600));
    }
    Ok(())
}

/// `max_collateral`: the most DGB (units) the mint may lock, the figure a Review showed: the price or the system's
/// health can move between the Review and the Send, and a mint that would lock more is refused, not sent.
pub fn mint(node: &Node, chain: Option<&str>, cents: i64, tier: usize, send: bool, max_collateral: Option<u64>) -> R {
    let p = chain_of(chain)?;
    switched_on(p)?;
    // Nothing is sent on a borrowed DigiByte (review of PR 101): the health there is other arcades' word (one lender
    // answering 100 to 109% doubles what a mint locks, for up to 10 years; a false low one makes a redeem burn more),
    // and the caps hold a Send only to a Review made from the same figures. The Review still shows.
    if send && crate::borrow::is_borrowed(p.key) {
        return Err("nothing is sent while DigiByte is borrowed here: a mint or redeem waits for this arcade's own copy of the chain (Chains & Coins shows how far it is). The figures shown are what lending arcades report".into());
    }
    if p.key == "dgb" && tier == 0 {
        return Err("tier 0 (one hour) is for the test chain: on mainnet choose 1 (30 days) or longer".into());
    }
    let s = stats(node, Some(p.key))?;
    if s["minting"]["open"] != true {
        return Err(s["minting"]["why"].as_str().unwrap_or("minting is closed now").to_string());
    }
    price_fresh(&s)?;
    let price = s["price"]["micro_usd"].as_u64().filter(|x| (dm::LEAST_PRICE..=dm::MOST_PRICE).contains(x)).ok_or("no oracle price in the range a mint takes")?;
    // Lenders' health only when they agree (green), as a redeem takes it: a single low answer would lock up to twice the
    // DGB for the whole term. Otherwise 150% is assumed, as while this arcade's own scan runs (too high and DigiByte
    // refuses the mint; nothing is lost).
    let health = s["health"]["health"].as_u64().filter(|_| s["health"]["state"] == "read" || (s["health"]["state"] == "lent" && s["health"]["trust"] == "green"));
    let least = dm::required_collateral(cents, tier, price, health.unwrap_or(30_000)).ok_or("that mint can't be priced")?;
    let collateral = least + least * MARGIN_PCT / 100;
    if max_collateral.is_some_and(|m| collateral > m) {
        return Err(format!("the mint would now lock {:.8} DGB, more than the {:.8} shown: the price or the system's health moved. Nothing was sent: review it again", collateral as f64 / 1e8, max_collateral.unwrap_or(0) as f64 / 1e8));
    }
    let (sk, _, dgb, scripts, address, borrowed) = crate::ddsvc::own_coins(node, p)?;
    // DGB change to the wallet's P2PKH (never Taproot: that would be a second vault).
    let change = scripts.iter().map(|x| &x.1).find(|s| s.len() == 25).or(scripts.first().map(|x| &x.1)).ok_or("no DGB address")?;
    let tip = s["tip"].as_u64().ok_or("no tip")? as i64;
    let m = dm::build_mint(p, &sk, &dgb, change, cents, tier, tip, collateral)?;
    let mut out = json!({"chain": p.key, "txid": m.tx.txid.to_hex(), "cents": cents, "tier": tier, "tier_name": TIERS[tier].2,
        "collateral": m.collateral, "least_collateral": least, "margin_pct": MARGIN_PCT, "price_micro_usd": price,
        "health": health, "health_assumed": health.is_none(), "health_from": s["health"]["state"].clone(),
        "health_trust": s["health"]["trust"].clone(), "price_from": s["price_from"].clone(), "lock_height": m.lock_height, "valid_until": tip + 101,
        "fee": m.fee, "dgb_change": m.change, "to": address, "size": m.tx.raw.len(), "sent": false});
    if !send {
        return Ok(out);
    }
    out["broadcast"] = broadcast(node, p, borrowed, &m.tx)?;
    crate::ddsvc::forget_spent(&m.tx);
    keep(node, p, format!("{}:0", m.tx.txid.to_hex()), (cents, m.collateral, m.lock_height, tier as i64));
    let _ = node.app.event("wallet", &format!("minted ${:.2} DigiDollar on {}, locking {:.8} DGB until block {} ({})",
        cents as f64 / 100.0, p.name, m.collateral as f64 / 1e8, m.lock_height, m.tx.txid.to_hex()));
    out["sent"] = json!(true);
    Ok(out)
}

// ---------------- dd.redeem ----------------

/// dd.redeem: redeem an unlocked vault of this wallet (`vault`: its txid or "txid:vout"), burning its dollars and
/// taking all its DGB back to the wallet. Without send: what it would burn and pay, nothing sent.
/// `max_burn`: the most dollars (cents) the redeem may burn, the figure a Review showed.
pub fn redeem(node: &Node, chain: Option<&str>, vault: &str, send: bool, max_burn: Option<i64>) -> R {
    let p = chain_of(chain)?;
    switched_on(p)?;
    // Nothing is sent on a borrowed DigiByte (review of PR 101): the health there is other arcades' word (one lender
    // answering 100 to 109% doubles what a mint locks, for up to 10 years; a false low one makes a redeem burn more),
    // and the caps hold a Send only to a Review made from the same figures. The Review still shows.
    if send && crate::borrow::is_borrowed(p.key) {
        return Err("nothing is sent while DigiByte is borrowed here: a mint or redeem waits for this arcade's own copy of the chain (Chains & Coins shows how far it is). The figures shown are what lending arcades report".into());
    }
    let (sk, held, dgb, scripts, _, borrowed) = crate::ddsvc::own_coins(node, p)?;
    let owner = dm::owner_of(&sk);
    let tip = tip(node, p)? as i64;
    let list = my_vaults(node, p, &owner, &held)?;
    let want = vault.trim().to_lowercase();
    if want.len() < 8 {
        return Err("give the vault's id (at least its first 8 characters): dd.vaults lists them".into());
    }
    let found: Vec<&(Mine, Option<bool>)> = list.iter().filter(|(m, _)| format!("{}:{}", m.op.txid.to_hex(), m.op.vout).starts_with(&want)).collect();
    let (m, open) = match found.as_slice() {
        [one] => (&one.0, one.1),
        [] => return Err("that isn't one of your vaults: dd.vaults lists them".into()),
        _ => return Err("more than one of your vaults starts like that: give more of its id".into()),
    };
    if open == Some(false) {
        return Err("that vault is already redeemed (its DGB has been spent)".into());
    }
    if tip < m.vault.lock_height {
        return Err(format!("that vault unlocks at block {} and the chain is at {tip}: {} blocks more", m.vault.lock_height, m.vault.lock_height - tip));
    }
    // Health at the newest price decides the burn: under 100%, more than was minted.
    let s = stats(node, Some(p.key))?;
    // Lenders' health only when two agree: one too low would burn more DigiDollars than DigiByte asks. Without it,
    // 100% burns what was minted, and DigiByte refuses that if the system is really under.
    let health = s["health"]["health"].as_u64().filter(|_| s["health"]["state"] == "read" || (s["health"]["state"] == "lent" && s["health"]["trust"] == "green"));
    price_fresh(&s)?;
    let burn = dm::required_burn(m.vault.cents, health.unwrap_or(100));
    if max_burn.is_some_and(|x| burn > x) {
        return Err(format!("the redeem would now burn ${:.2}, more than the ${:.2} shown: the system's health moved. Nothing was sent: review it again", burn as f64 / 100.0, max_burn.unwrap_or(0) as f64 / 100.0));
    }
    let coin = Utxo { outpoint: m.op, value: m.sats, script: m.vault.script() };
    let pay = scripts.iter().map(|x| &x.1).next().ok_or("no DGB address")?;
    let r = dm::build_redeem(p, &sk, &coin, &m.vault, &held, &dgb, pay, burn)?;
    let mut out = json!({"chain": p.key, "txid": r.tx.txid.to_hex(), "vault": format!("{}:{}", m.op.txid.to_hex(), m.op.vout),
        "minted_cents": m.vault.cents, "burn_cents": burn, "burned_cents": r.burned, "dollars_back": r.change_cents,
        "collateral": m.sats, "fee": r.fee, "health": health, "health_assumed": health.is_none(), "size": r.tx.raw.len(), "sent": false});
    if !send {
        return Ok(out);
    }
    out["broadcast"] = broadcast(node, p, borrowed, &r.tx)?;
    crate::ddsvc::forget_spent(&r.tx);
    let _ = node.app.event("wallet", &format!("redeemed a ${:.2} DigiDollar vault on {}: {:.8} DGB back ({})",
        m.vault.cents as f64 / 100.0, p.name, m.sats as f64 / 1e8, r.tx.txid.to_hex()));
    out["sent"] = json!(true);
    Ok(out)
}
