//! Launch slots (docs/LAUNCH-SLOTS.md): money-safe mints on a launch with a fixed supply.
//!
//! The maker makes one slot coin per item (P2PK to its key, so its own wallet, which spends P2PKH coins, never spends
//! one by accident) and signs each one ahead, SINGLE|ANYONECANPAY at input 1 over output 1: the launch's price plus
//! the slot's value, to the launch's `pay`. A minter completes one:
//!
//! - input 0: a coin of the minter's; input 1: the slot, with the maker's signature; inputs 2..: more of the minter's;
//! - output 0: the minter's item coin (it holds the mint); output 1: the maker's payment; output 2: the mint's
//!   OP_RETURN; output 3: the minter's change.
//!
//! The .arcade index counts a mint of such a launch only when it spends one of its slots, so two mints for one slot
//! are a double spend: one is never mined, and its minter never pays.
use crate::legacy::{self, In, Shape};
use crate::legs::{self, Coin, Fees};
use arcade_chain::params::ChainParams;
use arcade_chain::OutPoint;
use secp256k1::{PublicKey, SecretKey, SECP256K1};

/// A slot coin's script: <pubkey> OP_CHECKSIG.
pub fn slot_script(pk: &PublicKey) -> Vec<u8> {
    let k = pk.serialize();
    let mut s = vec![k.len() as u8];
    s.extend_from_slice(&k);
    s.push(0xac);
    s
}

fn time(p: &ChainParams) -> Option<u32> {
    p.format.tx_time.then_some(0)
}

fn placeholder() -> In {
    In { prevout: OutPoint { txid: arcade_chain::Hash256::ZERO, vout: 0 }, sequence: u32::MAX }
}

/// The maker's signature over slot `slot` (a scriptSig): input 1, output 1 = `pay_value` to `pay_script`.
pub fn sign_slot(p: &ChainParams, sk: &SecretKey, slot: OutPoint, pay_value: u64, pay_script: &[u8]) -> Result<Vec<u8>, String> {
    let pk = PublicKey::from_secret_key(SECP256K1, sk);
    let shape = Shape {
        version: 1,
        time: time(p), prefix: legacy::prefix(p),
        inputs: vec![placeholder(), In { prevout: slot, sequence: u32::MAX }],
        outputs: vec![(0, Vec::new()), (pay_value, pay_script.to_vec())],
        lock_time: 0,
    };
    let d = legacy::sighash(&shape, 1, &slot_script(&pk), legacy::SINGLE_ANYONECANPAY)?;
    let mut ss = Vec::new();
    crate::tx::push(&mut ss, &legacy::sign_for(p, sk, &d, legacy::SINGLE_ANYONECANPAY));
    Ok(ss)
}

/// Whether `script_sig` is the maker's (`maker_pk`, a slot script's key) signature over `slot` paying `pay_value` to
/// `pay_script` at output 1.
pub fn slot_sig_holds(p: &ChainParams, maker_pk: &[u8], script_sig: &[u8], slot: OutPoint, pay_value: u64, pay_script: &[u8]) -> bool {
    let Some(sig) = script_sig.get(1..).filter(|s| script_sig.first().is_some_and(|n| *n as usize == s.len())) else { return false };
    let Ok(pk) = PublicKey::from_slice(maker_pk) else { return false };
    let shape = Shape { version: 1, time: time(p), prefix: legacy::prefix(p), inputs: vec![placeholder(), In { prevout: slot, sequence: u32::MAX }], outputs: vec![(0, Vec::new()), (pay_value, pay_script.to_vec())], lock_time: 0 };
    legacy::sighash(&shape, 1, &slot_script(&pk), legacy::SINGLE_ANYONECANPAY).is_ok_and(|d| legacy::verify(maker_pk, sig, &d, legacy::SINGLE_ANYONECANPAY))
}

/// A mint completing a slot, signed: the raw transaction, its fee and change.
pub struct Mint {
    pub raw: Vec<u8>,
    pub fee: u64,
    pub change: u64,
}

