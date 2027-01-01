//! The hash-and-time lock of every arcade swap on a key-hash chain (the original arcade's htlc.py, byte for byte):
//!
//!   OP_IF OP_SHA256 <H> OP_EQUALVERIFY <claimer key> OP_CHECKSIG
//!   OP_ELSE <time> OP_CHECKLOCKTIMEVERIFY OP_DROP <refunder key> OP_CHECKSIG OP_ENDIF
//!
//! held at its P2SH address. The claim spends it with `<sig> <secret> OP_1 <redeem>`; the refund with
//! `<sig> OP_0 <redeem>`, the lock's time as nLockTime and every input not final. Both SIGHASH_ALL, the legacy
//! signature hash (legacy.rs); on Bitcoin Cash SIGHASH_ALL | SIGHASH_FORKID and its digest (arcade_bchvm::sighash),
//! which is all its nodes take. The time is a time, never a height. Vectors: tests/data/htlc_vectors.json, made
//! with the original's own htlc.py.

use crate::legacy::{self, In, Shape, ALL};
use crate::tx::push;
use arcade_chain::params::ChainParams;
use arcade_chain::OutPoint;
use arcade_ledger::digidollar::encode_script_num;
use secp256k1::SecretKey;
use sha2::{Digest, Sha256};

/// What taking a coin out of a lock pays the network on the Dogecoin family (htlc.SPEND_FEE).
pub const SPEND_FEE: u64 = 1_000_000;
/// The least a payout out of a lock may be (htlc.DUST).
pub const DUST: u64 = 1_000_000;
pub const NOT_FINAL: u32 = 0xffff_fffe;
/// OP_SIZE 32 OP_EQUALVERIFY: the item on top is 32 bytes long.
pub const SIZE_32: [u8; 4] = [0x82, 0x01, 0x20, 0x88];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Htlc {
    pub hash: [u8; 32],
    /// Compressed public keys (33 bytes).
    pub claimer: Vec<u8>,
    pub refunder: Vec<u8>,
    /// The claim takes only a 32-byte secret (`OP_SIZE 32 OP_EQUALVERIFY` first in its branch). A swap's maker
    /// locks this way: the taker makes the secret, and one of another length could open the maker's lock yet not
    /// a lock that takes 32 bytes only (a DigiDollar lock's claim), stranding the maker's side.
    pub sized: bool,
    pub time: u32,
}

pub fn hash_of(secret: &[u8]) -> [u8; 32] {
    Sha256::digest(secret).into()
}

impl Htlc {
    pub fn redeem(&self) -> Vec<u8> {
        let mut s = vec![0x63];
        if self.sized {
            s.extend_from_slice(&SIZE_32);
        }
        s.push(0xa8);
        push(&mut s, &self.hash);
        s.push(0x88);
        push(&mut s, &self.claimer);
        s.extend_from_slice(&[0xac, 0x67]);
        push(&mut s, &encode_script_num(self.time as i64));
        s.extend_from_slice(&[0xb1, 0x75]);
        push(&mut s, &self.refunder);
        s.extend_from_slice(&[0xac, 0x68]);
        s
    }

    /// Read a redeem script back (htlc.parse): None unless it is exactly this lock's form.
    pub fn parse(r: &[u8]) -> Option<Htlc> {
        let sized = r.get(1..5) == Some(&SIZE_32[..]);
        let mut at = 0usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let b = r.get(at..at + n)?;
            at += n;
            Some(b)
        };
        if take(1)? != [0x63] {
            return None;
        }
        if sized {
            take(4)?;
        }
        if take(1)? != [0xa8] || take(1)? != [32] {
            return None;
        }
        let hash: [u8; 32] = take(32)?.try_into().ok()?;
        if take(1)? != [0x88] || take(1)? != [33] {
            return None;
        }
        let claimer = take(33)?.to_vec();
        if take(2)? != [0xac, 0x67] {
            return None;
        }
        let n = *take(1)?.first()? as usize;
        if n == 0 || n > 5 {
            return None;
        }
        let tb = take(n)?;
        let time = arcade_ledger::digidollar::script_num(tb)?;
        if take(2)? != [0xb1, 0x75] || take(1)? != [33] {
            return None;
        }
        let refunder = take(33)?.to_vec();
        if take(2)? != [0xac, 0x68] || at != r.len() {
            return None;
        }
        Some(Htlc { hash, claimer, refunder, sized, time: u32::try_from(time).ok()? })
    }

    pub fn script(&self) -> Vec<u8> {
        let h = arcade_ledger::address::hash160(&self.redeem());
        arcade_ledger::address::p2sh_script(&h)
    }

    pub fn address(&self, p: &ChainParams) -> String {
        arcade_ledger::address::wallet_address_of(&self.script(), p).unwrap_or_default()
    }
}

