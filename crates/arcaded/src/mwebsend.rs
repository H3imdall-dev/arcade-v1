//! Litecoin MWEB in the wallet, sending (docs/MWEB.md "Wallet", steps 3 and 4): MWEB to MWEB
//! sends, peg-outs (MWEB back to a canonical address) and peg-ins (the wallet's canonical LTC into
//! its own MWEB address), built by arcade_wallet::mwebtx and handed to the chain's own peers.
//!
//! Only on chains whose MWEB the operator turned on (crate::mwebsvc), with the blocks kept here.
//! The coins a send spends are found again in their blocks and rewound with the account's keys
//! (12 words, Cake Wallet's m/1000' path), made each time and never stored.
//!
//! What waits for a block is kept per account and chain (META `<scan key>/pending`): the
//! transaction, the MWEB coins and canonical coins it spends (out of every other send meanwhile),
//! its kernel. The scan (crate::mwebwallet) drops it when a block carries the kernel; until then
//! it goes to the peers again every RESEND, and after GIVE_UP it is let go (its coins free again).
//! This arcade's own pool doesn't hold MWEB transactions: they go straight to Litecoin nodes.

use crate::mwebwallet::{chains, load, state_key};
use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_chain::OutPoint;
use arcade_wallet::mweb::{decode, hrp_for, CHANGE_INDEX, LOOKAHEAD, PEGIN_INDEX};
use arcade_wallet::mwebtx::{self, Coin as MwCoin, PegOut, Recipient, Spender};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;

type R = Result<Value, String>;

/// Sent to the peers again this often until a block carries it.
const RESEND: u64 = 600;
/// Let go after this long without a block.
const GIVE_UP: u64 = 86_400;
/// The most MWEB coins one send spends.
const MOST_INPUTS: usize = 50;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Pending {
    /// As Litecoin Core shows it: a peg-in's canonical txid; an MWEB-only transaction's kernel id.
    pub txid: String,
    /// The kernel id (a block's byte order).
    pub kernel: String,
    pub raw: String,
    /// "send", "pegout" or "pegin".
    pub kind: String,
    pub amount: u64,
    pub fee: u64,
    pub to: String,
    /// MWEB output ids it spends.
    pub spends: Vec<String>,
    /// Canonical coins it spends ("txid:vout"), a peg-in's.
    pub canon: Vec<String>,
    pub at: u64,
    pub sent: u64,
}

/// Pending transactions by META key (`<scan key>/pending`), read through on first use.
static PENDING: Mutex<Option<HashMap<String, Vec<Pending>>>> = Mutex::new(None);

fn pkey(scan_key: &str) -> String {
    format!("{scan_key}/pending")
}

