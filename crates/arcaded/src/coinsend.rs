//! Sending a chain's own coin from this wallet (wallet.send), on any chain: the home chain and
//! installed chains (coins from our address index, broadcast as tx.broadcast does) and borrowed
//! ones (crate::borrow::send). Each chain's fee and dust rules, and the addresses a wallet key
//! has on a chain, live here too.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_ledger::address::{base58check, bech32, decode_base58check, hash160, p2pkh_script, p2wpkh_script, script_for_address};
use arcade_wallet::keys::{kinds_for, AddrKind};
use arcade_wallet::secp256k1::PublicKey;
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};

type R = Result<Value, String>;

/// A chain's fee rules, in satoshis: the rate used when the network gives no estimate, the
/// lowest rate ever used, and the smallest output worth making.
pub struct FeePolicy {
    pub fallback_per_kb: u64,
    pub floor_per_kb: u64,
    pub dust: u64,
}

pub fn fee_policy(p: &ChainParams) -> FeePolicy {
    match p.key {
        // DigiByte Core (v8.22.2 and v9.26.x, src/policy/policy.h, src/wallet/wallet.h):
        // minimum relay fee 100,000 sat/kB (0.001 DGB/kB); the wallet's fallback rate
        // 0.01 DGB/kB, which the old arcade uses too; dust relay fee 30,000 sat/kB, so a P2PKH
        // output under (34 + 148) x 30 = 5,460 sat is dust.
        "dgb" | "dgbtest" => FeePolicy { fallback_per_kb: 1_000_000, floor_per_kb: 100_000, dust: 5_460 },
        // The Dogecoin family (1 coin/kB rules), as the arcade's claims use them.
        "peptest" | "pep" | "doge" | "flop" | "wjk" | "kot" | "shic" | "lky" => {
            FeePolicy { fallback_per_kb: crate::claims::FEE_PER_KB, floor_per_kb: 1_000, dust: crate::claims::DUST }
        }
        // The ARCADE chain: its pool's floor and the chain's own smallest output (a rule
        // there, not a habit). Twice the floor, so a signature a byte longer still clears it.
        "arc" | "arctest" => FeePolicy { fallback_per_kb: 2 * arcade_arc::params::MIN_FEE_PER_KB, floor_per_kb: arcade_arc::params::MIN_FEE_PER_KB, dust: arcade_arc::params::DUST },
        // Bells 3 (the original arcade's settings): 0.0001 BEL/kB, ten times its minimum relay fee; no soft dust;
        // change from 0.0001 BEL.
        "bel" => FeePolicy { fallback_per_kb: 10_000, floor_per_kb: 1_000, dust: 10_000 },
        // Junkcoin Core 4.0.3 (Litecoin 0.21's policy, per byte): minimum relay fee 1,000 sat/kB, the wallet's minimum
        // 10,000 and fallback 200,000 sat/kB (wallet.h); dust relay fee 30,000 sat/kB, so a P2PKH output under
        // (34 + 148) x 30 = 5,460 sat is dust.
        "jkc" => FeePolicy { fallback_per_kb: 200_000, floor_per_kb: 10_000, dust: 5_460 },
        // Bitcoin Core (policy.h, review of #137): minimum relay fee 1 sat/vB; dust relay fee 3,000 sat/kB, so a Legacy
        // change output under 546 sats is dust. Fallback 20 sat/vB (what Bitcoin paid before, and what swaps on it are built
        // around), used for inscriptions only when no estimate comes back (an installed chain's own pool, [`pool_rate`];
        // a borrowed one's lenders, crate::borrow::fee_rate).
        "btc" | "btctest" => FeePolicy { fallback_per_kb: 20_000, floor_per_kb: 1_000, dust: 546 },
        // Bitcoin Cash Node 29: minimum relay fee 1,000 sat/kB (1 sat a byte), dust 546 sat for a P2PKH output.
        "bch" | "bchtest" | "bchchip" => FeePolicy { fallback_per_kb: 1_000, floor_per_kb: 1_000, dust: 546 },
        _ => FeePolicy { fallback_per_kb: 20_000, floor_per_kb: 1_000, dust: 1_000 },
    }
}

/// The most an estimate may set the rate to on `p` (a lender's answer, or this arcade's own pool): on Bitcoin 500 sat/vB
/// (an arcade lending Bitcoin used to answer 0.01 BTC/kB, its Doge-family rule, which a borrower then paid); elsewhere
/// the Doge family's 1 coin/kB rule or the chain's fallback, whichever is higher, as before.
pub fn ceiling_per_kb(p: &ChainParams) -> u64 {
    let fp = fee_policy(p);
    match p.key {
        "btc" | "btctest" => 500_000,
        _ => crate::claims::FEE_PER_KB.max(fp.fallback_per_kb.max(fp.floor_per_kb)),
    }
}

/// At most this many pooled transactions are read for an estimate, however big the pool is.
const POOL_SAMPLE: usize = 4_000;
/// Fewer transactions (in the pool, or whose fee could be worked out) than this give no estimate: the fallback is used.
const POOL_LEAST: usize = 50;
/// An estimate is kept this long (seconds) per chain.
const POOL_KEEP: u64 = 60;
static POOL_RATES: std::sync::Mutex<Option<std::collections::HashMap<u16, (u64, Option<u64>)>>> = std::sync::Mutex::new(None);

/// What an installed chain's own pool says a transaction should pay now (sat/kB), within the chain's floor and
/// [`ceiling_per_kb`]: the rate where one block's worth of the pool's best-paying transactions ends ([`rate_at_block`]),
/// or, when the whole pool fits in a block, the median rate paid. None on a borrowed or not-kept chain, or with fewer
/// than [`POOL_LEAST`] transactions to go by (a pool not filled from the network yet): the caller's fallback then.
/// Reads at most [`POOL_SAMPLE`] pooled transactions; kept for [`POOL_KEEP`] seconds.
pub fn pool_rate(node: &Node, p: &ChainParams) -> Option<u64> {
    if crate::borrow::is_borrowed(p.key) || !crate::chains::kept(node, p) {
        return None;
    }
    let now = arcade_app::now();
    if let Some((at, v)) = POOL_RATES.lock().unwrap().as_ref().and_then(|m| m.get(&p.chain_no).copied()) {
        if now.saturating_sub(at) < POOL_KEEP {
            return v;
        }
    }
    let v = pool_rate_now(node, p);
    POOL_RATES.lock().unwrap().get_or_insert_with(Default::default).insert(p.chain_no, (now, v));
    v
}

fn pool_rate_now(node: &Node, p: &ChainParams) -> Option<u64> {
    use arcade_chain::Tx;
    let c = p.chain_no;
    let (count, bytes) = node.chain.mempool_size(c).ok()?;
    if (count as usize) < POOL_LEAST {
        return None;
    }
    let txs: Vec<Tx> = node.chain.mempool_sample(c, POOL_SAMPLE).ok()?.iter().filter_map(|r| Tx::parse_with(r, &p.format).ok()).collect();
    let by_id: std::collections::HashMap<arcade_chain::Hash256, &Tx> = txs.iter().map(|t| (t.txid, t)).collect();
    let mut rated: Vec<(u64, u64)> = Vec::with_capacity(txs.len());
    'tx: for t in &txs {
        let mut ins = 0u64;
        for i in &t.inputs {
            let v = match node.chain.coin(p, &i.prevout).ok().flatten() {
                Some(coin) => coin.value,
                None => match by_id.get(&i.prevout.txid).and_then(|pt| pt.outputs.get(i.prevout.vout as usize)) {
                    Some(o) => o.value,
                    None => continue 'tx, // a parent outside the sample: its fee isn't known
                },
            };
            ins = ins.saturating_add(v);
        }
        let outs: u64 = t.outputs.iter().map(|o| o.value).sum();
        let vsize = if t.has_witness() { (t.encode_legacy().len() as u64 * 3 + t.raw.len() as u64).div_ceil(4) } else { t.raw.len() as u64 };
        if ins < outs || vsize == 0 {
            continue;
        }
        rated.push(((ins - outs) * 1_000 / vsize, vsize));
    }
    if rated.len() < POOL_LEAST {
        return None;
    }
    let block = p.block_rules.as_ref().map_or(1_000_000, |r| (r.max_block_weight / 4).max(1)) as u64;
    let fp = fee_policy(p);
    Some(rate_at_block(&mut rated, bytes, block).clamp(fp.floor_per_kb, ceiling_per_kb(p)))
}