/// A minimal push of a stack item, as relay policy wants it (htlc._push_item).
fn push_item(s: &mut Vec<u8>, item: &[u8]) {
    if item.len() == 1 && (1..=16).contains(&item[0]) {
        s.push(0x50 + item[0]);
    } else if item == [0x81] {
        s.push(0x4f);
    } else {
        push(s, item);
    }
}

/// One coin out of the lock, the whole of it less the fee, to `to` (htlc.pay_out with no operator outputs).
pub fn pay_out(coins: &[(OutPoint, u64)], to: &[u8], fee: u64) -> Result<Vec<(u64, Vec<u8>)>, String> {
    pay_out_least(coins, to, fee, DUST)
}

/// As [`pay_out`], the least payout `dust` (a chain whose own dust line is not 0.01 coin).
pub fn pay_out_least(coins: &[(OutPoint, u64)], to: &[u8], fee: u64, dust: u64) -> Result<Vec<(u64, Vec<u8>)>, String> {
    let total: u64 = coins.iter().map(|c| c.1).sum();
    let value = total.checked_sub(fee).filter(|v| *v >= dust).ok_or("the lock holds too little to pay for its own spend")?;
    Ok(vec![(value, to.to_vec())])
}

/// The time field of a claim or refund on a chain whose transactions carry one (Kotia): now. The network takes a
/// transaction only with a time no earlier than every transaction it spends (the lock, made minutes or hours before)
/// and no later than its block's; it was 0 before 2026-11-22, which Kotia refuses.
fn tx_time_now() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0)
}

fn spend(p: &ChainParams, lock: &Htlc, coins: &[(OutPoint, u64)], outputs: Vec<(u64, Vec<u8>)>, sign: &dyn Fn(&[u8; 32]) -> Vec<u8>, secret: Option<&[u8]>, time: u32) -> Result<Vec<u8>, String> {
    let redeem = lock.redeem();
    let (lock_time, sequence) = if secret.is_some() { (0, 0xffff_ffff) } else { (lock.time, NOT_FINAL) };
    let shape = Shape {
        version: 1,
        time: p.format.tx_time.then_some(time),
        prefix: legacy::prefix(p),
        inputs: coins.iter().map(|c| In { prevout: c.0, sequence }).collect(),
        outputs,
        lock_time,
    };
    // Bitcoin Cash: each input's FORKID digest (the coin's value in it).
    let cash = if p.format.cash { Some(forkid_digests(&shape, coins, lock)?) } else { None };
    let mut sigs = Vec::new();
    for i in 0..coins.len() {
        let d = match &cash {
            Some(v) => v[i],
            None => legacy::sighash(&shape, i, &redeem, ALL)?,
        };
        let mut ss = Vec::new();
        push(&mut ss, &sign(&d));
        match secret {
            Some(s) => {
                push_item(&mut ss, s);
                ss.push(0x51);
            }
            None => ss.push(0x00),
        }
        push(&mut ss, &redeem);
        sigs.push(ss);
    }
    Ok(legacy::serialize(&shape, &sigs))
}

/// Bitcoin Cash's hash type for a lock's claim and refund: SIGHASH_ALL | SIGHASH_FORKID.
pub const ALL_FORKID: u32 = 0x41;

/// The hash type a lock's spend on `p` signs with.
pub fn hash_type(p: &ChainParams) -> u32 {
    if p.format.cash { ALL_FORKID } else { ALL }
}

/// Every input's SIGHASH_ALL | SIGHASH_FORKID digest of `shape`, each spending a coin of the lock (`coins`' values).
fn forkid_digests(shape: &Shape, coins: &[(OutPoint, u64)], lock: &Htlc) -> Result<Vec<[u8; 32]>, String> {
    let raw = legacy::serialize(shape, &[]);
    let tx = arcade_chain::Tx::parse_with(&raw, &arcade_chain::Format::BITCOIN_CASH).map_err(|e| e.to_string())?;
    let (script, redeem) = (lock.script(), lock.redeem());
    let spent: Vec<arcade_bchvm::Coin> = coins.iter().map(|c| arcade_bchvm::Coin { value: c.1, script: &script }).collect();
    let ctx = arcade_bchvm::TxContext::new(&tx, &spent);
    let t = arcade_bchvm::sig::SigHashType(ALL_FORKID);
    Ok((0..coins.len()).map(|i| arcade_bchvm::sighash::signature_hash(&redeem, &ctx, i, t, arcade_bchvm::flags::SCRIPT_ENABLE_SIGHASH_FORKID).0).collect())
}

