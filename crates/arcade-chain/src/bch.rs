//! Bitcoin Cash's own block and transaction rules that need no script engine (Bitcoin Cash Node
//! 4d080a730, 2026-12-27): when each upgrade starts, CTOR's transaction order, the transaction
//! size and version rules, and CashTokens (consensus/tokens.cpp CheckTxTokens).
//!
//! Heights here are of the first block under a rule. Bitcoin Cash Node keeps the height of the
//! block before it (an upgrade is on when `pindexPrev->nHeight >= H`), so each is one more than
//! its chainparams.cpp.

use crate::cashtoken::{self, Prefix, Token};
use crate::tx::Tx;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upgrades {
    /// Magnetic Anomaly (Nov 2018): CTOR, transactions at least 100 bytes.
    pub ctor: u32,
    /// Upgrade 9 (May 2023): CashTokens, P2SH32, transaction version 1 or 2, at least 65 bytes.
    pub tokens: u32,
    /// Upgrade 12 (May 2026, "Layla"): commitments up to 128 bytes.
    pub may2026: u32,
}

/// Mainnet: magneticAnomalyHeight 556766, upgrade9Height 792772, upgrade12Height 951144.
pub const MAIN: Upgrades = Upgrades { ctor: 556_767, tokens: 792_773, may2026: 951_145 };
/// Testnet4: magneticAnomalyHeight 4000, upgrade9Height 148043, upgrade12Height 305847.
pub const TEST4: Upgrades = Upgrades { ctor: 4_001, tokens: 148_044, may2026: 305_848 };
/// Chipnet: magneticAnomalyHeight 4000, upgrade9Height 121956, upgrade12Height 279791 (each a year early).
pub const CHIP: Upgrades = Upgrades { ctor: 4_001, tokens: 121_957, may2026: 279_792 };

/// The upgrades of a Bitcoin Cash network, by its key.
pub fn upgrades(key: &str) -> Option<Upgrades> {
    match key {
        "bch" => Some(MAIN),
        "bchtest" => Some(TEST4),
        "bchchip" => Some(CHIP),
        _ => None,
    }
}

/// MAX_TX_SIZE (consensus.h): a transaction is at most 1 MB.
pub const MAX_TX_SIZE: usize = 1_000_000;

/// ContextualCheckBlock's order rule: after the coinbase, every txid larger than the one before.
pub fn check_order(up: &Upgrades, height: u32, txs: &[Tx]) -> Result<(), String> {
    if height < up.ctor {
        return Ok(());
    }
    for w in txs.windows(2).skip(1) {
        // A txid compares as a 256-bit number: its bytes from the last.
        let (a, b) = (w[0].txid.0.iter().rev(), w[1].txid.0.iter().rev());
        match b.cmp(a) {
            std::cmp::Ordering::Greater => {}
            std::cmp::Ordering::Equal => return Err(format!("transaction {} twice (tx-duplicate)", w[1].txid)),
            std::cmp::Ordering::Less => return Err(format!("transaction {} out of txid order (tx-ordering)", w[1].txid)),
        }
    }
    Ok(())
}

/// ContextualCheckTransaction's size and version rules (consensus/tx_verify.cpp).
pub fn check_tx_shape(up: &Upgrades, height: u32, tx: &Tx) -> Result<(), String> {
    if tx.raw.len() > MAX_TX_SIZE {
        return Err("transaction over 1 MB (bad-txns-oversize)".into());
    }
    let min = if height >= up.tokens { 65 } else if height >= up.ctor { 100 } else { 0 };
    if tx.raw.len() < min {
        return Err(format!("transaction of {} bytes, under {min} (bad-txns-undersize)", tx.raw.len()));
    }
    if height >= up.tokens && !(1..=2).contains(&tx.version) {
        return Err(format!("transaction version {} (bad-txns-version)", tx.version));
    }
    Ok(())
}

/// CheckTokenData: one token's own consistency, at a height.
fn check_token(up: &Upgrades, height: u32, t: &Token) -> Result<(), String> {
    if !cashtoken::valid_bitfield(t.bitfield) {
        return Err("token with a bad bitfield (bad-txns-token-bad-bitfield)".into());
    }
    if t.amount < 0 {
        return Err("token amount negative (bad-txns-token-amount-negative)".into());
    }
    if t.amount == 0 && t.is_fungible_only() {
        return Err("fungible-only token of amount 0 (bad-txns-token-non-nft-amount-zero)".into());
    }
    if (t.amount != 0) != t.has_amount() {
        return Err("token amount and bitfield disagree (bad-txns-token-amount-bitfield-mismatch)".into());
    }
    if t.has_commitment_length() == t.commitment.is_empty() {
        return Err("token commitment and bitfield disagree (bad-txns-token-commitment-bitfield-mismatch)".into());
    }
    if t.is_fungible_only() {
        return Ok(());
    }
    let max = if height >= up.may2026 { cashtoken::MAX_COMMITMENT_2026 } else { cashtoken::MAX_COMMITMENT_2023 };
    if t.commitment.len() > max {
        return Err(format!("NFT commitment of {} bytes, over {max} (bad-txns-token-commitment-oversized)", t.commitment.len()));
    }
    Ok(())
}

