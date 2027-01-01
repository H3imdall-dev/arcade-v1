//! Build the CashTokens index (arcade_ledger::cashtokens) over a COPY of a synced Bitcoin Cash chain and check it
//! against a recount made apart from it, then sign token sends over real token coins and check them.
//!
//!   cargo run --release -p arcade-wallet --example ctokcheck -- <chain> <copy of chain.mdbx> [samples]
//!
//! It writes the index into the file it is given: never point it at a chain an arcade runs on.
//!
//! 1. The index, walked from the chain's index_start to its tip (ChainDb::backfill, as an arcade adding it does).
//! 2. A recount over the same blocks with no index code: every token output, the categories made (and seen), the
//!    commitments over 40 bytes; the token coins left unspent (outputs first in each block, as CTOR needs), per
//!    category the fungible tokens on them, their NFTs and the addresses holding them. Every transaction's tokens
//!    checked by the chain's rules (arcade_chain::bch::check_tokens), and every key-hash token coin's ECDSA
//!    signature checked by the wallet's verifier (arcade_wallet::verify: the FORKID digest with the token prefix).
//! 3. The two compared, figure by figure.
//! 4. Token sends planned and signed over real token coins (their outpoints, values and token data), each coin's
//!    locking script put as a test key's (nobody's key signs these coins: never broadcast, never kept), checked by
//!    the verifier and the chain's token rules.