/// From a sample of the pool, (rate per kB, vsize) each: the rate where one block's worth of its best-paying
/// transactions ends. `pool_bytes` is the whole pool's size (witness bytes counted in full, so a little over its vsize:
/// the share a block takes comes out small, and the rate errs high). A pool that fits in one block: the median rate.
pub(crate) fn rate_at_block(rated: &mut [(u64, u64)], pool_bytes: u64, block_vbytes: u64) -> u64 {
    rated.sort_by(|a, b| b.0.cmp(&a.0));
    let total: u64 = rated.iter().map(|r| r.1).sum();
    let reach = if pool_bytes <= block_vbytes { total / 2 } else { (total as u128 * block_vbytes as u128 / pool_bytes.max(1) as u128) as u64 };
    let mut sum = 0u64;
    for (rate, vsize) in rated.iter() {
        sum += vsize;
        if sum >= reach.max(1) {
            return *rate;
        }
    }
    rated.last().map_or(0, |r| r.0)
}

/// Chains where the wallet receives at a native SegWit (bech32) address. DigiByte's "D..."
/// addresses are the same strings as Dogecoin's (version byte 30, and V1.0 derives both from
/// one key), so DigiByte receives at "dgb1..." instead; its "D..." address is still watched.
/// Whether a coin is a Litecoin MWEB peg-out (a HogEx output after the first) the chain won't let
/// be spent yet: a block may spend it only `pegout_maturity` blocks after the one that paid it
/// (Core's bad-txns-premature-spend-of-pegout). Only young coins on MWEB chains are looked at:
/// their block is read to see whether the coin's transaction is its HogEx (always the last one).
pub fn young_pegout(node: &Node, p: &ChainParams, op: &arcade_chain::OutPoint, height: u32, tip: u32) -> bool {
    let maturity = p.value_rules.as_ref().map_or(0, |v| v.pegout_maturity);
    if !p.format.mweb || op.vout == 0 || !pegout_window(maturity, height, tip) {
        return false;
    }
    let Ok(Some(hash)) = node.chain.hash_at(p.chain_no, height) else { return false };
    let Ok(Some(raw)) = node.chain.block_raw(p.chain_no, &hash) else { return false };
    arcade_chain::Block::parse_with(&raw, &p.format).is_ok_and(|b| b.txs.last().is_some_and(|t| t.hogex && t.txid == op.txid))
}

/// Whether a coin paid at `height` is still too young to spend in the next block (tip + 1).
fn pegout_window(maturity: u32, height: u32, tip: u32) -> bool {
    maturity > 0 && (tip + 1).saturating_sub(height) < maturity
}

pub fn segwit_receive(p: &ChainParams) -> bool {
    matches!(p.key, "dgb" | "dgbtest") && p.bech32_hrp.is_some() && p.format.segwit
}

/// A wallet key's addresses on a chain, the receiving one first: (address, script).
pub fn key_scripts(p: &ChainParams, pk: &PublicKey) -> Vec<(String, Vec<u8>)> {
    let h = hash160(&pk.serialize());
    let pkh = (base58check(p.p2pkh_version, &h), p2pkh_script(&h));
    match p.bech32_hrp.filter(|_| segwit_receive(p)) {
        Some(hrp) => vec![(bech32::segwit_v0(hrp, &h), p2wpkh_script(&h)), pkh],
        None => vec![pkh],
    }
}

// ---------------- address kinds ----------------

/// Public keys of the address kinds other than Legacy, by (Legacy key, kind): the same words,
/// coin type and slot give the same keys, so they are worked out once (they are public).
static KIND_PUBKEYS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(String, AddrKind), PublicKey>>> = std::sync::LazyLock::new(Default::default);

/// The public key of each address kind chain `p` offers for tag slot `k` (Legacy: the tag key
/// itself), menu order. Kinds whose key can't be worked out (no wallet) are left out.
pub fn kind_pubkeys(node: &Node, p: &ChainParams, k: &arcade_app::TagKey) -> Vec<(AddrKind, PublicKey)> {
    let Some(legacy) = hex::decode(&k.pubkey).ok().and_then(|b| PublicKey::from_slice(&b).ok()) else { return Vec::new() };
    let kinds = kinds_for(p);
    let missing: Vec<AddrKind> = {
        let m = KIND_PUBKEYS.lock().unwrap();
        kinds.iter().copied().filter(|&kd| kd != AddrKind::Legacy && !m.contains_key(&(k.pubkey.clone(), kd))).collect()
    };
    if !missing.is_empty() {
        let mut ask = vec![AddrKind::Legacy];
        ask.extend(&missing);
        if let Ok(sks) = node.app.kind_keys(p, &ask, k.index) {
            let pubs: Vec<PublicKey> = sks.iter().map(|sk| PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, sk)).collect();
            // Only when the words in use are the ones this slot's Legacy key came from.
            if pubs[0] == legacy {
                let mut m = KIND_PUBKEYS.lock().unwrap();
                if m.len() > 4096 {
                    m.clear();
                }
                for (kd, pk) in missing.iter().zip(&pubs[1..]) {
                    m.insert((k.pubkey.clone(), *kd), *pk);
                }
            }
        }
    }
    let m = KIND_PUBKEYS.lock().unwrap();
    kinds
        .iter()
        .filter_map(|&kd| if kd == AddrKind::Legacy { Some((kd, legacy)) } else { m.get(&(k.pubkey.clone(), kd)).map(|pk| (kd, *pk)) })
        .collect()
}

/// A key's addresses of one kind, the receiving one first: Legacy is [`key_scripts`] (on
/// DigiByte its dgb1... address, then D...); every other kind its one address.
pub fn kind_scripts(p: &ChainParams, kind: AddrKind, pk: &PublicKey) -> Vec<(String, Vec<u8>)> {
    if kind == AddrKind::Legacy {
        // Where the chain also has address types (DigiByte), Legacy is the plain key-hash address first, as the
        // original arcade showed it (D... on DigiByte), with the same key's SegWit form still counted after it.
        let mut v = key_scripts(p, pk);
        if kinds_for(p).len() > 1 && v.len() > 1 {
            v.rotate_left(1);
        }
        return v;
    }
    match arcade_wallet::keys::kind_address(p, kind, pk) {
        Some(a) => vec![(a, arcade_wallet::keys::kind_script(kind, pk))],
        None => Vec::new(),
    }
}

/// Every address of tag slot `k` on chain `p`, by kind (menu order).
pub fn own_addresses(node: &Node, p: &ChainParams, k: &arcade_app::TagKey) -> Vec<(AddrKind, Vec<(String, Vec<u8>)>)> {
    kind_pubkeys(node, p, k).into_iter().map(|(kd, pk)| (kd, kind_scripts(p, kd, &pk))).filter(|(_, v)| !v.is_empty()).collect()
}

fn pref_key(node: &Node, p: &ChainParams) -> Vec<u8> {
    format!("wallet.addr_kind/{}/{}", node.app.active_account(), p.key).into_bytes()
}

/// The address kind the Wallet shows on a chain (remembered per chain, for the account in use);
/// Legacy until another is picked.
pub fn pref_kind(node: &Node, p: &ChainParams) -> AddrKind {
    node.app
        .store
        .read(|r| r.get(arcade_app::META, &pref_key(node, p)))
        .ok()
        .flatten()
        .and_then(|v| AddrKind::from_id(std::str::from_utf8(&v).ok()?))
        .filter(|k| kinds_for(p).contains(k))
        .unwrap_or(AddrKind::Legacy)
}

/// wallet.addr_kind: the kind the Wallet shows on chain `p`, and the kinds it offers; with
/// `kind`, remember that one first.
pub fn addr_kind(node: &Node, p: &ChainParams, kind: Option<&str>) -> R {
    if let Some(id) = kind.filter(|k| !k.is_empty()) {
        let kd = AddrKind::from_id(id).filter(|k| kinds_for(p).contains(k)).ok_or_else(|| format!("{} has no {id} addresses here", p.name))?;
        node.app.store.write(|w| w.put(arcade_app::META, &pref_key(node, p), kd.id().as_bytes())).map_err(|e| e.to_string())?;
    }
    Ok(json!({"chain": p.key, "kind": pref_kind(node, p).id(), "kinds": kinds_json(p, node.app.coin_type(p).map_err(|e| e.to_string())?, 0)}))
}

/// The kinds a chain offers, for the menu: id, label, the path of tag slot `index` (`coin_type`: the account's on `p`).
pub fn kinds_json(p: &ChainParams, coin_type: u32, index: u32) -> Value {
    json!(kinds_for(p).iter().map(|k| json!({"id": k.id(), "label": k.label(), "path": k.path(coin_type, index)})).collect::<Vec<_>>())
}

/// What one send from this wallet's own keys spends: the kind it is from (change
/// goes back to that kind's receiving address), its coins and the keys that sign them.
pub struct OwnSpend {
    pub kind: AddrKind,
    pub change: (String, Vec<u8>),
    pub coins: Vec<Utxo>,
    pub keys: Vec<arcade_wallet::SecretKey>,
    /// The kind of each coin's script (for saying what was spent).
    pub kinds: Vec<(Vec<u8>, AddrKind)>,
}