/// One spent coin as the token rules see it: its script bytes and the height it was made at.
pub struct SpentCoin<'a> {
    pub script: &'a [u8],
    pub height: u32,
}

/// CheckTxTokens: a transaction's tokens against the coins it spends (in input order), at a height.
pub fn check_tokens(up: &Upgrades, height: u32, tx: &Tx, spent: &[SpentCoin]) -> Result<(), String> {
    if height < up.tokens {
        // CheckPreActivationSanity: a coin whose script starts with a token prefix (parsed or not) can't be spent.
        if !tx.is_coinbase() && spent.iter().any(|s| s.script.first() == Some(&cashtoken::PREFIX)) {
            return Err("spends a token-prefixed coin before tokens are on (bad-txns-vin-tokenprefix-preactivation)".into());
        }
        return Ok(());
    }
    let outs: Vec<Prefix> = tx.outputs.iter().map(|o| cashtoken::split(&o.script_pubkey)).collect();
    if outs.iter().any(|p| *p == Prefix::Unparseable) {
        return Err("an output's token prefix doesn't parse (bad-txns-vout-tokenprefix)".into());
    }
    if tx.is_coinbase() {
        if outs.iter().any(|p| matches!(p, Prefix::Token(..))) {
            return Err("coinbase with tokens (bad-txns-coinbase-has-tokens)".into());
        }
        return Ok(());
    }
    let mut genesis_ids: BTreeSet<[u8; 32]> = BTreeSet::new();
    let mut input_amounts: HashMap<[u8; 32], i64> = HashMap::new();
    let mut genesis_amounts: HashMap<[u8; 32], i64> = HashMap::new();
    let mut minting: BTreeSet<[u8; 32]> = BTreeSet::new();
    let mut mutables: HashMap<[u8; 32], usize> = HashMap::new();
    let mut immutables: HashMap<[u8; 32], BTreeMap<Vec<u8>, usize>> = HashMap::new();
    let overflow = || "token amount overflow (bad-txns-token-amount-overflow)".to_string();
    for (inp, s) in tx.inputs.iter().zip(spent) {
        let t = match cashtoken::split(s.script) {
            Prefix::Unparseable => return Err("spends a coin whose token prefix doesn't parse (bad-txns-vin-tokenprefix)".into()),
            Prefix::Token(t, _) => Some(t),
            Prefix::None => None,
        };
        if t.is_some() && s.height < up.tokens {
            return Err("spends a token made before tokens were on (bad-txns-vin-token-created-pre-activation)".into());
        }
        if inp.prevout.vout == 0 && !genesis_ids.insert(inp.prevout.txid.0) {
            return Err("an input twice (bad-txns-inputs-duplicate)".into());
        }
        if let Some(t) = t {
            check_token(up, height, &t)?;
            let a = input_amounts.entry(t.category).or_insert(0);
            *a = a.checked_add(t.amount).ok_or_else(overflow)?;
            if t.has_nft() {
                if t.is_immutable() {
                    *immutables.entry(t.category).or_default().entry(t.commitment.clone()).or_insert(0) += 1;
                } else if t.is_mutable() {
                    *mutables.entry(t.category).or_insert(0) += 1;
                } else {
                    minting.insert(t.category);
                }
            }
        }
    }
    for p in &outs {
        let Prefix::Token(t, _) = p else { continue };
        check_token(up, height, t)?;
        let id = t.category;
        let from_inputs = input_amounts.contains_key(&id);
        let genesis = genesis_ids.contains(&id);
        if from_inputs && genesis {
            return Err("a genesis id that is already a category (bad-txns-token-dupe-genesis)".into());
        }
        if genesis {
            let a = genesis_amounts.entry(id).or_insert(0);
            *a = a.checked_add(t.amount).ok_or_else(overflow)?;
        } else if let Some(a) = input_amounts.get_mut(&id) {
            *a = a.checked_sub(t.amount).ok_or_else(overflow)?;
            if *a < 0 {
                return Err("more fungible tokens out than in (bad-txns-token-in-belowout)".into());
            }
        } else {
            return Err("a token of a category the inputs don't have (bad-txns-token-invalid-category)".into());
        }
        if t.has_nft() && !genesis {
            let mut found = false;
            if t.is_immutable() {
                if let Some(n) = immutables.get_mut(&id).and_then(|m| m.get_mut(&t.commitment)).filter(|n| **n > 0) {
                    *n -= 1;
                    found = true;
                }
            }
            if !found && !t.is_minting() {
                if let Some(n) = mutables.get_mut(&id).filter(|n| **n > 0) {
                    *n -= 1;
                    found = true;
                }
            }
            if !found && minting.contains(&id) {
                found = true;
            }
            if !found {
                return Err("an NFT out of nothing (bad-txns-token-nft-ex-nihilo)".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::Hash256;
    use crate::tx::{OutPoint, TxIn, TxOut};

    fn tx(inputs: &[(Hash256, u32)], outputs: Vec<Vec<u8>>) -> Tx {
        let inputs = inputs.iter().map(|&(txid, vout)| TxIn { prevout: OutPoint { txid, vout }, script_sig: vec![0; 70], sequence: 0xffff_ffff, witness: vec![] }).collect();
        let outputs = outputs.into_iter().map(|s| TxOut { value: 1000, script_pubkey: s }).collect();
        let mut t = Tx { version: 2, time: None, inputs, outputs, lock_time: 0, txid: Hash256([0; 32]), raw: vec![], hogex: false };
        t.raw = t.encode_legacy();
        t.txid = crate::hash::sha256d(&t.raw);
        t
    }
    fn tok(cat: [u8; 32], bitfield: u8, commitment: &[u8], amount: i64) -> Vec<u8> {
        cashtoken::wrap(&Token { category: cat, bitfield, commitment: commitment.to_vec(), amount }, &[0x51])
    }
    const H: u32 = 800_000;

    #[test]
    fn genesis_then_spend() {
        let parent = Hash256([7; 32]);
        // Genesis: spends output 0 of `parent`, makes 1000 fungible tokens and a minting NFT.
        let g = tx(&[(parent, 0)], vec![tok(parent.0, 0x10, &[], 1000), tok(parent.0, 0x22, &[], 0)]);
        check_tokens(&MAIN, H, &g, &[SpentCoin { script: &[0x51], height: 1 }]).unwrap();
        // Not from output 0: no genesis.
        let bad = tx(&[(parent, 1)], vec![tok(parent.0, 0x10, &[], 1)]);
        assert!(check_tokens(&MAIN, H, &bad, &[SpentCoin { script: &[0x51], height: 1 }]).unwrap_err().contains("invalid-category"));
        // Spending: 600 + 400 out of 1000 in, the minting NFT makes an immutable one.
        let (ft, mint) = (tok(parent.0, 0x10, &[], 1000), tok(parent.0, 0x22, &[], 0));
        let spent = [SpentCoin { script: &ft, height: H }, SpentCoin { script: &mint, height: H }];
        let ok = tx(&[(g.txid, 5), (g.txid, 1)], vec![tok(parent.0, 0x10, &[], 600), tok(parent.0, 0x10, &[], 400), tok(parent.0, 0x60, &[1, 2], 0)]);
        check_tokens(&MAIN, H, &ok, &spent).unwrap();
        let more = tx(&[(g.txid, 5), (g.txid, 1)], vec![tok(parent.0, 0x10, &[], 1001)]);
        assert!(check_tokens(&MAIN, H, &more, &spent).unwrap_err().contains("belowout"));
        // An immutable NFT can't make another, nor change its commitment.
        let imm = tok(parent.0, 0x60, &[1], 0);
        let one = [SpentCoin { script: &imm, height: H }];
        let copy = tx(&[(g.txid, 3)], vec![tok(parent.0, 0x60, &[1], 0)]);
        check_tokens(&MAIN, H, &copy, &one).unwrap();
        let twice = tx(&[(g.txid, 3)], vec![tok(parent.0, 0x60, &[1], 0), tok(parent.0, 0x60, &[1], 0)]);
        assert!(check_tokens(&MAIN, H, &twice, &one).unwrap_err().contains("ex-nihilo"));
        let changed = tx(&[(g.txid, 3)], vec![tok(parent.0, 0x60, &[2], 0)]);
        assert!(check_tokens(&MAIN, H, &changed, &one).unwrap_err().contains("ex-nihilo"));
    }

    #[test]
    fn heights() {
        let parent = Hash256([7; 32]);
        let g = tx(&[(parent, 0)], vec![tok(parent.0, 0x60, &[9; 41], 0)]);
        let s = [SpentCoin { script: &[0x51], height: 1 }];
        assert!(check_tokens(&MAIN, MAIN.may2026 - 1, &g, &s).unwrap_err().contains("oversized"));
        check_tokens(&MAIN, MAIN.may2026, &g, &s).unwrap();
        // Before tokens: outputs are plain bytes, but a prefixed coin can't be spent.
        check_tokens(&MAIN, MAIN.tokens - 1, &g, &s).unwrap();
        let p = tok(parent.0, 0x10, &[], 5);
        assert!(check_tokens(&MAIN, MAIN.tokens - 1, &g, &[SpentCoin { script: &p, height: 1 }]).is_err());
        // A token coin made before tokens were on can't be spent after.
        let spend = tx(&[(parent, 3)], vec![vec![0x51]]);
        assert!(check_tokens(&MAIN, H, &spend, &[SpentCoin { script: &p, height: MAIN.tokens - 1 }]).unwrap_err().contains("pre-activation"));
        let cb = { let mut t = tx(&[(Hash256([0; 32]), u32::MAX)], vec![p.clone()]); t.inputs[0].prevout = OutPoint { txid: Hash256([0; 32]), vout: u32::MAX }; t };
        assert!(check_tokens(&MAIN, H, &cb, &[]).unwrap_err().contains("coinbase-has-tokens"));
    }
}