use arcade_chain::bch::{check_tokens, upgrades, SpentCoin};
use arcade_chain::cashtoken::{self, Prefix};
use arcade_chain::params::by_key;
use arcade_chain::{Block, OutPoint, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::cashtokens as ct;
use arcade_wallet::cashtok::{plan_send, Give, Recipient, TokenCoin};
use arcade_wallet::tx::{TxOutSpec, Utxo};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

#[derive(Default, Debug, PartialEq, Eq)]
struct Cat {
    ft_live: u64,
    nfts: u64,
    minting: u64,
    mutable: u64,
    coins: u64,
    holders: BTreeSet<[u8; 21]>,
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = by_key(&a[1]).expect("chain");
    let samples: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(300);
    let up = upgrades(p.key).expect("a Bitcoin Cash chain");
    let db = ChainDb::open(&a[2]).expect("open");
    let c = p.chain_no;
    let tip = db.tip(c).unwrap().expect("no blocks").height;
    let t0 = std::time::Instant::now();
    println!("{}: tip {tip}, index from {}", p.key, p.index_start);

    // 1. The index.
    db.add_indexer(c, Arc::new(ct::CashTokensIndexer)).unwrap();
    loop {
        let n = db.backfill(p, ct::INDEX, 2000).unwrap();
        let at = db.indexed_to(c, ct::INDEX).unwrap();
        if n == 0 && !db.walk_left(p, ct::INDEX).unwrap() {
            break;
        }
        if n == 0 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if at.is_some_and(|h| h % 10_000 < 2000) {
            println!("[{:?}] index at {:?}", t0.elapsed(), at);
        }
    }
    println!("[{:?}] index built to {:?}: counters {:?}", t0.elapsed(), db.indexed_to(c, ct::INDEX).unwrap(), ct::counters(&db, c));

    // 2. The recount.
    let (mut outputs, mut big, mut unspendable, mut txs_checked, mut broken, mut no_body) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut sig_ok, mut sig_unknown, mut sig_bad) = (0u64, 0u64, 0u64);
    let mut made: BTreeSet<[u8; 32]> = BTreeSet::new();
    let mut seen: BTreeSet<[u8; 32]> = BTreeSet::new();
    let mut minted: BTreeMap<[u8; 32], u64> = BTreeMap::new();
    let mut live: HashMap<OutPoint, (cashtoken::Token, Vec<u8>, u64, u32)> = HashMap::new();
    let mut txcache: HashMap<arcade_chain::Hash256, Arc<Tx>> = HashMap::new();
    let lookup = |db: &ChainDb, cache: &mut HashMap<arcade_chain::Hash256, Arc<Tx>>, txid: &arcade_chain::Hash256| -> Option<(Arc<Tx>, u32)> {
        let (b, pos) = db.tx_location(p, txid).ok().flatten()?;
        let h = db.block_at(p, b).ok().flatten().map(|x| x.1).unwrap_or(0);
        if let Some(t) = cache.get(txid) {
            return Some((t.clone(), h));
        }
        let t = Arc::new(db.tx_at(p, b, pos).ok().flatten()?);
        if cache.len() > 200_000 {
            cache.clear();
        }
        cache.insert(*txid, t.clone());
        Some((t, h))
    };
    for h in p.index_start..=tip {
        let Some(hash) = db.hash_at(c, h).unwrap() else { no_body += 1; continue };
        let Some(raw) = db.block_raw(c, &hash).unwrap() else { no_body += 1; continue };
        let blk = Block::parse_with(&raw, &p.format).expect("block");
        // Outputs first (CTOR).
        for tx in &blk.txs {
            for (vout, o) in tx.outputs.iter().enumerate() {
                let Prefix::Token(t, lock) = cashtoken::split(&o.script_pubkey) else { continue };
                outputs += 1;
                if t.commitment.len() > 40 {
                    big += 1;
                }
                if !made.contains(&t.category) && tx.inputs.iter().any(|i| i.prevout.vout == 0 && i.prevout.txid.0 == t.category) {
                    made.insert(t.category);
                    *minted.entry(t.category).or_default() += 0;
                }
                if tx.inputs.iter().any(|i| i.prevout.vout == 0 && i.prevout.txid.0 == t.category) {
                    *minted.entry(t.category).or_default() += t.amount as u64;
                }
                seen.insert(t.category);
                if arcade_chaindb::db::is_unspendable_on(p, o.value, &o.script_pubkey) {
                    unspendable += 1;
                    continue;
                }
                live.insert(OutPoint { txid: tx.txid, vout: vout as u32 }, (t.clone(), lock.to_vec(), o.value, h));
            }
        }
        for tx in blk.txs.iter().filter(|t| !t.is_coinbase()) {
            // The coins it spends: from the live token set, else (plain coins) from their transactions.
            let mut spent: Vec<(Vec<u8>, u64, u32)> = Vec::with_capacity(tx.inputs.len());
            let mut any_token = tx.outputs.iter().any(|o| o.script_pubkey.first() == Some(&cashtoken::PREFIX));
            for i in &tx.inputs {
                if let Some((t, lock, v, at)) = live.remove(&i.prevout) {
                    spent.push((cashtoken::wrap(&t, &lock), v, at));
                    any_token = true;
                } else {
                    spent.push((Vec::new(), 0, 0));
                }
            }
            if !any_token {
                continue;
            }
            for (k, i) in tx.inputs.iter().enumerate() {
                if spent[k].0.is_empty() {
                    if let Some((ptx, ph)) = lookup(&db, &mut txcache, &i.prevout.txid) {
                        if let Some(o) = ptx.outputs.get(i.prevout.vout as usize) {
                            spent[k] = (o.script_pubkey.clone(), o.value, ph);
                        }
                    }
                }
            }
            txs_checked += 1;
            let coins: Vec<SpentCoin> = spent.iter().map(|s| SpentCoin { script: &s.0, height: s.2 }).collect();
            if let Err(e) = check_tokens(&up, h, tx, &coins) {
                broken += 1;
                if broken <= 10 {
                    println!("  BROKEN {h} {}: {e}", tx.txid);
                }
            }
            let utxos: Vec<Utxo> = tx.inputs.iter().zip(&spent).map(|(i, s)| Utxo { outpoint: i.prevout, value: s.1, script: s.0.clone() }).collect();
            for k in 0..tx.inputs.len() {
                if !matches!(cashtoken::split(&utxos[k].script), Prefix::Token(_, l) if l.len() == 25 && l[0] == 0x76) {
                    continue;
                }
                match arcade_wallet::verify::input(p, tx, &utxos, k) {
                    Ok(()) => sig_ok += 1,
                    Err(arcade_wallet::verify::Refused::Unknown(_)) => sig_unknown += 1,
                    Err(e) => {
                        sig_bad += 1;
                        if sig_bad <= 10 {
                            println!("  SIG {h} {}:{k}: {e:?}", tx.txid);
                        }
                    }
                }
            }
        }
        if h % 20_000 == 0 {
            println!("[{:?}] recount at {h}: {outputs} token outputs, {} categories", t0.elapsed(), made.len());
        }
    }
    let mut cats: BTreeMap<[u8; 32], Cat> = BTreeMap::new();
    for (t, lock, _, _) in live.values() {
        let x = cats.entry(t.category).or_default();
        x.ft_live += t.amount as u64;
        x.coins += 1;
        if t.has_nft() {
            x.nfts += 1;
            if t.is_minting() {
                x.minting += 1;
            } else if t.is_mutable() {
                x.mutable += 1;
            }
        }
        x.holders.insert(arcade_chaindb::schema::script_id(lock));
    }
    println!("[{:?}] recount: {outputs} token outputs ({unspendable} unspendable), {} categories made, {} seen, {big} commitments over 40 bytes, {} token coins unspent in {} categories; {txs_checked} transactions checked, {broken} broken; key-hash token signatures {sig_ok} ok, {sig_unknown} not read (Schnorr), {sig_bad} BAD; {no_body} blocks without a body",
        t0.elapsed(), made.len(), seen.len(), live.len(), cats.len());

    // 3. Compared.
    let [count, ix_outputs, ix_unspendable, ix_big] = ct::counters(&db, c);
    let mut diffs = Vec::new();
    let mut cmp = |what: &str, a: u64, b: u64| {
        println!("  {what}: index {a}, recount {b}{}", if a == b { "" } else { "  <-- DIFFERENT" });
        if a != b {
            diffs.push(what.to_string());
        }
    };
    cmp("categories", count, seen.len() as u64);
    cmp("token outputs", ix_outputs, outputs);
    cmp("unspendable token outputs", ix_unspendable, unspendable);
    cmp("commitments over 40 bytes", ix_big, big);
    let (mut entries, mut bad_cats, mut coins_total, mut coin_rows_ok) = (0u64, 0u64, 0u64, 0u64);
    let (mut minted_bad, mut genesis_unseen) = (0u64, 0u64);
    for cat in &seen {
        let Some(e) = ct::entry(&db, c, cat) else { bad_cats += 1; continue };
        entries += 1;
        if !e.genesis_seen {
            genesis_unseen += 1;
        }
        let r = cats.remove(cat).unwrap_or_default();
        let want = (r.ft_live, r.nfts, r.minting, r.mutable, r.coins, r.holders.len() as u64);
        let got = (e.ft_live, e.nft_live, e.nft_minting, e.nft_mutable, e.coins, e.holders);
        if want != got {
            bad_cats += 1;
            if bad_cats <= 10 {
                println!("  category {}: index {got:?}, recount {want:?}", ct::cat_hex(cat));
            }
        }
        if minted.get(cat).copied().unwrap_or(0) != e.ft_minted {
            minted_bad += 1;
        }
        coins_total += e.coins;
    }
    // Every coin the index holds is an unspent coin of the chain with that very token.
    for cat in seen.iter() {
        for (op, t) in ct::coins_of(&db, p, cat, usize::MAX) {
            if db.coin(p, &op).ok().flatten().and_then(|x| cashtoken::token(&x.script)) == Some(t) && live_has(&live, &op) {
                coin_rows_ok += 1;
            }
        }
    }
    cmp("entries", entries, seen.len() as u64);
    cmp("categories whose figures differ", bad_cats, 0);
    cmp("categories whose minted supply differs", minted_bad, 0);
    cmp("categories without a genesis", genesis_unseen, (seen.len() - made.len()) as u64);
    cmp("token coins unspent", coins_total, live.len() as u64);
    cmp("index coin rows that are the chain's unspent coins", coin_rows_ok, live.len() as u64);
    cmp("broken token rules", broken, 0);
    cmp("bad key-hash token signatures", sig_bad, 0);

    // 4. Token sends over real token coins.
    let k = arcade_wallet::SecretKey::from_slice(&[0x42; 32]).unwrap();
    let own = arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &k).serialize()));
    let to = arcade_ledger::address::p2pkh_script(&[0x99; 20]);
    let (mut sends, mut send_bad) = (0u64, 0u64);
    let next = tip + 1;
    let fee = Utxo { outpoint: OutPoint { txid: arcade_chain::Hash256([0xfe; 32]), vout: 0 }, value: 100_000, script: own.clone() };
    let mut picked = 0usize;
    let mut kinds = (0, 0, 0);
    let mut order: Vec<(&OutPoint, &(cashtoken::Token, Vec<u8>, u64, u32))> = live.iter().collect();
    order.sort_by_key(|(o, _)| (o.txid.0, o.vout));
    for (op, (t, _, v, _)) in order {
        if picked >= samples {
            break;
        }
        let kind = if t.has_nft() && t.commitment.len() > 40 { 2 } else if t.has_nft() { 1 } else { 0 };
        let quota = [samples / 2, samples / 3, samples - samples / 2 - samples / 3];
        let have = [kinds.0, kinds.1, kinds.2][kind];
        if have >= quota[kind] && !(kind == 2) {
            continue;
        }
        picked += 1;
        match kind { 0 => kinds.0 += 1, 1 => kinds.1 += 1, _ => kinds.2 += 1 }
        let coin = TokenCoin { utxo: Utxo { outpoint: *op, value: *v, script: cashtoken::wrap(t, &own) }, token: t.clone() };
        let give = if t.has_nft() { Give::Nft { commitment: t.commitment.clone(), coin: Some(*op) } } else { Give::Fungible((t.amount / 3).max(1)) };
        let plan = match plan_send(t.category, std::slice::from_ref(&coin), &[Recipient { locking: to.clone(), give }], &own, false) {
            Ok(x) => x,
            Err(e) => { send_bad += 1; println!("  PLAN {op:?}: {e}"); continue }
        };
        let mut ins = plan.inputs.clone();
        ins.push(fee.clone());
        let mut outs = plan.outs.clone();
        let paid: u64 = outs.iter().map(|o| o.value).sum();
        let have: u64 = ins.iter().map(|u| u.value).sum();
        outs.push(TxOutSpec { value: have - paid - 1_000, script: own.clone() });
        let tx = match arcade_wallet::tx::sign_keys(p, 2, &ins, &outs, &[k], 0) {
            Ok(x) => x,
            Err(e) => { send_bad += 1; println!("  SIGN {op:?}: {e}"); continue }
        };
        let coins: Vec<SpentCoin> = ins.iter().map(|u| SpentCoin { script: &u.script, height: up.tokens }).collect();
        let ok = arcade_wallet::verify::all(p, &tx, &ins).is_ok() && check_tokens(&up, next, &tx, &coins).is_ok() && arcade_wallet::cashtok::burned(&ins, &outs) == (0, 0);
        if ok { sends += 1 } else { send_bad += 1; println!("  SEND {op:?} failed its checks") }
    }
    println!("  token sends signed over real token coins (fungible, NFT, NFT over 40 bytes): {kinds:?}: {sends} pass, {send_bad} fail");
    if send_bad > 0 {
        diffs.push("token sends".into());
    }
    println!("[{:?}] {}", t0.elapsed(), if diffs.is_empty() { "ALL AGREE".to_string() } else { format!("DIFFERENT: {}", diffs.join(", ")) });
}

fn live_has(live: &HashMap<OutPoint, (cashtoken::Token, Vec<u8>, u64, u32)>, op: &OutPoint) -> bool {
    live.contains_key(op)
}