fn with_pending<T>(node: &Node, scan_key: &str, f: impl FnOnce(&mut Vec<Pending>) -> T) -> T {
    let key = pkey(scan_key);
    let mut g = PENDING.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    let list = map.entry(key.clone()).or_insert_with(|| {
        node.app.store.read(|r| r.get(arcade_app::META, key.as_bytes())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
    });
    let before = list.clone();
    let out = f(list);
    if *list != before {
        let _ = node.app.store.write(|w| w.put(arcade_app::META, key.as_bytes(), &serde_json::to_vec(&*list).unwrap()));
    }
    out
}

/// The pending transactions of an account's scan key (what `mweb.wallet` shows).
pub(crate) fn pending(node: &Node, scan_key: &str) -> Vec<Pending> {
    with_pending(node, scan_key, |l| l.clone())
}

/// The scan saw these kernels in a block: their transactions are done.
pub(crate) fn seen_kernels(node: &Node, scan_key: &str, kernels: &[[u8; 32]]) {
    if kernels.is_empty() {
        return;
    }
    let ids: Vec<String> = kernels.iter().map(hex::encode).collect();
    with_pending(node, scan_key, |l| l.retain(|p| !ids.contains(&p.kernel)));
}

/// Whether a canonical coin is held by a peg-in waiting for a block (kept out of other sends).
pub fn holds(chain: &str, op: &OutPoint) -> bool {
    let id = format!("{}:{}", op.txid.to_hex(), op.vout);
    let suffix = format!("/{chain}/pending");
    PENDING.lock().unwrap().as_ref().is_some_and(|m| m.iter().any(|(k, l)| k.ends_with(&suffix) && l.iter().any(|p| p.canon.contains(&id))))
}

/// Read every pending list kept for these scan keys, so `holds` knows them after a restart.
pub(crate) fn warm(node: &Node, scan_keys: &[String]) {
    for k in scan_keys {
        with_pending(node, k, |_| ());
    }
}

/// To a few of the chain's own peers, from a thread (a peer that is slow to answer holds nobody up).
fn broadcast(node: &Node, p: &'static ChainParams, raw: Vec<u8>, what: String) {
    let peers: Vec<String> = node.coin_candidates(p).into_iter().take(8).collect();
    let node = node.self_arc();
    std::thread::spawn(move || {
        let mut took = 0;
        for a in peers {
            if let Ok(mut peer) = arcade_chain::p2p::Peer::connect(p, &a, std::time::Duration::from_secs(10)) {
                if peer.send_tx(&raw).is_ok() {
                    took += 1;
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
            }
            if took >= 4 {
                break;
            }
        }
        let _ = node.app.event("mweb", &format!("{what}: handed to {took} {} peer(s)", p.name));
    });
}

/// Again to the peers, what waits longer than RESEND; let go what waited GIVE_UP.
pub(crate) fn resend(node: &Node, p: &'static ChainParams, scan_key: &str, now: u64) {
    let due: Vec<Pending> = with_pending(node, scan_key, |l| {
        l.retain(|x| now.saturating_sub(x.at) < GIVE_UP);
        let mut due = Vec::new();
        for x in l.iter_mut() {
            if now.saturating_sub(x.sent) >= RESEND {
                x.sent = now;
                due.push(x.clone());
            }
        }
        due
    });
    for x in due {
        if let Ok(raw) = hex::decode(&x.raw) {
            broadcast(node, p, raw, format!("MWEB {} {} sent again", x.kind, x.txid));
        }
    }
}

fn chain(node: &Node, req: &Value) -> Result<&'static ChainParams, String> {
    let k = req.get("chain").and_then(|v| v.as_str()).ok_or("chain is required")?;
    if !crate::mwebsvc::is_on(k) {
        return Err(format!("MWEB is off for {k} on this arcade (Options → Chains)"));
    }
    chains(node).into_iter().find(|p| p.key == k).ok_or_else(|| format!("{k}: not a Litecoin chain whose blocks are kept here"))
}

fn amount_of(req: &Value) -> Result<u64, String> {
    let a = req.get("amount").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).ok_or("amount (litoshis) is required")?;
    if a == 0 {
        return Err("amount must be more than 0".into());
    }
    Ok(a)
}

/// The account's MWEB keys with the spend secret, from its 12 words (made each time, never kept).
fn spender(node: &Node) -> Result<Spender, String> {
    let phrase = node.app.phrase().map_err(|e| e.to_string())?;
    let seed = arcade_wallet::keys::seed_from_phrase(&phrase).map_err(|e| e.to_string())?;
    Spender::from_seed(&seed[..]).map_err(|e| e.to_string())
}

/// The MWEB coins this account can spend now: unspent, not held by a waiting send, each found
/// again in its block and rewound with the keys.
fn spendable(node: &Node, p: &ChainParams, sp: &Spender, scan_key: &str) -> Result<Vec<MwCoin>, String> {
    let held: Vec<String> = pending(node, scan_key).into_iter().flat_map(|x| x.spends).collect();
    let s = load(node, scan_key);
    let table = sp.keychain().lookahead(LOOKAHEAD);
    let mut by_height: HashMap<u32, Vec<String>> = HashMap::new();
    for c in s.coins.iter().filter(|c| c.spent.is_none() && !held.contains(&c.id)) {
        by_height.entry(c.height).or_default().push(c.id.clone());
    }
    let mut out = Vec::new();
    for (h, ids) in by_height {
        let hash = node.chain.hash_at(p.chain_no, h).map_err(|e| e.to_string())?.ok_or("a coin's block is not here any more (look through again)")?;
        let raw = node.chain.block_raw(p.chain_no, &hash).map_err(|e| e.to_string())?.ok_or("a coin's block is not kept here")?;
        let b = arcade_chain::Block::parse_with(&raw, &p.format).map_err(|e| e.to_string())?;
        let mw = arcade_chain::mweb::MwebBlock::parse_extra(&b.extra).map_err(|e| e.to_string())?.ok_or("a coin's block has no MWEB part")?;
        for o in mw.outputs.iter().filter(|o| ids.contains(&hex::encode(o.id))) {
            let owned = sp.keychain().rewind(o, &table).ok_or("a coin no longer rewinds with this account's keys")?;
            out.push(sp.coin(o, &owned).ok_or("a coin's keys don't match it")?);
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.value));
    Ok(out)
}

