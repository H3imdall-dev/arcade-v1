//! Signature and public key encodings (sigencoding.cpp) and signature checks (pubkey.cpp, secp256k1's schnorr
//! module): ECDSA read with libsecp256k1's lax DER parser and normalized to low S, as Bitcoin Cash Node does, and
//! Bitcoin Cash's Schnorr.

use crate::flags::*;
use crate::ScriptError;
use num_bigint::BigUint;
use secp256k1::{ecdsa, Message, PublicKey, Scalar, SecretKey, SECP256K1};

pub const SIGHASH_ALL: u32 = 1;
pub const SIGHASH_NONE: u32 = 2;
pub const SIGHASH_SINGLE: u32 = 3;
pub const SIGHASH_UTXOS: u32 = 0x20;
pub const SIGHASH_FORKID: u32 = 0x40;
pub const SIGHASH_ANYONECANPAY: u32 = 0x80;

/// SigHashType (sighashtype.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SigHashType(pub u32);

impl SigHashType {
    /// The base type (0x1f bits): 1, 2, 3, or anything else (unsupported, hashed as ALL in the legacy hash).
    pub fn base(self) -> u32 {
        self.0 & 0x1f
    }
    pub fn is_defined(self) -> bool {
        let b = self.0 & !(SIGHASH_FORKID | SIGHASH_ANYONECANPAY | SIGHASH_UTXOS);
        (SIGHASH_ALL..=SIGHASH_SINGLE).contains(&b)
    }
    pub fn fork(self) -> bool {
        self.0 & SIGHASH_FORKID != 0
    }
    pub fn anyone_can_pay(self) -> bool {
        self.0 & SIGHASH_ANYONECANPAY != 0
    }
    pub fn utxos(self) -> bool {
        self.0 & SIGHASH_UTXOS != 0
    }
}

/// GetHashType: the signature's last byte, 0 for an empty one.
pub fn hash_type(sig: &[u8]) -> SigHashType {
    SigHashType(sig.last().copied().unwrap_or(0) as u32)
}

/// IsValidDERSignatureEncoding (BIP66's strict DER).
pub fn is_valid_der(sig: &[u8]) -> bool {
    let n = sig.len();
    if !(8..=72).contains(&n) || sig[0] != 0x30 || sig[1] as usize != n - 2 || sig[2] != 0x02 {
        return false;
    }
    let len_r = sig[3] as usize;
    if len_r == 0 || sig[4] & 0x80 != 0 || len_r > n - 7 {
        return false;
    }
    if len_r > 1 && sig[4] == 0 && sig[5] & 0x80 == 0 {
        return false;
    }
    let start_s = len_r + 4;
    if sig[start_s] != 0x02 {
        return false;
    }
    let len_s = sig[start_s + 1] as usize;
    if len_s == 0 || sig[start_s + 2] & 0x80 != 0 || start_s + len_s + 2 != n {
        return false;
    }
    if len_s > 1 && sig[start_s + 2] == 0 && sig[start_s + 3] & 0x80 == 0 {
        return false;
    }
    true
}

/// CPubKey::CheckLowS: read lax, and S not above half the order.
pub fn is_low_s(sig: &[u8]) -> bool {
    let Ok(s) = ecdsa::Signature::from_der_lax(sig) else { return false };
    let mut n = s;
    n.normalize_s();
    n.serialize_compact() == s.serialize_compact()
}

fn check_raw_ecdsa(sig: &[u8], flags: u32) -> Result<(), ScriptError> {
    if sig.len() == 64 {
        return Err(ScriptError::SigBadLength);
    }
    if flags & (SCRIPT_VERIFY_DERSIG | SCRIPT_VERIFY_LOW_S | SCRIPT_VERIFY_STRICTENC) != 0 && !is_valid_der(sig) {
        return Err(ScriptError::SigDer);
    }
    if flags & SCRIPT_VERIFY_LOW_S != 0 && !is_low_s(sig) {
        return Err(ScriptError::SigHighS);
    }
    Ok(())
}

fn check_raw_schnorr(sig: &[u8]) -> Result<(), ScriptError> {
    if sig.len() == 64 { Ok(()) } else { Err(ScriptError::SigNonSchnorr) }
}

fn check_raw(sig: &[u8], flags: u32) -> Result<(), ScriptError> {
    if sig.len() == 64 { Ok(()) } else { check_raw_ecdsa(sig, flags) }
}

/// CheckDataSignatureEncoding: OP_CHECKDATASIG's signature (no hash type).
pub fn check_data_sig_encoding(sig: &[u8], flags: u32) -> Result<(), ScriptError> {
    if sig.is_empty() { Ok(()) } else { check_raw(sig, flags) }
}