/// The claim: every coin of the lock spent with the secret, signed by the claimer (htlc.claimed).
pub fn claim(p: &ChainParams, lock: &Htlc, coins: &[(OutPoint, u64)], outputs: Vec<(u64, Vec<u8>)>, secret: &[u8], key: &SecretKey) -> Result<Vec<u8>, String> {
    if hash_of(secret) != lock.hash {
        return Err("that secret does not open this lock".into());
    }
    spend(p, lock, coins, outputs, &|d| legacy::sign_for(p, key, d, hash_type(p)), Some(secret), tx_time_now())
}

/// The refund, signed by the refunder, nLockTime the lock's time (htlc.refunded).
pub fn refund(p: &ChainParams, lock: &Htlc, coins: &[(OutPoint, u64)], outputs: Vec<(u64, Vec<u8>)>, key: &SecretKey) -> Result<Vec<u8>, String> {
    spend(p, lock, coins, outputs, &|d| legacy::sign_for(p, key, d, hash_type(p)), None, tx_time_now())
}

/// The secret a claim revealed (htlc.secret_from_script_sig): any item its input script leaves whose SHA-256 is the
/// lock's hash, the last item being the lock's own redeem script.
///
/// Read as pushes first (every push opcode, OP_PUSHDATA4 included: a claim may push its secret in any form consensus
/// takes, minimal pushes being relay policy only). Should the script still not read, any 32 bytes in it whose SHA-256
/// is the hash are the secret: a push is contiguous, so a 32-byte secret is always somewhere in the bytes, and a
/// maker that found no secret would take the spend for its own refund and never claim the taker's lock (2026-12-03
/// review, wallet-3).
pub fn secret_from_script_sig(script_sig: &[u8], redeem: &[u8]) -> Option<Vec<u8>> {
    secret_opening(script_sig, &Htlc::parse(redeem)?.hash)
}

/// The secret of `hash` in an input script. The hash is all it takes: nothing about the lock's own form (a key of
/// another length in it, say) may keep a revealed secret from being seen.
pub fn secret_opening(script_sig: &[u8], hash: &[u8; 32]) -> Option<Vec<u8>> {
    if let Some(s) = pushes(script_sig).and_then(|items| items.into_iter().find(|i| hash_of(i) == *hash)) {
        return Some(s);
    }
    script_sig.windows(32).find(|w| hash_of(w) == *hash).map(<[u8]>::to_vec)
}

/// Whether `key` may be named in a lock: a compressed public key (33 bytes) that is a point, the only form
/// [`Htlc::parse`] and every arcade's own keys have.
pub fn key_ok(key: &[u8]) -> bool {
    key.len() == 33 && secp256k1::PublicKey::from_slice(key).is_ok()
}