/// Kernel id as Core shows an MWEB-only transaction's txid (uint256: bytes reversed).
fn shown_txid(kernel: &[u8; 32]) -> String {
    let mut k = *kernel;
    k.reverse();
    hex::encode(k)
}

/// `mweb.send {chain, to, amount, send?}`: from the account's MWEB coins to an MWEB address, or a
/// peg-out to a canonical address of the chain (it arrives there 6 blocks after a block carries it).
/// Change goes back to the change subaddress. Without send, built and shown with its fee only.
pub fn send(node: &Node, req: &Value) -> R {
    let p = chain(node, req)?;
    let amount = amount_of(req)?;
    let to = req.get("to").and_then(|v| v.as_str()).map(str::trim).filter(|t| !t.is_empty()).ok_or("to (an MWEB or Litecoin address) is required")?;
    let hrp = hrp_for(p.key).ok_or("no MWEB addresses on this chain")?;
    let fp = crate::coinsend::fee_policy(p);
    let per_kb = fp.fallback_per_kb.max(fp.floor_per_kb);
    let (recipient, pegouts, kind) = match decode(hrp, to) {
        Some((a, b)) => (Some(Recipient { scan: a, spend: b, value: amount }), Vec::new(), "send"),
        None => {
            let script = arcade_ledger::address::script_for_address(p, to).ok_or_else(|| format!("{to} is neither an MWEB address nor a {} address", p.name))?;
            if amount < fp.dust {
                return Err(format!("a peg-out of less than {} litoshis would be dust", fp.dust));
            }
            (None, vec![PegOut { value: amount, script }], "pegout")
        }
    };
    let sp = spender(node)?;
    let skey = state_key(sp.keychain(), p);
    let have = spendable(node, p, &sp, &skey)?;
    let outputs = recipient.iter().count() + 1;
    let fee = mwebtx::fee(outputs, &pegouts, per_kb);
    let need = amount.checked_add(fee).ok_or("too much")?;
    let (mut picked, mut sum) = (Vec::new(), 0u64);
    for c in have {
        if sum >= need || picked.len() >= MOST_INPUTS {
            break;
        }
        sum += c.value;
        picked.push(c);
    }
    if sum < need {
        return Err(format!("not enough MWEB coins: {} for {} and a fee of {}", sum, amount, fee));
    }
    let change = sum - need;
    let mut recipients: Vec<Recipient> = recipient.into_iter().collect();
    // Change back to this account (also when it is 0, so every send has an output of ours).
    recipients.push(sp.own(CHANGE_INDEX, change).ok_or("change address")?);
    let b = mwebtx::build(&picked, &recipients, &pegouts, None, fee)?;
    let raw = mwebtx::with_mweb(None, &b.mweb);
    let txid = shown_txid(&b.kernel_id);
    let mut out = json!({"chain": p.key, "kind": kind, "to": to, "amount": amount, "fee": fee, "change": change,
                         "inputs": picked.len(), "txid": txid, "size": raw.len(), "sent": false});
    if kind == "pegout" {
        out["note"] = json!(format!("A peg-out arrives at {to} in the block that carries it, and can be spent {} blocks later.", mwebtx::PEGOUT_MATURITY));
    }
    if req.get("send").and_then(|v| v.as_bool()) == Some(true) {
        let now = arcade_app::now();
        with_pending(node, &skey, |l| {
            l.push(Pending {
                txid: txid.clone(),
                kernel: hex::encode(b.kernel_id),
                raw: hex::encode(&raw),
                kind: kind.into(),
                amount,
                fee,
                to: to.into(),
                spends: b.spends.iter().map(hex::encode).collect(),
                canon: Vec::new(),
                at: now,
                sent: now,
            })
        });
        broadcast(node, p, raw, format!("MWEB {kind} {txid}"));
        out["sent"] = json!(true);
    }
    Ok(out)
}