/// Plan a send from this wallet's own addresses on `p`. `from` (an address) picks the tag slot,
/// and its kind unless `kind` says; without either the slot with the most to spend and the
/// remembered kind. Only that kind's coins are spent, unless `all_kinds`: then every kind's of
/// the slot. `coins_of` gives a script's spendable coins (with inscribed ones kept out by the
/// caller). Ok(None) when `from` is not one of this wallet's own addresses.
pub fn own_spend(
    node: &Node,
    p: &ChainParams,
    from: Option<&str>,
    kind: Option<&str>,
    all_kinds: bool,
    mut coins_of: impl FnMut(&[u8]) -> Result<Vec<Utxo>, String>,
) -> Result<Option<OwnSpend>, String> {
    let want = match kind.filter(|k| !k.is_empty()) {
        Some(id) => Some(AddrKind::from_id(id).filter(|k| kinds_for(p).contains(k)).ok_or_else(|| format!("{} has no {id} addresses here", p.name))?),
        None => None,
    };
    let mut keys = node.app.tag_keys(p.chain_no).map_err(|e| e.to_string())?;
    if keys.is_empty() && node.app.has_wallet().map_err(|e| e.to_string())? {
        keys.push(node.app.tag_key(p, 0).map_err(|e| e.to_string())?.0);
    }
    let pref = pref_kind(node, p);
    let mut best: Option<(u32, AddrKind, (String, Vec<u8>), Vec<Utxo>, Vec<(Vec<u8>, AddrKind)>, u64)> = None;
    for k in keys {
        let addrs = own_addresses(node, p, &k);
        let from_kind = from.and_then(|f| addrs.iter().find(|(_, v)| v.iter().any(|(a, _)| a == f)).map(|(kd, _)| *kd));
        if from.is_some() && from_kind.is_none() {
            continue;
        }
        let kd = want.or(from_kind).unwrap_or(pref);
        let Some(change) = addrs.iter().find(|(x, _)| *x == kd).and_then(|(_, v)| v.first().cloned()) else { continue };
        let (mut coins, mut kinds) = (Vec::new(), Vec::new());
        for (x, v) in addrs.iter().filter(|(x, _)| all_kinds || *x == kd) {
            for (_, sc) in v {
                coins.extend(coins_of(sc)?);
                kinds.push((sc.clone(), *x));
            }
        }
        let total: u64 = coins.iter().map(|u| u.value).sum();
        if from_kind.is_some() {
            best = Some((k.index, kd, change, coins, kinds, u64::MAX));
            break;
        }
        if best.as_ref().is_none_or(|b| total > b.5) {
            best = Some((k.index, kd, change, coins, kinds, total));
        }
    }
    let Some((index, kd, change, coins, kinds, _)) = best else {
        return if from.is_some() { Ok(None) } else { Err("this wallet has no address on that chain".into()) };
    };
    // The keys of the kinds spent (Legacy's is the tag key).
    let used: Vec<AddrKind> = kinds_for(p).iter().copied().filter(|x| kinds.iter().any(|(_, y)| y == x)).collect();
    let keys = node.app.kind_keys(p, &used, index).map_err(|e| e.to_string())?;
    Ok(Some(OwnSpend { kind: kd, change, coins, keys, kinds }))
}

/// Every address of this wallet on `p`: each tag slot's, of every kind it offers.
pub fn own_scripts(node: &Node, p: &ChainParams) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut keys = node.app.tag_keys(p.chain_no).map_err(|e| e.to_string())?;
    if keys.is_empty() && node.app.has_wallet().map_err(|e| e.to_string())? {
        keys.push(node.app.tag_key(p, 0).map_err(|e| e.to_string())?.0);
    }
    Ok(keys.iter().flat_map(|k| own_addresses(node, p, k)).flat_map(|(_, v)| v).collect())
}

/// The spend of the wallet's own address that holds `script` on `p`, whatever its kind and tag slot: every kind's
/// coins of that slot (from `coins_of`), the keys that sign them, change back to that kind's receiving address.
/// Ok(None) when `script` is none of this wallet's.
pub fn holder(node: &Node, p: &ChainParams, script: &[u8], coins_of: impl FnMut(&[u8]) -> Result<Vec<Utxo>, String>) -> Result<Option<(String, OwnSpend)>, String> {
    let Some((addr, _)) = own_scripts(node, p)?.into_iter().find(|(_, s)| s == script) else { return Ok(None) };
    Ok(own_spend(node, p, Some(&addr), None, true, coins_of)?.map(|o| (addr, o)))
}

/// The labels of the kinds a built tx spends, in menu order.
pub fn kinds_spent(tx: &arcade_chain::Tx, coins: &[Utxo], kinds: &[(Vec<u8>, AddrKind)]) -> Vec<&'static str> {
    let mut v: Vec<AddrKind> = tx
        .inputs
        .iter()
        .filter_map(|i| coins.iter().find(|c| c.outpoint == i.prevout))
        .filter_map(|c| kinds.iter().find(|(s, _)| *s == c.script).map(|(_, k)| *k))
        .collect();
    v.sort();
    v.dedup();
    v.into_iter().map(AddrKind::label).collect()
}

/// The script a payment on `p` to the address `to` pays. A SegWit address is refused on a chain that never took SegWit
/// (Wojakcoin): there anyone could take the coins.
pub fn pay_script(p: &ChainParams, to: &str) -> Result<Vec<u8>, String> {
    let script = script_for_address(p, to).ok_or_else(|| format!("{to} is not a {} address", p.name))?;
    let segwit = p.block_rules.is_none_or(|r| (r.script_flags)(u32::MAX) & arcade_chain::params::SCRIPT_WITNESS != 0);
    if !segwit && arcade_ledger::address::segwit_of(&script).is_some() {
        return Err(format!("{} has no SegWit, so coins sent to {to} could be taken by anyone: ask for an address that starts with {}", p.name, arcade_ledger::address::base58check(p.p2pkh_version, &[0; 20]).chars().next().unwrap_or('?')));
    }
    Ok(script)
}

/// A word of caution about where a payment goes, when the address could be meant for another
/// chain: a DigiByte "D..." address is also a Dogecoin address; and a chain's script address can read as another chain's
/// plain one (Bellscoin's D..., DigiByte's S...), whose owner couldn't spend coins sent to it here.
pub fn warning(p: &ChainParams, to: &str) -> Option<String> {
    if matches!(p.key, "dgb") && decode_base58check(to).is_some_and(|(v, _)| v == p.p2pkh_version) {
        return Some("D... addresses look the same on DigiByte and Dogecoin. Make sure whoever you're paying uses DigiByte at this address; dgb1... addresses can't be mixed up.".into());
    }
    if let Some((v, _)) = decode_base58check(to).filter(|(v, _)| *v == p.p2sh_version && *v != p.p2pkh_version) {
        let others: Vec<&str> = arcade_chain::params::ALL_CHAINS.iter().filter(|c| c.p2pkh_version == v && !c.key.ends_with("test")).map(|c| c.name).collect();
        if !others.is_empty() {
            return Some(format!("This address also reads as a {} address. Coins sent to one of those here are lost for good: make sure whoever you're paying gave it to you for {}.", others.join(" or "), p.name));
        }
    }
    None
}

/// wallet.send: pay `amount` (satoshis) to `to` on a chain from one of this wallet's keys,
/// signed here. With broadcast false it is only built and shown (fee, size, warning). `kind`
/// (legacy, p2sh-p2wpkh, p2wpkh, p2tr) is the address type it is sent from, change back to it
/// (default: the kind of `from`, else the one the Wallet shows); `all_kinds` spends the coins of
/// every address type of that wallet. `picked` (coin control): spend exactly these coins.
#[allow(clippy::too_many_arguments)]
pub fn send(node: &Node, key: Option<&str>, to: &str, amount: u64, from: Option<&str>, kind: Option<&str>, all_kinds: bool, broadcast: bool, picked: &[arcade_chain::OutPoint]) -> R {
    send_picked(node, key, to, &[amount], from, kind, all_kinds, broadcast, picked)
}

/// As [`send`], the amount in several coins to the same address (a faucet pays in two: an a:// act spends two).
/// Not on a borrowed chain.
#[allow(clippy::too_many_arguments)]
pub fn send_parts(node: &Node, key: Option<&str>, to: &str, parts: &[u64], from: Option<&str>, kind: Option<&str>, all_kinds: bool, broadcast: bool) -> R {
    send_picked(node, key, to, parts, from, kind, all_kinds, broadcast, &[])
}