fn check_sighash_encoding(sig: &[u8], flags: u32) -> Result<(), ScriptError> {
    if flags & SCRIPT_VERIFY_STRICTENC != 0 {
        let t = hash_type(sig);
        if !t.is_defined() {
            return Err(ScriptError::SigHashtype);
        }
        let fork_on = flags & SCRIPT_ENABLE_SIGHASH_FORKID != 0;
        if !fork_on && t.fork() {
            return Err(ScriptError::IllegalForkid);
        }
        if fork_on && !t.fork() {
            return Err(ScriptError::MustUseForkid);
        }
        if t.utxos() && (flags & SCRIPT_ENABLE_TOKENS == 0 || !t.fork() || !fork_on || t.anyone_can_pay()) {
            return Err(ScriptError::SigHashtype);
        }
    }
    Ok(())
}

/// The kind a transaction signature must be (CheckTransaction{,ECDSA,Schnorr}SignatureEncoding).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Any,
    Ecdsa,
    Schnorr,
}

pub fn check_tx_sig_encoding(sig: &[u8], flags: u32, kind: Kind) -> Result<(), ScriptError> {
    if sig.is_empty() {
        return Ok(());
    }
    let raw = &sig[..sig.len() - 1];
    match kind {
        Kind::Any => check_raw(raw, flags)?,
        Kind::Ecdsa => check_raw_ecdsa(raw, flags)?,
        Kind::Schnorr => check_raw_schnorr(raw)?,
    }
    check_sighash_encoding(sig, flags)
}

/// CheckPubKeyEncoding: with STRICTENC, a compressed or uncompressed key.
pub fn check_pubkey_encoding(pk: &[u8], flags: u32) -> Result<(), ScriptError> {
    if flags & SCRIPT_VERIFY_STRICTENC != 0 {
        let ok = match pk.len() {
            33 => pk[0] == 2 || pk[0] == 3,
            65 => pk[0] == 4,
            _ => false,
        };
        if !ok {
            return Err(ScriptError::PubkeyType);
        }
    }
    Ok(())
}

/// CPubKey's validity before parsing (Set/GetLen): its first byte gives its size.
pub fn pubkey_size_ok(pk: &[u8]) -> bool {
    let want = match pk.first() {
        Some(2 | 3) => 33,
        Some(4 | 6 | 7) => 65,
        _ => return false,
    };
    pk.len() == want
}

fn parse_pubkey(pk: &[u8]) -> Option<PublicKey> {
    if !pubkey_size_ok(pk) {
        return None;
    }
    PublicKey::from_slice(pk).ok()
}

/// CPubKey::VerifyECDSA: lax DER, low-S normalized.
pub fn verify_ecdsa(sig: &[u8], pk: &[u8], hash: &[u8; 32]) -> bool {
    let Some(p) = parse_pubkey(pk) else { return false };
    let Ok(mut s) = ecdsa::Signature::from_der_lax(sig) else { return false };
    s.normalize_s();
    SECP256K1.verify_ecdsa(&Message::from_digest(*hash), &s, &p).is_ok()
}

const ORDER: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xba, 0xae, 0xdc,
    0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];
const FIELD_P: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xfc, 0x2f,
];

fn to32(b: &BigUint) -> [u8; 32] {
    let v = b.to_bytes_be();
    let mut o = [0u8; 32];
    o[32 - v.len()..].copy_from_slice(&v);
    o
}

/// Bitcoin Cash's Schnorr (secp256k1_schnorr_verify): sig = r | s; e = SHA256(r | compressed P | m) mod n;
/// R = sG - eP must not be infinity, have x = r and a y that is a quadratic residue.
pub fn verify_schnorr(sig: &[u8], pk: &[u8], hash: &[u8; 32]) -> bool {
    if sig.len() != 64 {
        return false;
    }
    let Some(p) = parse_pubkey(pk) else { return false };
    let n = BigUint::from_bytes_be(&ORDER);
    let s = BigUint::from_bytes_be(&sig[32..]);
    if s >= n {
        return false;
    }
    let mut pre = Vec::with_capacity(97);
    pre.extend_from_slice(&sig[..32]);
    pre.extend_from_slice(&p.serialize());
    pre.extend_from_slice(hash);
    let e = BigUint::from_bytes_be(&crate::sha256(&pre)) % &n;
    // -eP (None: e = 0, the point at infinity).
    let neg_ep = if e == BigUint::ZERO {
        None
    } else {
        let ne = Scalar::from_be_bytes(to32(&(&n - &e))).expect("below the order");
        match p.mul_tweak(SECP256K1, &ne) {
            Ok(q) => Some(q),
            Err(_) => return false,
        }
    };
    let sg = if s == BigUint::ZERO {
        None
    } else {
        Some(PublicKey::from_secret_key(SECP256K1, &SecretKey::from_slice(&to32(&s)).expect("in range")))
    };
    let r = match (sg, neg_ep) {
        (Some(a), Some(b)) => match a.combine(&b) {
            Ok(r) => r,
            Err(_) => return false, // infinity
        },
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return false,
    };
    let u = r.serialize_uncompressed();
    if u[1..33] != sig[..32] {
        return false;
    }
    // Euler's criterion: y^((p-1)/2) = 1.
    let pf = BigUint::from_bytes_be(&FIELD_P);
    let y = BigUint::from_bytes_be(&u[33..]);
    y.modpow(&((&pf - 1u32) >> 1), &pf) == BigUint::from(1u32)
}