/// `mweb.pegin {chain, amount, from?, send?}`: canonical LTC of this wallet into its own MWEB
/// address (the peg-in subaddress). The amount arrives less the MWEB fee; the canonical side pays
/// its own fee, with Core's 41 bytes for the input the HogEx gets. Without send, shown only.
pub fn pegin(node: &Node, req: &Value) -> R {
    let p = chain(node, req)?;
    let amount = amount_of(req)?;
    let from = req.get("from").and_then(|v| v.as_str()).map(str::trim).filter(|f| !f.is_empty());
    let fp = crate::coinsend::fee_policy(p);
    let per_kb = fp.fallback_per_kb.max(fp.floor_per_kb);
    let mfee = mwebtx::fee(1, &[], per_kb);
    if amount <= mfee {
        return Err(format!("a peg-in must be more than its MWEB fee ({mfee} litoshis)"));
    }
    let sp = spender(node)?;
    let skey = state_key(sp.keychain(), p);
    let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).unwrap_or(0);
    let coins_of = |sc: &[u8]| -> Result<Vec<arcade_wallet::tx::Utxo>, String> {
        let mut v = Vec::new();
        for (op, value, _) in node.chain.coins_for_script(p, sc).map_err(|e| e.to_string())? {
            if node.chain.mempool_spender(p.chain_no, &op).map_err(|e| e.to_string())?.is_some() || holds(p.key, &op) {
                continue;
            }
            if let Some(c) = node.chain.coin(p, &op).map_err(|e| e.to_string())? {
                if c.coinbase && c.height + p.coinbase_maturity > tip || crate::coinsend::young_pegout(node, p, &op, c.height, tip) {
                    continue;
                }
            }
            v.push(arcade_wallet::tx::Utxo { outpoint: op, value, script: sc.to_vec() });
        }
        Ok(v)
    };
    let own = crate::coinsend::own_spend(node, p, from, None, false, coins_of)?.ok_or("that address is not one of this wallet's own on this chain")?;
    let coins = crate::ordsafe::keep_free(node, p, own.coins);
    // The MWEB side first: its kernel id goes into the peg-in output.
    let to = sp.own(PEGIN_INDEX, amount - mfee).ok_or("peg-in address")?;
    let b = mwebtx::build(&[], &[to], &[], Some(amount), mfee)?;
    let pegin_script = mwebtx::pegin_script(&b.kernel_id);
    let cc = arcade_wallet::tx::CoinControl { picked: Vec::new(), frozen: crate::coinctl::frozen(node, p) };
    // 41 more bytes at the rate for the HogEx's input (consensus/validation.h GetTransactionWeight).
    let extra = arcade_wallet::tx::fee_for_size(p, 41, per_kb);
    let choice = arcade_wallet::tx::choose_coins(p, amount + extra, &[pegin_script.len(), own.change.1.len()], &coins, &cc, per_kb)?;
    let (change, keep) = choice.change(amount + extra, fp.dust);
    let mut outs = vec![arcade_wallet::tx::TxOutSpec { value: amount, script: pegin_script }];
    if keep {
        outs.push(arcade_wallet::tx::TxOutSpec { value: change, script: own.change.1.clone() });
    }
    let tx = arcade_wallet::tx::sign_keys(p, 2, &choice.coins, &outs, &own.keys, arcade_app::now() as u32)?;
    let raw = mwebtx::with_mweb(Some(&tx), &b.mweb);
    let cfee = choice.have - amount - if keep { change } else { 0 };
    let txid = tx.txid.to_hex();
    let mut out = json!({"chain": p.key, "kind": "pegin", "from": own.change.0, "amount": amount, "arrives": amount - mfee,
                         "fee": cfee + mfee, "mweb_fee": mfee, "txid": txid, "size": raw.len(), "sent": false});
    if req.get("send").and_then(|v| v.as_bool()) == Some(true) {
        let now = arcade_app::now();
        let canon: Vec<String> = choice.coins.iter().map(|u| format!("{}:{}", u.outpoint.txid.to_hex(), u.outpoint.vout)).collect();
        with_pending(node, &skey, |l| {
            l.push(Pending {
                txid: txid.clone(),
                kernel: hex::encode(b.kernel_id),
                raw: hex::encode(&raw),
                kind: "pegin".into(),
                amount,
                fee: cfee + mfee,
                to: "MWEB".into(),
                spends: Vec::new(),
                canon,
                at: now,
                sent: now,
            })
        });
        crate::receipts::signed(node, p.key, &tx.txid);
        broadcast(node, p, raw, format!("MWEB peg-in {txid}"));
        out["sent"] = json!(true);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_txid_is_the_kernel_reversed() {
        let mut k = [0u8; 32];
        k[0] = 0xab;
        k[31] = 0x01;
        let s = shown_txid(&k);
        assert!(s.starts_with("01") && s.ends_with("ab"));
    }

    #[test]
    fn pending_round_trips() {
        let p = Pending { txid: "aa".into(), kernel: "bb".into(), kind: "pegin".into(), canon: vec!["cc:1".into()], amount: 5, ..Default::default() };
        let v = serde_json::to_vec(&vec![p.clone()]).unwrap();
        assert_eq!(serde_json::from_slice::<Vec<Pending>>(&v).unwrap(), vec![p]);
    }
}