/// As [`send_parts`], spending exactly the coins `picked` when any are (coin control,
/// crate::coinctl): all of them and no other, refused when one can't be spent (frozen, held
/// back for an inscription, spent) or they don't pay the amount and fee.
#[allow(clippy::too_many_arguments)]
pub fn send_picked(node: &Node, key: Option<&str>, to: &str, parts: &[u64], from: Option<&str>, kind: Option<&str>, all_kinds: bool, broadcast: bool, picked: &[arcade_chain::OutPoint]) -> R {
    let amount: u64 = parts.iter().sum();
    let from = from.map(str::trim).filter(|f| !f.is_empty());
    let p: &'static ChainParams = match key.filter(|k| !k.is_empty()) {
        Some(k) => crate::chains::find(k).ok_or_else(|| format!("unknown chain {k}"))?,
        None => node.params,
    };
    let warn = warning(p, to);
    // The ARCADE chain not reachable yet (arcaded starting, its borrowed copy still being set up): "starting" with a
    // retry, not "neither installed nor borrowed" (2026-11-21).
    if crate::arcsvc::defines(p.key) {
        if let Some(e) = crate::arcsvc::reach_pending_error() {
            return Err(e);
        }
    }
    if crate::borrow::is_borrowed(p.key) {
        // An @name: its holder's address on this chain (read from lenders when the tag tables are borrowed too).
        let (named, word) = to_of_tag(node, p, to)?.unzip();
        let to = named.as_deref().unwrap_or(to);
        if parts.len() != 1 {
            return Err(format!("{} is borrowed here: a send in several coins needs the chain kept here", p.name));
        }
        let mut v = crate::borrow::send_picked(node, p.key, to, amount, from, kind, all_kinds, broadcast, picked)?;
        v["chain"] = json!(p.key);
        v["warning"] = json!(warn);
        with_word(&mut v, word.flatten());
        return Ok(v);
    }
    // The ARCADE chain's waiting transactions are in its own pool, not the store's.
    let arc = crate::arcsvc::runs(p);
    let waiting_spend = |op: &arcade_chain::OutPoint| -> Result<bool, String> {
        if arc {
            return Ok(crate::arcsvc::spender(op).is_some() || !crate::arcsvc::unspent(op));
        }
        // A peg-in waiting for a block spends its coins too (this arcade's pool doesn't hold MWEB transactions).
        Ok(node.chain.mempool_spender(p.chain_no, op).map_err(|e| e.to_string())?.is_some() || crate::mwebsend::holds(p.key, op))
    };
    if !crate::chains::kept(node, p) {
        return Err(format!("{} is neither installed nor borrowed here", p.name));
    }
    if !node.chain.addresses_on(p.chain_no).map_err(|e| e.to_string())? {
        return Err(format!("{} keeps no address index here, so its coins can't be found to send", p.name));
    }
    // An @name instead of an address: its key's address on this chain, where that is sure to be theirs.
    let (named, word) = to_of_tag(node, p, to)?.unzip();
    let to = named.as_deref().unwrap_or(to);
    let to_script = pay_script(p, to)?;
    let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).unwrap_or(0);
    // A script's coins: not spent by a waiting transaction, and not an immature coinbase.
    let coins_of = |sc: &[u8]| -> Result<Vec<Utxo>, String> {
        let mut coins = Vec::new();
        for (op, value, _h) in node.chain.coins_for_script(p, sc).map_err(|e| e.to_string())? {
            if waiting_spend(&op)? {
                continue;
            }
            if let Some(c) = node.chain.coin(p, &op).map_err(|e| e.to_string())? {
                if c.coinbase && c.height + p.coinbase_maturity > tip || young_pegout(node, p, &op, c.height, tip) {
                    continue;
                }
            }
            coins.push(Utxo { outpoint: op, value, script: sc.to_vec() });
        }
        Ok(coins)
    };
    // This wallet's own addresses (any kind), picked by `from` or the one with the most to spend.
    let (keys, change, coins, kd, kinds) = match own_spend(node, p, from, kind, all_kinds, coins_of)? {
        Some(o) => (o.keys, o.change, o.coins, Some(o.kind), o.kinds),
        None => {
            // An imported wallet picked by its address spends its own coins, change back to it.
            let f = from.unwrap_or_default();
            let (_, sc, sk, ikind) = crate::importsvc::wallets_on(node, p.key).into_iter().find(|w| w.0 == f).ok_or("that address is not one of this wallet's (own or imported) on this chain")?;
            let pk = PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
            // Compressed keys of the three import kinds (an uncompressed key's address isn't one this signs for).
            if sc != crate::importsvc::script_for(&ikind, &pk) {
                return Err("this imported wallet's kind can't be spent here yet (legacy, p2wpkh and p2sh-p2wpkh with a compressed key)".into());
            }
            (vec![sk], (f.to_string(), sc.clone()), coins_of(&sc)?, None, Vec::new())
        }
    };
    // Coins carrying an inscription stay out (crate::ordsafe), whatever their address type.
    let all = if p.net == "doge" { coins.clone() } else { Vec::new() };
    let coins = crate::ordsafe::keep_free(node, p, coins);
    let fp = fee_policy(p);
    let outs: Vec<(&[u8], u64)> = parts.iter().map(|v| (to_script.as_slice(), *v)).collect();
    let cc = arcade_wallet::tx::CoinControl { picked: picked.to_vec(), frozen: crate::coinctl::frozen(node, p) };
    // Short of coins, or a picked coin kept back, on Dogecoin: say so when coins are kept out for dunes, and where
    // the Dunes index stands (review of PR 105, 2026-12-07: "not enough coins" was all a wallet full of unread coins
    // was told).
    let tx = arcade_wallet::tx::build_send_controlled(p, &outs, &keys, &coins, &cc, &change.1, fp.fallback_per_kb.max(fp.floor_per_kb), fp.dust, arcade_app::now() as u32)
        .map_err(|e| match crate::ordsafe::dunes_held_note(node, p, &all) {
            Some(note) => format!("{e}. {note}"),
            None => e.to_string(),
        })?;
    let ins: u64 = tx.inputs.iter().filter_map(|i| coins.iter().find(|c| c.outpoint == i.prevout).map(|c| c.value)).sum();
    let fee = ins.saturating_sub(tx.outputs.iter().map(|o| o.value).sum());
    as_quoted(p, to, fee)?;
    let vsize = (tx.encode_legacy().len() * 3 + tx.raw.len()).div_ceil(4);
    let mut out = json!({"chain": p.key, "txid": tx.txid.to_hex(), "from": change.0, "to": to, "amount": amount, "fee": fee,
                         "size": tx.raw.len(), "vsize": vsize, "sent": false, "warning": warn, "hex": hex::encode(&tx.raw),
                         "kind": kd.map(AddrKind::id), "kind_label": kd.map(AddrKind::label), "kinds_spent": kinds_spent(&tx, &coins, &kinds),
                         "inputs": tx.inputs.len(), "picked": !picked.is_empty()});
    // How well the coins it spends are known to carry no inscription: shown before Send.
    let spent: Vec<arcade_chain::OutPoint> = tx.inputs.iter().map(|i| i.prevout).collect();
    out["caution"] = json!(crate::ordsafe::caution(node, p, &spent));
    with_word(&mut out, word.flatten());
    if broadcast {
        // Signed: its receipt is written before it goes out (crate::receipts, ARCADE #25 part 2).
        crate::receipts::signed(node, p.key, &tx.txid);
        let r = if arc {
            let (id, fee) = crate::ownwait::send_arc(node, &tx)?;
            json!({"txid": id.to_hex(), "fee": fee, "size": tx.raw.len()})
        } else {
            crate::sitesvc::broadcast(node, &json!({"hex": hex::encode(&tx.raw), "chain": p.key}))?
        };
        out["sent"] = json!(true);
        out["broadcast"] = r;
    }
    Ok(out)
}

/// The most coins one wallet.split makes.
pub const SPLIT_MOST: u64 = 25;
/// The least each split coin may be: 1 coin (1 DOGE; smaller ones cost more in fees than they're worth to a game).
pub const SPLIT_LEAST: u64 = 100_000_000;
/// The most coins one wallet.split joins.
pub const SPLIT_INPUTS_MOST: usize = 20;

/// Whether a chain's coins may be split here: Dogecoin (and its test chain) for now.
pub fn splits(p: &ChainParams) -> bool {
    matches!(p.net, "doge" | "dogetest")
}

/// wallet.split: coins of this wallet (`coins`, from wallet.coins: one, or up to 20 on one address, joined) into `n`
/// (2 to 25) coins of about the same value, all back to that address, so a game can spend several at once without
/// waiting for change. Built as a wallet.send of exactly those coins (coin control: refused when one is frozen, kept
/// back for an inscription, token or dunes, or spent): n - 1 coins and the change, which is the last. The fee comes
/// out of them. Without `send`, a dry run. Dogecoin only for now.
pub fn split(node: &Node, key: Option<&str>, coins: &[arcade_chain::OutPoint], n: u64, broadcast: bool) -> R {
    let p: &'static ChainParams = match key.filter(|k| !k.is_empty()) {
        Some(k) => crate::chains::find(k).ok_or_else(|| format!("unknown chain {k}"))?,
        None => node.params,
    };
    split_on(node, p, coins, n, broadcast)
}