/// The stack an input script leaves (pushes only).
fn pushes(s: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let op = s[i];
        i += 1;
        let n = match op {
            0x00 => {
                out.push(vec![]);
                continue;
            }
            0x4f => {
                out.push(vec![0x81]);
                continue;
            }
            0x51..=0x60 => {
                out.push(vec![op - 0x50]);
                continue;
            }
            1..=0x4b => op as usize,
            0x4c => {
                let n = *s.get(i)? as usize;
                i += 1;
                n
            }
            0x4d => {
                let n = u16::from_le_bytes([*s.get(i)?, *s.get(i + 1)?]) as usize;
                i += 2;
                n
            }
            0x4e => {
                let n = u32::from_le_bytes([*s.get(i)?, *s.get(i + 1)?, *s.get(i + 2)?, *s.get(i + 3)?]) as usize;
                i += 4;
                n
            }
            _ => return None,
        };
        out.push(s.get(i..i.checked_add(n)?)?.to_vec());
        i += n;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::hash::Hash256;
    use serde_json::Value;

    /// The original's htlc.py: redeem scripts, addresses, and whole claims and refunds (its signer stood in by
    /// "the digest, then 01", so a match checks every signature hash and every byte around it).
    #[test]
    fn locks_claims_and_refunds_match_the_original() {
        let v: Value = serde_json::from_str(include_str!("../tests/data/htlc_vectors.json")).unwrap();
        assert_eq!(v["spend_fee"].as_u64(), Some(SPEND_FEE));
        let p = &arcade_chain::params::PEPECOIN_TEST;
        for t in v["vectors"].as_array().unwrap() {
            let lock = Htlc {
                hash: hex::decode(t["hash"].as_str().unwrap()).unwrap().try_into().unwrap(),
                claimer: hex::decode(t["claimer"].as_str().unwrap()).unwrap(),
                refunder: hex::decode(t["refunder"].as_str().unwrap()).unwrap(),
                time: t["locktime"].as_u64().unwrap() as u32,
                sized: false,
            };
            assert_eq!(hex::encode(lock.redeem()), t["redeem"].as_str().unwrap());
            assert_eq!(Htlc::parse(&lock.redeem()).as_ref(), Some(&lock));
            assert_eq!(lock.address(p), t["address"].as_str().unwrap());
            let c = &t["coin"];
            let coins = [(OutPoint { txid: Hash256::from_hex(c["txid"].as_str().unwrap()).unwrap(), vout: c["vout"].as_u64().unwrap() as u32 }, c["value"].as_u64().unwrap())];
            let outs: Vec<(u64, Vec<u8>)> = t["outputs"].as_array().unwrap().iter().map(|o| (o[0].as_u64().unwrap(), hex::decode(o[1].as_str().unwrap()).unwrap())).collect();
            let to = arcade_ledger::address::p2pkh_script_for_address(p, t["to"].as_str().unwrap()).unwrap();
            assert_eq!(pay_out(&coins, &to, SPEND_FEE).unwrap(), outs);
            let fake = |d: &[u8; 32]| { let mut s = d.to_vec(); s.push(1); s };
            let secret = hex::decode(t["secret"].as_str().unwrap()).unwrap();
            let claim = spend(p, &lock, &coins, outs.clone(), &fake, Some(&secret), 0).unwrap();
            assert_eq!(hex::encode(&claim), t["claim"].as_str().unwrap());
            let refund = spend(p, &lock, &coins, outs, &fake, None, 0).unwrap();
            assert_eq!(hex::encode(&refund), t["refund"].as_str().unwrap());
            // The secret reads back off the claim's input script.
            let tx = arcade_chain::Tx::parse_with(&claim, &p.format).unwrap();
            assert_eq!(secret_from_script_sig(&tx.inputs[0].script_sig, &lock.redeem()), Some(secret));
        }
    }

    /// Bitcoin Cash: a claim and a refund sign with SIGHASH_ALL | SIGHASH_FORKID, and Bitcoin Cash's own script machine
    /// (arcade_bchvm, Bitcoin Cash Node's rules at testnet4's tip) takes both; a legacy-signed claim it refuses.
    #[test]
    fn bitcoin_cash_claims_and_refunds_sign_with_forkid() {
        let p = &arcade_chain::params::BITCOIN_CASH_TEST;
        let sk = |b: u8| SecretKey::from_slice(&[b; 32]).unwrap();
        let pk = |b: u8| secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &sk(b)).serialize().to_vec();
        let secret = [7u8; 32];
        let lock = Htlc { hash: hash_of(&secret), claimer: pk(1), refunder: pk(2), sized: true, time: 1_800_000_000 };
        let script = lock.script();
        let coins = [(OutPoint { txid: Hash256([9; 32]), vout: 1 }, 150_000), (OutPoint { txid: Hash256([8; 32]), vout: 0 }, 40_000)];
        let to = arcade_ledger::address::p2pkh_script(&[3; 20]);
        let flags = arcade_bchvm::flags::block_flags(&arcade_bchvm::flags::TEST4, 340_000);
        let run = |raw: &[u8], values: [u64; 2]| -> Result<(), arcade_bchvm::ScriptError> {
            let tx = arcade_chain::Tx::parse_with(raw, &p.format).unwrap();
            let spent: Vec<arcade_bchvm::Coin> = values.iter().map(|v| arcade_bchvm::Coin { value: *v, script: &script }).collect();
            let ctx = arcade_bchvm::TxContext::new(&tx, &spent);
            (0..2).try_for_each(|i| arcade_bchvm::verify_input(&ctx, i, flags).map(|_| ()))
        };
        let outs = vec![(189_000, to.clone())];
        let claim = claim(p, &lock, &coins, outs.clone(), &secret, &sk(1)).unwrap();
        run(&claim, [150_000, 40_000]).unwrap();
        // The digest covers each coin's value.
        assert_eq!(run(&claim, [150_001, 40_000]), Err(arcade_bchvm::ScriptError::SigNullFail));
        let refund = refund(p, &lock, &coins, outs.clone(), &sk(2)).unwrap();
        run(&refund, [150_000, 40_000]).unwrap();
        // The wallet's own check agrees (it runs the same machine on a cash chain).
        let utxos: Vec<crate::tx::Utxo> = coins.iter().map(|c| crate::tx::Utxo { outpoint: c.0, value: c.1, script: script.clone() }).collect();
        for raw in [&claim, &refund] {
            let tx = arcade_chain::Tx::parse_with(raw, &p.format).unwrap();
            assert!((0..2).all(|i| crate::verify::input(p, &tx, &utxos, i).is_ok()));
        }
        // Signed the legacy way (hash type 01), Bitcoin Cash Node refuses it.
        let legacy = claim_on(&arcade_chain::params::PEPECOIN_TEST, &lock, &coins, outs, &secret, &sk(1));
        assert_eq!(run(&legacy, [150_000, 40_000]), Err(arcade_bchvm::ScriptError::MustUseForkid));
    }

    fn claim_on(p: &ChainParams, lock: &Htlc, coins: &[(OutPoint, u64)], outs: Vec<(u64, Vec<u8>)>, secret: &[u8], key: &SecretKey) -> Vec<u8> {
        claim(p, lock, coins, outs, secret, key).unwrap()
    }

    /// On Kotia (transactions carry a time, Format::POS_TIMED) a claim and a refund write the time now, signed (it is
    /// in the legacy signature hash), and every signature is low-S (Kotia requires LOW_S).
    #[test]
    fn kotia_claims_and_refunds_carry_the_time_and_low_s() {
        let p = &arcade_chain::params::KOTIA_MAIN;
        assert!(p.format.tx_time);
        let sk = |b: u8| SecretKey::from_slice(&[b; 32]).unwrap();
        let pk = |b: u8| secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &sk(b)).serialize().to_vec();
        let secret = [5u8; 32];
        let lock = Htlc { hash: hash_of(&secret), claimer: pk(1), refunder: pk(2), time: 1_794_000_000, sized: false };
        let coins = [(OutPoint { txid: Hash256([3; 32]), vout: 1 }, 50_000_000u64)];
        let outs = pay_out(&coins, &arcade_ledger::address::p2pkh_script(&arcade_ledger::address::hash160(&pk(1))), SPEND_FEE).unwrap();
        let before = tx_time_now();
        for (raw, signer, is_claim) in [
            (claim(p, &lock, &coins, outs.clone(), &secret, &sk(1)).unwrap(), 1u8, true),
            (refund(p, &lock, &coins, outs.clone(), &sk(2)).unwrap(), 2u8, false),
        ] {
            let tx = arcade_chain::Tx::parse_with(&raw, &p.format).unwrap();
            let t = tx.time.expect("a timed transaction");
            assert!(t >= before && t <= tx_time_now() + 1, "the time now, not 0: {t}");
            assert_eq!(tx.lock_time, if is_claim { 0 } else { lock.time });
            let items = pushes(&tx.inputs[0].script_sig).unwrap();
            let sig = &items[0];
            let s = secp256k1::ecdsa::Signature::from_der(&sig[..sig.len() - 1]).unwrap();
            let mut low = s;
            low.normalize_s();
            assert_eq!(s, low, "low-S");
            // Signed over the time: the same transaction with another time doesn't verify.
            let shape = |time: u32| Shape {
                version: 1,
                time: Some(time),
                prefix: None,
                inputs: vec![In { prevout: coins[0].0, sequence: if is_claim { 0xffff_ffff } else { NOT_FINAL } }],
                outputs: outs.clone(),
                lock_time: tx.lock_time,
            };
            assert_eq!(legacy::serialize(&shape(t), &tx.inputs.iter().map(|i| i.script_sig.clone()).collect::<Vec<_>>()), raw);
            let d = legacy::sighash(&shape(t), 0, &lock.redeem(), ALL).unwrap();
            assert!(legacy::verify(&pk(signer), sig, &d, ALL));
            let d0 = legacy::sighash(&shape(0), 0, &lock.redeem(), ALL).unwrap();
            assert!(!legacy::verify(&pk(signer), sig, &d0, ALL));
        }
    }

    /// A maker's lock takes a 32-byte secret only: OP_SIZE 32 OP_EQUALVERIFY opens its claim branch, it reads back
    /// as itself, has its own address, and a claim of it still gives the secret up.
    #[test]
    fn a_sized_lock_checks_the_secret_is_32_bytes() {
        let k = |b: u8| secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &SecretKey::from_slice(&[b; 32]).unwrap()).serialize().to_vec();
        let plain = Htlc { hash: hash_of(&[5; 32]), claimer: k(1), refunder: k(2), time: 1_794_000_000, sized: false };
        let sized = Htlc { sized: true, ..plain.clone() };
        let (a, b) = (plain.redeem(), sized.redeem());
        assert_eq!(&b[..6], &[0x63, 0x82, 0x01, 0x20, 0x88, 0xa8]);
        assert_eq!(b.len(), a.len() + 4);
        assert_eq!(&b[5..], &a[1..]);
        assert_eq!(Htlc::parse(&a), Some(plain.clone()));
        assert_eq!(Htlc::parse(&b), Some(sized.clone()));
        assert_ne!(plain.script(), sized.script());
        let mut sig = vec![9u8; 71];
        sig.push(1);
        let mut ss = Vec::new();
        push_item(&mut ss, &sig);
        push_item(&mut ss, &[5; 32]);
        push_item(&mut ss, &[1]);
        push_item(&mut ss, &b);
        assert_eq!(secret_from_script_sig(&ss, &b), Some(vec![5; 32]));
    }

    /// A claim may push its secret with any push opcode consensus takes: OP_PUSHDATA4 included (minimal pushes are
    /// relay policy, and a miner can take a claim that breaks it). The maker reads the secret all the same; before,
    /// such a claim read as no secret, the maker took it for its own refund and never claimed the taker's lock
    /// (2026-12-03 review, wallet-3). A script that doesn't read as pushes at all still gives up a secret it holds.
    #[test]
    fn a_secret_pushed_any_way_is_read() {
        let k = |b: u8| secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &SecretKey::from_slice(&[b; 32]).unwrap()).serialize().to_vec();
        let secret = [6u8; 32];
        for sized in [false, true] {
            let lock = Htlc { hash: hash_of(&secret), claimer: k(1), refunder: k(2), time: 1_794_000_000, sized };
            let redeem = lock.redeem();
            let mut sig = vec![9u8; 71];
            sig.push(1);
            let mut honest = Vec::new();
            push_item(&mut honest, &sig);
            push_item(&mut honest, &secret);
            push_item(&mut honest, &[1]);
            push_item(&mut honest, &redeem);
            // The same claim, its secret pushed with OP_PUSHDATA1, 2 and 4.
            for (op, len) in [(0x4cu8, vec![32u8]), (0x4d, vec![32, 0]), (0x4e, vec![32, 0, 0, 0])] {
                let mut ss = Vec::new();
                push_item(&mut ss, &sig);
                ss.push(op);
                ss.extend_from_slice(&len);
                ss.extend_from_slice(&secret);
                push_item(&mut ss, &[1]);
                push_item(&mut ss, &redeem);
                assert_eq!(pushes(&ss).unwrap()[1], secret.to_vec(), "{op:#x}");
                assert_eq!(secret_from_script_sig(&ss, &redeem), Some(secret.to_vec()), "{op:#x} sized={sized}");
            }
            // Not pushes at all (an opcode a scriptSig can't hold): the secret's bytes are still found.
            let mut odd = vec![0x50];
            odd.extend_from_slice(&honest);
            assert_eq!(pushes(&odd), None);
            assert_eq!(secret_from_script_sig(&odd, &redeem), Some(secret.to_vec()));
            // A refund shows no secret.
            let mut refund = Vec::new();
            push_item(&mut refund, &sig);
            refund.push(0);
            push_item(&mut refund, &redeem);
            assert_eq!(secret_from_script_sig(&refund, &redeem), None);
        }
        // A PUSHDATA4 length past the script's end is no push, and no overflow.
        assert_eq!(pushes(&[0x4e, 0xff, 0xff, 0xff, 0xff, 1]), None);
    }
}