/// Complete slot `slot` (worth `slot_value`, signed `slot_sig`) with the minter's `coins` (P2PKH to `me`, key `sk`):
/// `item_value` to the minter at output 0, `pay_value` to `pay_script` at output 1, `opret` at output 2, change.
#[allow(clippy::too_many_arguments)]
pub fn complete(p: &ChainParams, f: &Fees, slot: OutPoint, slot_value: u64, slot_sig: &[u8], pay_value: u64, pay_script: &[u8], opret: &[u8], item_value: u64, coins: &[Coin], me: &[u8], sk: &SecretKey) -> Result<Mint, String> {
    let mut outputs = vec![(item_value, me.to_vec()), (pay_value, pay_script.to_vec()), (0, opret.to_vec())];
    let need = (item_value + pay_value).checked_sub(slot_value).unwrap_or(0);
    let mut sorted: Vec<&Coin> = coins.iter().filter(|c| c.outpoint != slot).collect();
    sorted.sort_by_key(|c| std::cmp::Reverse(c.value));
    let (mut chosen, mut have) = (Vec::new(), 0u64);
    for c in sorted {
        chosen.push(c);
        have += c.value;
        if have >= need + legs::price(f, 1 + chosen.len(), &outputs, true) {
            break;
        }
    }
    if chosen.is_empty() {
        return Err("no coins to pay with".into());
    }
    let with = legs::price(f, 1 + chosen.len(), &outputs, true);
    let without = legs::price(f, 1 + chosen.len(), &outputs, false);
    if have < need + without {
        return Err(format!("not enough coins: have {have}, need {}", need + without));
    }
    let left = have.saturating_sub(need + with);
    let (change, fee) = if have >= need + with && left >= f.dust { (left, with) } else { (0, have - need) };
    if change > 0 {
        outputs.push((change, me.to_vec()));
    }
    let mut inputs = vec![In { prevout: chosen[0].outpoint, sequence: u32::MAX }, In { prevout: slot, sequence: u32::MAX }];
    inputs.extend(chosen[1..].iter().map(|c| In { prevout: c.outpoint, sequence: u32::MAX }));
    let shape = Shape { version: 1, time: time(p), prefix: legacy::prefix(p), inputs, outputs, lock_time: 0 };
    let pk = PublicKey::from_secret_key(SECP256K1, sk).serialize();
    let mut sigs = vec![Vec::new(); shape.inputs.len()];
    for (i, s) in sigs.iter_mut().enumerate() {
        *s = if i == 1 {
            slot_sig.to_vec()
        } else {
            let d = legacy::sighash(&shape, i, me, legacy::ALL)?;
            legs::script_sig(&legacy::sign_for(p, sk, &d, legacy::ALL), &pk)
        };
    }
    Ok(Mint { raw: legacy::serialize(&shape, &sigs), fee, change })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_completed_slot_still_holds_the_makers_signature() {
        let p = &arcade_chain::params::PEPECOIN_TEST;
        let maker = SecretKey::from_slice(&[3; 32]).unwrap();
        let minter = SecretKey::from_slice(&[5; 32]).unwrap();
        let mpk = PublicKey::from_secret_key(SECP256K1, &maker);
        let pay = [vec![0x76, 0xa9, 0x14], vec![9; 20], vec![0x88, 0xac]].concat();
        let me = [vec![0x76, 0xa9, 0x14], vec![7; 20], vec![0x88, 0xac]].concat();
        let slot = OutPoint { txid: arcade_chain::Hash256([1; 32]), vout: 4 };
        let sig = sign_slot(p, &maker, slot, 100_546, &pay).unwrap();
        assert!(slot_sig_holds(p, &mpk.serialize(), &sig, slot, 100_546, &pay));
        assert!(!slot_sig_holds(p, &mpk.serialize(), &sig, slot, 100_545, &pay), "a different price doesn't hold");
        let f = Fees { per_kb: 1_000_000, dust: 546, soft_dust: false };
        let coins = vec![Coin { outpoint: OutPoint { txid: arcade_chain::Hash256([2; 32]), vout: 0 }, value: 10_000_000 }];
        let m = complete(p, &f, slot, 546, &sig, 100_546, &pay, &[0x6a, 1, 0], 546, &coins, &me, &minter).unwrap();
        let tx = arcade_chain::Tx::parse_with(&m.raw, &p.format).unwrap();
        assert_eq!(tx.inputs[1].prevout, slot);
        assert_eq!((tx.outputs[1].value, tx.outputs[1].script_pubkey.clone()), (100_546, pay.clone()));
        // The maker's digest over the finished transaction is the one signed.
        let shape = Shape {
            version: 1,
            time: time(p), prefix: legacy::prefix(p),
            inputs: tx.inputs.iter().map(|i| In { prevout: i.prevout, sequence: i.sequence }).collect(),
            outputs: tx.outputs.iter().map(|o| (o.value, o.script_pubkey.clone())).collect(),
            lock_time: 0,
        };
        let d = legacy::sighash(&shape, 1, &slot_script(&mpk), legacy::SINGLE_ANYONECANPAY).unwrap();
        assert!(legacy::verify(&mpk.serialize(), &sig[1..], &d, legacy::SINGLE_ANYONECANPAY));
        assert_eq!(10_000_000 + 546, tx.outputs.iter().map(|o| o.value).sum::<u64>() + m.fee);
    }
}