pub(crate) fn split_on(node: &Node, p: &'static ChainParams, coins: &[arcade_chain::OutPoint], n: u64, broadcast: bool) -> R {
    if !splits(p) {
        return Err(format!("coins can be split on Dogecoin only for now, not {}", p.name));
    }
    split_any(node, p, coins, n, broadcast)
}

/// [`split_on`] on any chain this wallet sends on (tests reach it on chains whose ord index runs from block 0).
pub(crate) fn split_any(node: &Node, p: &'static ChainParams, coins: &[arcade_chain::OutPoint], n: u64, broadcast: bool) -> R {
    if !(2..=SPLIT_MOST).contains(&n) {
        return Err(format!("split into 2 to {SPLIT_MOST} coins"));
    }
    if crate::borrow::is_borrowed(p.key) {
        return Err(format!("{} is borrowed here: splitting a coin needs the chain kept here", p.name));
    }
    let mut picked: Vec<arcade_chain::OutPoint> = Vec::new();
    for o in coins {
        if !picked.contains(o) {
            picked.push(*o);
        }
    }
    if picked.is_empty() || picked.len() > SPLIT_INPUTS_MOST {
        return Err(format!("pick 1 to {SPLIT_INPUTS_MOST} coins to split"));
    }
    let (mut value, mut script) = (0u64, None::<Vec<u8>>);
    for o in &picked {
        let c = node.chain.coin(p, o).map_err(|e| e.to_string())?.ok_or_else(|| format!("the coin {}:{} isn't unspent in a block here", o.txid.to_hex(), o.vout))?;
        match &script {
            Some(s) if *s != c.script => return Err("the coins split together must all be on one address".into()),
            _ => script = Some(c.script.clone()),
        }
        value += c.value;
    }
    let script = script.unwrap_or_default();
    let from = arcade_ledger::address::wallet_address_of(&script, p).ok_or("that coin's address isn't one a wallet sends from")?;
    let fp = fee_policy(p);
    let per_kb = fp.fallback_per_kb.max(fp.floor_per_kb);
    // The coins in, n outputs to the same address (the last of them the change).
    let size = arcade_wallet::tx::estimate_size(picked.len(), &vec![script.len(); n as usize]) as u64;
    let fee = arcade_wallet::tx::fee_for_size(p, size, per_kb);
    let each = value.saturating_sub(fee) / n;
    if each < SPLIT_LEAST {
        let amt = |v: u64| format!("{} {}", (format!("{}.{:08}", v / 100_000_000, v % 100_000_000)).trim_end_matches('0').trim_end_matches('.'), crate::explorer::unit(p));
        return Err(format!("each coin would be {}: split it into fewer, so each is at least {}", amt(each), amt(SPLIT_LEAST)));
    }
    let parts = vec![each; n as usize - 1];
    // (The node's own chain by none: send_picked looks other chains up by key.)
    let key = if p.key == node.params.key { None } else { Some(p.key) };
    let mut v = send_picked(node, key, &from, &parts, Some(&from), None, false, broadcast, &picked)?;
    let names: Vec<String> = picked.iter().map(|o| format!("{}:{}", o.txid.to_hex(), o.vout)).collect();
    v["split"] = json!({"coin": names[0], "coins": names, "inputs": picked.len(), "value": value, "n": n, "each": each});
    Ok(v)
}

/// The confirmed coins of `scripts` a data transaction (a blob, an upgrade) may spend, largest first: `live` ones,
/// no immature coinbase, and none carrying a .arcade item (crate::ordsafe::item_free; review of PR 98, 2026-12-06: a
/// blob publish took any coin of the key, the name's coin among them, and the name went to its change).
pub(crate) fn arc_data_coins(node: &Node, p: &'static ChainParams, tip: u32, scripts: &[(String, Vec<u8>)], live: impl Fn(&arcade_chain::OutPoint) -> bool) -> Result<Vec<Utxo>, String> {
    let mut coins = Vec::new();
    for (_, sc) in scripts {
        for (op, value, _h) in node.chain.coins_for_script(p, sc).map_err(|e| e.to_string())? {
            if !live(&op) {
                continue;
            }
            if let Some(c) = node.chain.coin(p, &op).map_err(|e| e.to_string())? {
                if c.coinbase && c.height + p.coinbase_maturity > tip {
                    continue;
                }
            }
            coins.push(Utxo { outpoint: op, value, script: sc.clone() });
        }
    }
    let mut coins = crate::ordsafe::item_free(node, p, coins);
    coins.sort_by(|a, b| b.value.cmp(&a.value));
    Ok(coins)
}

/// A transaction from this arcade's ARCADE wallet carrying `data` (zero-value OP_RETURN outputs, in order) and change
/// back, paying the wallet's rate for its own bytes plus `extra` (a blob or upgrade fee, `what` in the error), spending
/// every coin of `must` still spendable here and more as needed. Signed, not sent: (the transaction, its whole fee).
fn arc_data_tx(node: &Node, p: &'static ChainParams, tip: u32, data: &[Vec<u8>], extra: u64, what: &str, must: &[arcade_chain::OutPoint]) -> Result<(arcade_chain::Tx, u64), String> {
    use arcade_wallet::tx::{fee_for_size, sign_keyhash, verify_keyhash, TxOutSpec};
    // Signing as a tag (crate::arcledger::with_sign_as): that tag's key pays; else the wallet's first key, as always.
    let (pk, sk) = if crate::arcledger::sign_as().is_some() {
        let (_, _, sk) = crate::arcledger::sender(node, p)?;
        (PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk), sk)
    } else {
        let (k, sk) = node.app.tag_key(p, 0).map_err(|e| e.to_string())?;
        (PublicKey::from_slice(&hex::decode(&k.pubkey).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?, sk)
    };
    let scripts = key_scripts(p, &pk);
    // Not spent by a waiting transaction, nor on the chain itself (its store copy follows a moment later).
    let mut coins = arc_data_coins(node, p, tip, &scripts, |op| crate::arcsvc::spender(op).is_none() && crate::arcsvc::unspent(op))?;
    // Then this key's change still waiting in the pool (the pool takes chains of waiting transactions): a second post
    // right after a first spends the first one's change instead of waiting for a block (@strawberry/arcade-v1 #7).
    for (_, sc) in &scripts {
        coins.extend(crate::arcsvc::waiting_outputs(sc).into_iter().map(|(op, value)| Utxo { outpoint: op, value, script: sc.clone() }));
    }
    // The coins it must spend go first, so all of them are spent.
    coins.sort_by_key(|c| !must.contains(&c.outpoint));
    let fp = fee_policy(p);
    let change_script = scripts[0].1.clone();
    let mut out_scripts: Vec<usize> = data.iter().map(Vec::len).collect();
    out_scripts.push(change_script.len());
    let fee_of = |n: usize| fee_for_size(p, arcade_wallet::tx::estimate_size(n, &out_scripts) as u64, fp.fallback_per_kb) + extra;
    let (mut chosen, mut have) = (Vec::new(), 0u64);
    for c in coins {
        let needed = must.contains(&c.outpoint);
        if !needed && have >= fee_of(chosen.len()) + fp.dust {
            break;
        }
        have += c.value;
        chosen.push(c);
    }
    let fee = fee_of(chosen.len());
    if have < fee + fp.dust {
        return Err(format!("not enough ARCADE: have {have}, need {} ({what} is {extra})", fee + fp.dust));
    }
    let mut outs: Vec<TxOutSpec> = data.iter().map(|d| TxOutSpec { value: 0, script: d.clone() }).collect();
    outs.push(TxOutSpec { value: have - fee, script: change_script });
    let tx = sign_keyhash(p, 1, &chosen, &outs, &sk, arcade_app::now() as u32)?;
    if !verify_keyhash(p, &tx, &chosen) {
        return Err("the signed transaction didn't verify".into());
    }
    Ok((tx, fee))
}

/// `arc.blob_publish`: put `bytes` on the ARCADE chain as a blob (arcade-arc `blob.rs`). See [`publish_blobs`].
pub fn publish_blob(node: &Node, bytes: &[u8], kind: &str, class: arcade_arc::blob::Class, encoding: arcade_arc::blob::Encoding, send: bool) -> Result<Value, String> {
    let mut v = publish_blobs(node, &[(bytes.to_vec(), kind.to_string(), class, encoding)], send)?;
    // One blob: its own fields at the top, as before.
    if let Some(first) = v["blobs"].get(0).cloned() {
        for k in ["blob", "root", "bytes", "type", "class", "new"] {
            v[k] = first[k].clone();
        }
    }
    Ok(v)
}