/// BaseSignatureChecker::VerifySignature: 64 bytes are Schnorr, anything else ECDSA.
pub fn verify_signature(sig: &[u8], pk: &[u8], hash: &[u8; 32]) -> bool {
    if !pubkey_size_ok(pk) {
        return false;
    }
    use std::sync::atomic::Ordering::Relaxed;
    if sig.len() == 64 {
        crate::stats::SCHNORR.fetch_add(1, Relaxed);
        verify_schnorr(sig, pk, hash)
    } else {
        crate::stats::ECDSA.fetch_add(1, Relaxed);
        verify_ecdsa(sig, pk, hash)
    }
}

/// Sign `hash` with Bitcoin Cash's Schnorr, R's y made a quadratic residue by negating the nonce. The nonce is
/// deterministic (an RFC 6979-style HMAC-SHA256 of the key, the hash and "Schnorr+SHA256  "); any nonce gives a
/// valid signature, so it need not be Bitcoin Cash Node's byte for byte. For tests and the wallet.
pub fn sign_schnorr(key: &SecretKey, hash: &[u8; 32]) -> [u8; 64] {
    let n = BigUint::from_bytes_be(&ORDER);
    let pf = BigUint::from_bytes_be(&FIELD_P);
    let p = PublicKey::from_secret_key(SECP256K1, key);
    let x = BigUint::from_bytes_be(&key.secret_bytes());
    let mut counter = 0u32;
    loop {
        let k0 = nonce(&key.secret_bytes(), hash, b"Schnorr+SHA256  ", counter);
        counter += 1;
        let k0 = BigUint::from_bytes_be(&k0);
        if k0 == BigUint::ZERO || k0 >= n {
            continue;
        }
        let r = PublicKey::from_secret_key(SECP256K1, &SecretKey::from_slice(&to32(&k0)).unwrap());
        let u = r.serialize_uncompressed();
        let y = BigUint::from_bytes_be(&u[33..]);
        let k = if y.modpow(&((&pf - 1u32) >> 1), &pf) == BigUint::from(1u32) { k0 } else { &n - k0 };
        let mut pre = Vec::with_capacity(97);
        pre.extend_from_slice(&u[1..33]);
        pre.extend_from_slice(&p.serialize());
        pre.extend_from_slice(hash);
        let e = BigUint::from_bytes_be(&crate::sha256(&pre)) % &n;
        let s = (k + e * &x) % &n;
        let mut out = [0u8; 64];
        out[..32].copy_from_slice(&u[1..33]);
        out[32..].copy_from_slice(&to32(&s));
        return out;
    }
}

/// HMAC-SHA256 deterministic nonce (RFC 6979 3.2, as libsecp256k1's rfc6979_hmac_sha256 with key | msg | extra).
fn nonce(key: &[u8; 32], msg: &[u8; 32], extra: &[u8; 16], skip: u32) -> [u8; 32] {
    fn hmac(k: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut kb = [0u8; 64];
        kb[..k.len()].copy_from_slice(k);
        let mut inner = Vec::with_capacity(64 + 128);
        inner.extend(kb.iter().map(|b| b ^ 0x36));
        for p in parts {
            inner.extend_from_slice(p);
        }
        let ih = crate::sha256(&inner);
        let mut outer: Vec<u8> = kb.iter().map(|b| b ^ 0x5c).collect();
        outer.extend_from_slice(&ih);
        crate::sha256(&outer)
    }
    let seed: Vec<u8> = [&key[..], &msg[..], &extra[..]].concat();
    let (mut v, mut k) = ([1u8; 32], [0u8; 32]);
    k = hmac(&k, &[&v, &[0], &seed]);
    v = hmac(&k, &[&v]);
    k = hmac(&k, &[&v, &[1], &seed]);
    v = hmac(&k, &[&v]);
    let mut i = 0;
    loop {
        v = hmac(&k, &[&v]);
        if i == skip {
            return v;
        }
        i += 1;
        k = hmac(&k, &[&v, &[0]]);
        v = hmac(&k, &[&v]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bchvm_schnorr_sign_verify() {
        let key = SecretKey::from_slice(&[0x12; 32]).unwrap();
        let pk = PublicKey::from_secret_key(SECP256K1, &key);
        for m in 0u8..20 {
            let hash = crate::sha256(&[m]);
            let sig = sign_schnorr(&key, &hash);
            assert!(verify_schnorr(&sig, &pk.serialize(), &hash), "{m}");
            assert!(verify_schnorr(&sig, &pk.serialize_uncompressed(), &hash));
            let mut bad = sig;
            bad[40] ^= 1;
            assert!(!verify_schnorr(&bad, &pk.serialize(), &hash));
            assert!(!verify_schnorr(&sig, &pk.serialize(), &crate::sha256(&[m, 1])));
        }
    }
}