/// `arc.blob_publish_many`: blobs in one transaction from this arcade's wallet: a record each, change back, paying
/// the wallet's rate for its own bytes and the blob fee for every blob the chain doesn't hold yet (and every boost), at
/// the rate the next block takes (blob::fee_at: 0.01 ARCADE a kB before rules version 5, each class's rate since); into the pool with
/// the blobs' bytes. At most 4 MB of new blobs (one block's budget) and the transaction under 100 kB. Without `send`,
/// only what it would be.
pub fn publish_blobs(node: &Node, items: &[(Vec<u8>, String, arcade_arc::blob::Class, arcade_arc::blob::Encoding)], send: bool) -> Result<Value, String> {
    publish_blobs_spending(node, items, send, &[])
}

/// [`publish_blobs`], spending every coin of `must` that is still spendable here (and more as needed). A large blob's
/// publisher (crate::largeblob) rebuilds a part's transaction this way, so the old one can never also go in a block.
pub fn publish_blobs_spending(node: &Node, items: &[(Vec<u8>, String, arcade_arc::blob::Class, arcade_arc::blob::Encoding)], send: bool, must: &[arcade_chain::OutPoint]) -> Result<Value, String> {
    use arcade_arc::blob::{self, Record};
    // Blobs travel with their transaction from this arcade's own pool (crate::arcblob holds their bytes until a block
    // takes them); lenders take transactions only, so a borrowed ARCADE can't carry them yet. Still starting, or the
    // own copy still opening: "starting" with a retry, not "install it" (2026-11-21).
    if let Some(e) = crate::arcsvc::own_pending_error(node) {
        return Err(e);
    }
    if crate::arcsvc::usable_chain().is_some_and(|p| !crate::arcsvc::own(p)) {
        return Err("long texts and files go on the ARCADE chain as blobs, and those need ARCADE installed here (it is only borrowed): install it in Chains & Coins".into());
    }
    let p = crate::arcsvc::defined().filter(|p| crate::arcsvc::runs(p)).ok_or("the ARCADE chain isn't running here")?;
    let net = crate::arcsvc::svc_net().ok_or("the ARCADE chain isn't running here")?;
    if items.is_empty() {
        return Err("no blobs".into());
    }
    let mut recs = Vec::new();
    // What the blobs pay for, as the pool counts it (arcade_arc::pool): each new blob once, and every boost.
    let (mut paid, mut seen) = (Vec::new(), std::collections::HashSet::new());
    for (bytes, kind, class, encoding) in items {
        if bytes.is_empty() || bytes.len() > blob::MAX_BLOB_BYTES || kind.len() > blob::MAX_TYPE {
            return Err(format!("a blob is 1 to {} bytes, its type at most {} characters", blob::MAX_BLOB_BYTES, blob::MAX_TYPE));
        }
        let rec = Record::of(bytes, *class, *encoding, kind);
        let id = rec.id(&net);
        let new = !crate::arcsvc::holds_blob(&id) && seen.insert(id);
        if new || *class == blob::Class::Boost {
            paid.push((*class, bytes.len() as u64));
        }
        recs.push((rec, id, new));
    }
    if recs.iter().filter(|r| r.2).map(|r| r.0.len).sum::<u64>() > blob::MAX_BLOB_BYTES as u64 {
        return Err("more than one block's 4 MB of new blobs: split them into several".into());
    }
    let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).unwrap_or(0);
    // Priced as the next block will judge it.
    let blob_fee = blob::fee_at(&net, tip as u64 + 1, &paid);
    let data: Vec<Vec<u8>> = recs.iter().map(|r| r.0.script()).collect();
    let (tx, fee) = arc_data_tx(node, p, tip, &data, blob_fee, "the blob fee", must)?;
    if tx.raw.len() > arcade_arc::coins::MAX_ONE_TX_BYTES {
        return Err(format!("{} blobs make a transaction over 100 kB: send fewer at once", recs.len()));
    }
    let blobs: Vec<Value> = recs
        .iter()
        .zip(items)
        .map(|((rec, id, new), it)| json!({"blob": hex::encode(id), "root": hex::encode(rec.root), "bytes": rec.len, "type": it.1, "class": it.2 as u8, "new": new}))
        .collect();
    let mut out = json!({"blobs": blobs, "blob_fee": blob_fee, "fee": fee, "txid": tx.txid.to_hex(), "hex": hex::encode(&tx.raw), "size": tx.raw.len(), "sent": false});
    if send {
        for (bytes, ..) in items {
            let id = crate::arcblob::hold(&net, bytes.clone()).ok_or("no room for more waiting blobs")?;
            // This arcade's own: it keeps them for good (crate::fogstore).
            crate::arcblob::mark_mine(&id);
        }
        let (txid, fee) = crate::ownwait::send_arc(node, &tx)?;
        out["sent"] = json!(true);
        out["txid"] = json!(txid.to_hex());
        out["fee"] = json!(fee);
    }
    Ok(out)
}

/// `arc.blob_upgrade {id, send?}` (rules version 6): make a Temporary blob Permanent by paying the difference, Permanent
/// fee minus the fee of the class that brought it (Temporary, or Boost for one a boost brought) for its bytes at the next
/// block's rates (blob::upgrade_fee_at), from this arcade's
/// ARCADE wallet; anyone may upgrade any Temporary blob, and it stays its publisher's. A large blob's manifest brings all
/// its parts along, paid for their bytes too. Without `send`, only the quote: bytes, already paid (the Temporary fee),
/// the Permanent fee, the difference, and the whole fee.
pub fn upgrade_blob(node: &Node, id: &arcade_arc::merkle::Hash, send: bool) -> Result<Value, String> {
    use arcade_arc::blob::{self, Class, UpgradeError};
    let p = crate::arcsvc::defined().filter(|p| crate::arcsvc::runs(p)).ok_or("the ARCADE chain isn't running here")?;
    let net = crate::arcsvc::svc_net().ok_or("the ARCADE chain isn't running here")?;
    let (_, next) = crate::arcsvc::blob_state(id).ok_or("the ARCADE chain holds no such blob")?;
    // A file manifest (a large blob, or an older file of blobs): it and every part, each once. When its parts can't be
    // read here (its bytes aren't here or at a linked arcade, or a part isn't on the chain) it is refused rather than
    // upgraded alone, which would leave its parts Temporary.
    let mut ids = vec![*id];
    let large = if crate::arcblob::kind_of(id).as_deref() == Some(crate::arcblob::FILE_MANIFEST) {
        let m = crate::arcblob::file_manifest(id).ok_or("this blob is a file manifest, but its parts aren't known here (its bytes can't be read, or a part isn't on the chain): an upgrade must name every part, so it isn't sent")?;
        for (p, _) in &m.parts {
            if !ids.contains(p) {
                ids.push(*p);
            }
        }
        Some(m)
    } else {
        None
    };
    if ids.len() > blob::MAX_UPGRADE_IDS {
        return Err(format!("a large blob of {} parts is more than one upgrade names ({})", ids.len() - 1, blob::MAX_UPGRADE_IDS));
    }
    let (mut bytes, mut already, mut permanent, mut diff) = (0u64, 0u64, 0u64, 0u64);
    for x in &ids {
        let st = crate::arcsvc::blob_state(x).map(|s| s.0);
        let f = blob::check_upgrade(&net, next, st.as_ref()).map_err(|e| match e {
            UpgradeError::NotYet => format!("{e}: the next block is {next}, rules version 6 starts at {}", net.rules.iter().find(|r| r.0 >= 6).map_or("no height yet".to_string(), |r| r.1.to_string())),
            _ if x != id => format!("part {}: {e}", hex::encode(x)),
            _ => e.to_string(),
        })?;
        let (len, brought) = st.as_ref().map_or((0, Class::Temporary), |s| (s.len, s.class));
        bytes += len;
        // What its class paid (Temporary, or a boost's fee for one a boost brought), at today's rates.
        already += blob::fee_at(&net, next, &[(brought, len)]);
        permanent += blob::fee_at(&net, next, &[(Class::Permanent, len)]);
        diff += f;
    }
    let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).unwrap_or(0);
    // A closed test net only: pay this much less (`ARCADE_TEST_UPGRADE_SHORT`), so tests/regtest/upgradenet.py can show
    // every arcade refusing an underpaid upgrade.
    let short = if crate::arcsvc::local() { std::env::var("ARCADE_TEST_UPGRADE_SHORT").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) } else { 0 };
    let (tx, fee) = arc_data_tx(node, p, tip, &[blob::upgrade_script(&ids)], diff.saturating_sub(short), "the upgrade fee", &[])?;
    let mut out = json!({"blob": hex::encode(id), "blobs": ids.iter().map(hex::encode).collect::<Vec<_>>(), "parts": large.as_ref().map(|_| ids.len() - 1),
                         "bytes": bytes, "already_paid": already, "permanent_fee": permanent, "difference": diff, "fee": fee,
                         "at_height": next, "floor": blob::floor_at(&net, next, Class::Permanent),
                         "txid": tx.txid.to_hex(), "hex": hex::encode(&tx.raw), "size": tx.raw.len(), "sent": false});
    if send {
        crate::receipts::signed(node, p.key, &tx.txid);
        let (txid, fee) = crate::ownwait::send_arc(node, &tx)?;
        out["sent"] = json!(true);
        out["txid"] = json!(txid.to_hex());
        out["fee"] = json!(fee);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {

    /// Bitcoin's own fee rules (review of #137): 1 sat/vB floor, 20 sat/vB only as the fallback, 546-sat dust, and an
    /// estimate never above 500 sat/vB; a pool's estimate is the rate where one block's worth of it ends.
    #[test]
    fn bitcoin_fees_follow_the_pool() {
        let btc = arcade_chain::params::by_key("btc").unwrap();
        let fp = super::fee_policy(btc);
        assert_eq!((fp.floor_per_kb, fp.fallback_per_kb, fp.dust), (1_000, 20_000, 546));
        assert_eq!(super::ceiling_per_kb(btc), 500_000);
        let doge = arcade_chain::params::by_key("doge").unwrap();
        assert_eq!(super::ceiling_per_kb(doge), crate::claims::FEE_PER_KB, "the Doge family as before");
        // 10 transactions of 100 kvB at 1..=10 sat/vB (a 1 MvB pool) and room for 300 kvB a block: the top three.
        let mut rated: Vec<(u64, u64)> = (1..=10).map(|r| (r * 1_000, 100_000)).collect();
        assert_eq!(super::rate_at_block(&mut rated, 1_000_000, 300_000), 8_000);
        // The same pool where it fits in a block: the median.
        assert_eq!(super::rate_at_block(&mut rated, 1_000_000, 4_000_000), 6_000);
        // A pool twice the sample's size (the sample read part of it): the block reaches half as deep into the sample.
        assert_eq!(super::rate_at_block(&mut rated, 2_000_000, 300_000), 9_000);
    }

    #[test]
    fn a_pegout_waits_its_maturity() {
        // Paid at 100 with maturity 6: the next block may spend it from 106 on (tip 105).
        assert!(pegout_window(6, 100, 100));
        assert!(pegout_window(6, 100, 104));
        assert!(!pegout_window(6, 100, 105));
        assert!(!pegout_window(0, 100, 100));
    }

    use super::*;

    /// On DigiByte (a chain with address types) Legacy is the D... key-hash address first, as the original arcade
    /// showed it, with the same key's dgb1q... form still counted; a chain with no types keeps its single address.
    #[test]
    fn digibyte_legacy_shows_the_d_address_first() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let seed = arcade_wallet::keys::seed_from_phrase(words).unwrap();
        let dgb = arcade_chain::params::by_key("dgb").unwrap();
        let x = arcade_wallet::keys::tag_key(&seed[..], dgb.bip44_coin_type, 0).unwrap();
        let v = kind_scripts(dgb, AddrKind::Legacy, &x.public());
        assert_eq!(v[0].0, "DBus3bamQjgJULBJtYXpEzDWQRwF5iwxgC", "the original arcade's D... address");
        assert_eq!(v.len(), 2);
        assert!(v[1].0.starts_with("dgb1q"), "its SegWit form still counted: {}", v[1].0);
        let doge = arcade_chain::params::by_key("doge").unwrap();
        assert_eq!(kind_scripts(doge, AddrKind::Legacy, &x.public()).len(), 1);
    }
    use arcade_chain::params::{DIGIBYTE_MAIN, DOGECOIN_MAIN, PEPECOIN_TEST};

    #[test]
    fn digibyte_rules_and_addresses() {
        let fp = fee_policy(&DIGIBYTE_MAIN);
        assert_eq!((fp.fallback_per_kb, fp.floor_per_kb, fp.dust), (1_000_000, 100_000, 5_460));
        let sk = arcade_wallet::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let pk = PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
        let dgb = key_scripts(&DIGIBYTE_MAIN, &pk);
        let doge = key_scripts(&DOGECOIN_MAIN, &pk);
        // DigiByte receives at dgb1...; its D... address is the very string Dogecoin shows.
        assert!(dgb[0].0.starts_with("dgb1q"));
        assert_eq!(dgb[1].0, doge[0].0);
        assert_eq!(doge.len(), 1);
        assert!(warning(&DIGIBYTE_MAIN, &dgb[1].0).is_some());
        assert!(warning(&DIGIBYTE_MAIN, &dgb[0].0).is_none());
        assert!(warning(&DOGECOIN_MAIN, &doge[0].0).is_none());
        // A Dogecoin address read as a Bellscoin script address, a Shibacoin one as a DigiByte script address: said.
        let by = |k: &str| arcade_chain::params::by_key(k).unwrap();
        let (bel, shic, wjk) = (by("bel"), by("shic"), by("wjk"));
        let other = arcade_ledger::address::base58check(shic.p2pkh_version, &[7; 20]);
        assert!(warning(bel, &doge[0].0).is_some_and(|w| w.contains("Dogecoin") && w.contains("lost")));
        assert!(warning(&DIGIBYTE_MAIN, &other).is_some_and(|w| w.contains("Shibacoin")));
        assert!(warning(shic, &other).is_none() && warning(wjk, &arcade_ledger::address::base58check(wjk.p2sh_version, &[7; 20])).is_none());
        // Wojakcoin takes no SegWit address; the chains with SegWit still do.
        let w = arcade_ledger::address::bech32::encode_segwit("wj", 0, &[7; 20]);
        assert!(script_for_address(wjk, &w).is_some() && pay_script(wjk, &w).unwrap_err().contains("no SegWit"));
        assert!(pay_script(wjk, &arcade_ledger::address::base58check(wjk.p2pkh_version, &[7; 20])).is_ok());
        // Every chain with SegWit addresses takes both kinds, but Wojakcoin.
        for p in arcade_chain::params::ALL_CHAINS {
            let Some(hrp) = p.bech32_hrp else { continue };
            for (v, prog) in [(0, vec![7; 20]), (1, vec![7; 32])] {
                let a = arcade_ledger::address::bech32::encode_segwit(hrp, v, &prog);
                assert!(script_for_address(p, &a).is_some(), "{} {a}", p.key);
                assert_eq!(pay_script(p, &a).is_ok(), p.key != "wjk", "{} {a}", p.key);
            }
        }
        assert_eq!(key_scripts(&PEPECOIN_TEST, &pk).len(), 1);
    }

    /// The account's own wallet on a chain with address types (a Litecoin-like test chain): each
    /// kind's address from the words, coins of every kind counted, a send from one kind spends
    /// only that kind's coins (change back to it), all_kinds mixes them in one SegWit tx, and
    /// every input checks out with the checker for others' transactions.
    #[test]
    fn address_kinds_receive_count_and_send() {
        use crate::sitesvc::tests::{block, setup_with, tx};
        use arcade_wallet::keys::AddrKind;
        let t = setup_with(|p| {
            p.key = "ltcregtest";
            p.format.segwit = true;
            p.bech32_hrp = Some("rltc");
            p.p2sh_version = 58;
        });
        let (node, p) = (&t.node, t.p);
        node.app.create_wallet(Some("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")).unwrap();
        let k0 = node.app.tag_key(p, 0).unwrap().0;
        let addrs = own_addresses(node, p, &k0);
        assert_eq!(addrs.iter().map(|(k, _)| k.id()).collect::<Vec<_>>(), ["legacy", "p2sh-p2wpkh", "p2wpkh", "p2tr"]);
        let addr = |kd: AddrKind| addrs.iter().find(|(k, _)| *k == kd).unwrap().1[0].clone();
        assert!(addr(AddrKind::NativeSegwit).0.starts_with("rltc1q") && addr(AddrKind::Taproot).0.starts_with("rltc1p"));
        // The same keys as the words give at m/49' 84' 86' with the chain's coin type.
        let seed = arcade_wallet::keys::seed_from_phrase("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap();
        for (kd, v) in &addrs {
            let pk = arcade_wallet::keys::kind_key(&seed[..], *kd, p.bip44_coin_type, 0).unwrap().public();
            assert_eq!(v[0].1, arcade_wallet::keys::kind_script(*kd, &pk), "{kd:?}");
        }
        // 1, 2, 3 and 4 coins to the four kinds.
        let fund = tx(&[(t.spend.txid, 0)], &AddrKind::ALL.iter().enumerate().map(|(i, &kd)| ((i as u64 + 1) * 100_000_000, addr(kd).1)).collect::<Vec<_>>(), 0);
        let tip = node.chain.tip(p.chain_no).unwrap().unwrap();
        node.chain.connect_blocks(p, &[block(tip.hash, vec![tx(&[], &[(5000, crate::sitesvc::tests::p2pkh(3))], 4), fund.clone()], 4)]).unwrap();
        // wallet.keys: each kind's balance, and all of them in the balance; Legacy shown until another is picked.
        let keys = crate::api::dispatch(node, &json!({"cmd": "wallet.keys"})).unwrap();
        assert_eq!(keys[0]["balance"], 1_000_000_000u64);
        assert_eq!(keys[0]["kind"], "legacy");
        assert_eq!(keys[0]["kinds"][2]["balance"], 300_000_000u64);
        assert_eq!(keys[0]["kinds"][3]["path"], format!("m/86'/{}'/0'/0/0", p.bip44_coin_type));
        // Remembered per chain.
        assert_eq!(addr_kind(node, p, Some("p2wpkh")).unwrap()["kind"], "p2wpkh");
        assert_eq!(pref_kind(node, p), AddrKind::NativeSegwit);
        assert!(addr_kind(node, p, Some("p2pk")).is_err());
        let to = arcade_ledger::address::p2pkh_script(&[7; 20]);
        let to_a = base58check(p.p2pkh_version, &[7; 20]);
        let check = |r: &Value, coins: &[Utxo]| {
            let raw = hex::decode(r["hex"].as_str().unwrap()).unwrap();
            let tx = arcade_chain::Tx::parse_with(&raw, &p.format).unwrap();
            let spent: Vec<Utxo> = tx.inputs.iter().map(|i| coins.iter().find(|c| c.outpoint == i.prevout).unwrap().clone()).collect();
            assert_eq!(arcade_wallet::verify::all(p, &tx, &spent), Ok(()));
            (tx, spent)
        };
        let coins: Vec<Utxo> = AddrKind::ALL.iter().enumerate().map(|(i, &kd)| Utxo { outpoint: arcade_chain::OutPoint { txid: fund.txid, vout: i as u32 }, value: (i as u64 + 1) * 100_000_000, script: addr(kd).1 }).collect();
        // Each kind alone (by `from`, by `kind`, and the remembered one): only its coin, change back to it.
        for (i, &kd) in AddrKind::ALL.iter().enumerate() {
            for r in [
                send_hex(node, &to_a, 50_000_000, Some(&addr(kd).0), None, false),
                send_hex(node, &to_a, 50_000_000, None, Some(kd.id()), false),
            ] {
                let r = r.unwrap();
                assert_eq!((r["kind"].as_str(), r["from"].as_str()), (Some(kd.id()), Some(addr(kd).0.as_str())));
                let (tx, spent) = check(&r, &coins);
                assert_eq!(spent.len(), 1);
                assert_eq!(spent[0].outpoint.vout, i as u32);
                assert_eq!(tx.outputs[0].script_pubkey, to);
                assert_eq!(tx.outputs[1].script_pubkey, addr(kd).1);
                assert_eq!(tx.has_witness(), kd != AddrKind::Legacy);
            }
        }
        let r = send_hex(node, &to_a, 50_000_000, None, None, false).unwrap();
        assert_eq!(r["kind"], "p2wpkh");
        // More than one kind holds: refused from one kind, sent with all_kinds (change to the kind picked).
        assert!(send_hex(node, &to_a, 150_000_000, None, Some("legacy"), false).unwrap_err().contains("not enough"));
        let r = send_hex(node, &to_a, 950_000_000, None, Some("p2tr"), true).unwrap();
        let (tx, spent) = check(&r, &coins);
        assert_eq!(spent.len(), 4);
        assert_eq!(r["kinds_spent"], json!(["Legacy", "P2SH (Nested SegWit)", "Native SegWit", "Taproot"]));
        assert_eq!(tx.outputs[1].script_pubkey, addr(AddrKind::Taproot).1);
        assert_eq!(&tx.raw[4..6], &[0, 1]);
        // Not one of ours: refused.
        assert!(send_hex(node, &to_a, 1_000, Some(&to_a), None, false).is_err());
    }

    /// wallet.send built, not sent.
    fn send_hex(node: &Node, to: &str, amount: u64, from: Option<&str>, kind: Option<&str>, all: bool) -> R {
        send(node, None, to, amount, from, kind, all, false, &[])
    }
}

thread_local! {
    /// The send being made says it knows an @tag changed owner (its request's `owner_changed_ok`).
    pub(crate) static OWNER_CHANGE_OK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What the send being made was shown as before (its request's `expect_to` and `max_fee`).
    pub(crate) static QUOTED: std::cell::RefCell<(Option<String>, Option<u64>)> = const { std::cell::RefCell::new((None, None)) };
}

/// Whether a payment built now is still the one that was shown: the address it pays (an @tag is looked up again) and
/// at most the fee named (its rate is asked again). Before anything goes out.
pub(crate) fn as_quoted(p: &ChainParams, to: &str, fee: u64) -> Result<(), String> {
    QUOTED.with(|q| {
        let (want, most) = &*q.borrow();
        if want.as_deref().is_some_and(|w| w != to) {
            return Err(format!("this would now pay {to}, not the address shown before ({}): nothing was sent. Look at it again before you send.", want.as_deref().unwrap_or("")));
        }
        if most.is_some_and(|m| fee > m) {
            let coins = arcade_ledger::amount::trimmed8;
            return Err(format!("the fee on {} is now {}, more than the {} shown before: nothing was sent. Look at it again before you send.", p.name, coins(fee), coins(most.unwrap_or(0))));
        }
        Ok(())
    })
}

/// Where an inscription sent "to" `to` on chain `p` lands: an address of `p` as given, else the holder of an @tag there
/// by the same rule as a payment ([`to_of_tag`]: their address on the tag's chain, the same key, or a proven address;
/// never guessed). Err when it is neither.
pub fn inscribe_to(node: &Node, p: &'static ChainParams, to: &str) -> Result<String, String> {
    inscribe_to_word(node, p, to).map(|(a, _)| a)
}

/// [`inscribe_to`], with the caution for the card where one arcade's word alone says where the @tag is paid.
pub fn inscribe_to_word(node: &Node, p: &'static ChainParams, to: &str) -> Result<(String, Option<Value>), String> {
    let to = to.trim();
    match to_of_tag(node, p, to)? {
        Some(a) => Ok(a),
        None if script_for_address(p, to).is_some() => pay_script(p, to).map(|_| (to.to_string(), None)),
        None => Err(format!("that is not a {} address or an @tag", p.name)),
    }
}

/// Add to a send's caution what stands behind the name it pays ([`crate::hometag::owner_to_pay`]).
pub(crate) fn with_word(v: &mut Value, word: Option<Value>) {
    if word.is_some() {
        let was = Some(v["caution"].take()).filter(Value::is_object);
        v["caution"] = json!(crate::shares::worse_caution(word, was));
    }
}

/// `to` as an @name (`@alice.doge`, or a plain `@alice` held on one chain; with or without the @, when it isn't an
/// address of `p`): where a payment on `p` to that tag's holder goes (crate::hometag::pay_address: their address on the
/// tag's own chain, the same key where `p` derives keys alike, else an address they proved; otherwise refused, never
/// guessed), and a caution where one arcade's word alone says so ([`crate::hometag::owner_to_pay`]). None when `to` isn't a name.
fn to_of_tag(node: &Node, p: &'static ChainParams, to: &str) -> Result<Option<(String, Option<Value>)>, String> {
    if script_for_address(p, to).is_some() {
        return Ok(None);
    }
    // `@alice.doge` (the tag claimed on Dogecoin) or a plain `@alice` held on one chain (Martin 2026-11-18: tags per
    // chain, so the wrong @alice is never paid).
    let s = to.trim().trim_start_matches('@').to_lowercase();
    let name = s.rsplit_once('.').map_or(s.as_str(), |(n, _)| n);
    if !(2..=24).contains(&name.len()) || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return Ok(None);
    }
    // Who holds it, on the chain named or the one chain that has it (lenders' tag tables when those are borrowed here).
    let (on, holder, name, said) = crate::hometag::owner_to_pay(node, &s)?;
    // An ARCADE tag kept here: one released and claimed again lately warns (§15 step 7), and the send is refused
    // unless it says it knows (`owner_changed_ok`).
    if crate::arcborrow::is(on) && crate::arcsvc::runs(on) {
        if let Some((_, Some(w))) = crate::arcledger::tag_owner(node, &name) {
            if !OWNER_CHANGE_OK.with(|c| c.get()) {
                return Err(format!("{w}: send again with owner_changed_ok if you mean the new owner"));
            }
        }
    }
    crate::hometag::pay_address(node, p, on, &name, &holder).map(|at| Some((at, said)))
}
