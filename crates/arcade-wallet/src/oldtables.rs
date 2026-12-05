//! Signatures that Shibacoin's miners accept as well.
//!
//! shibatoshi 1.0.3 and 1.0.4 (still run by Shibacoin's miners and its Blockbook in December 2026) were built with
//! four flipped bits in libsecp256k1's precomputed tables for G (`secp256k1_pre_g` entries 1509 and 2393,
//! `secp256k1_pre_g_128` entries 1787 and 2787, window 15). shibatoshi 1.2.1 has the right tables, the same as Dogecoin
//! Core 1.14.9's. A node with the wrong tables checks an ECDSA signature by adding up multiples of G read from them: when
//! one of those four entries is read, the sum is wrong and a valid signature is refused (NULLFAIL), and the node bans the
//! peer that sent it. About 1 signature in 250 is hit; such a transaction is never mined.
//!
//! Which entries a check reads depends only on u1 = digest / s (mod n), so a signer can tell beforehand: [`sign`] keeps
//! the usual RFC6979 signature unless the old tables would refuse it, then signs again with extra nonce data (1, 2, …)
//! until they wouldn't; the same key and digest still give the same signature.
//!
//! Only Shibacoin needs it, so [`sign_for`] does it there alone: every other chain keeps exactly the signature its Core
//! makes. The wallet's own sends, Doginals, swap locks and multisig vaults sign through it; a website's PSBT, which
//! names no chain, and the page chain's trades and prizes are signed as before.

use arcade_chain::params::ChainParams;
use secp256k1::ecdsa::Signature;
use secp256k1::{Message, Scalar, SecretKey, SECP256K1};

/// The secp256k1 group order minus 2 (Fermat's inverse), big-endian.
const N_MINUS_2: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xba, 0xae, 0xdc,
    0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x3f,
];
/// The group order, big-endian.
const N: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xba, 0xae, 0xdc,
    0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];
const WINDOW_G: u32 = 15;
const BAD_LOW: [u32; 2] = [1509, 2393];
const BAD_HIGH: [u32; 2] = [1787, 2787];

/// `digest` as a scalar mod n (libsecp256k1's `scalar_set_b32`: one subtraction of n when it is n or more); None for 0.
fn reduce(digest: &[u8; 32]) -> Option<SecretKey> {
    if let Ok(k) = SecretKey::from_slice(digest) {
        return Some(k);
    }
    if digest.iter().all(|b| *b == 0) {
        return None;
    }
    let mut out = [0u8; 32];
    let mut borrow = 0i16;
    for i in (0..32).rev() {
        let d = digest[i] as i16 - N[i] as i16 - borrow;
        borrow = (d < 0) as i16;
        out[i] = d.rem_euclid(256) as u8;
    }
    SecretKey::from_slice(&out).ok()
}

fn mul(a: &SecretKey, b: &SecretKey) -> SecretKey {
    a.mul_tweak(&Scalar::from(*b)).expect("a product of two non-zero scalars mod a prime is non-zero")
}

fn inverse(a: &SecretKey) -> SecretKey {
    let mut acc: Option<SecretKey> = None;
    for byte in N_MINUS_2 {
        for bit in (0..8).rev() {
            acc = acc.map(|x| mul(&x, &x));
            if (byte >> bit) & 1 == 1 {
                acc = Some(acc.map_or(*a, |x| mul(&x, a)));
            }
        }
    }
    acc.expect("n - 2 has bits set")
}

/// Whether the width-15 wNAF of the 128-bit `a` (libsecp256k1's `secp256k1_ecmult_wnaf`, length 129) uses a table
/// entry in `bad`.
fn wnaf_hits(a: u128, bad: &[u32]) -> bool {
    let bits = |at: u32, n: u32| if at >= 128 { 0 } else { ((a >> at) & ((1u128 << n) - 1)) as i32 };
    let (len, mut bit, mut carry) = (129u32, 0u32, 0i32);
    while bit < len {
        if bits(bit, 1) == carry {
            bit += 1;
            continue;
        }
        let now = WINDOW_G.min(len - bit);
        let mut word = bits(bit, now) + carry;
        carry = (word >> (WINDOW_G - 1)) & 1;
        word -= carry << WINDOW_G;
        if bad.contains(&((word.unsigned_abs() - 1) / 2)) {
            return true;
        }
        bit += now;
    }
    false
}

/// Whether a node with shibatoshi 1.0.3/1.0.4's tables accepts `sig` (a valid signature over `digest`).
pub fn old_tables_accept(digest: &[u8; 32], sig: &Signature) -> bool {
    let mut sig = *sig;
    sig.normalize_s();
    let s = SecretKey::from_slice(&sig.serialize_compact()[32..]).expect("s of a valid signature");
    let Some(z) = reduce(digest) else { return true };
    let u1 = mul(&z, &inverse(&s)).secret_bytes();
    let high = u128::from_be_bytes(u1[..16].try_into().expect("16 bytes"));
    let low = u128::from_be_bytes(u1[16..].try_into().expect("16 bytes"));
    !wnaf_hits(low, &BAD_LOW) && !wnaf_hits(high, &BAD_HIGH)
}

/// `key`'s ECDSA signature over `digest` for a coin of `p`: on Shibacoin one its old nodes accept too, elsewhere the
/// plain RFC6979 one.
pub fn sign_for(p: &ChainParams, key: &SecretKey, digest: &[u8; 32]) -> Signature {
    if p.key == "shic" {
        sign(key, digest)
    } else {
        SECP256K1.sign_ecdsa(&Message::from_digest(*digest), key)
    }
}

/// `key`'s ECDSA signature over `digest` that nodes with the old tables accept too (see the module).
pub fn sign(key: &SecretKey, digest: &[u8; 32]) -> Signature {
    let m = Message::from_digest(*digest);
    let first = SECP256K1.sign_ecdsa(&m, key);
    if old_tables_accept(digest, &first) {
        return first;
    }
    for i in 1u32.. {
        let mut extra = [0u8; 32];
        extra[..4].copy_from_slice(&i.to_le_bytes());
        let sig = SECP256K1.sign_ecdsa_with_noncedata(&m, key, &extra);
        if old_tables_accept(digest, &sig) {
            return sig;
        }
    }
    unreachable!("about 1 nonce in 250 is refused")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(digest: &str, der: &str) -> bool {
        let d: [u8; 32] = hex::decode(digest).unwrap().try_into().unwrap();
        old_tables_accept(&d, &Signature::from_der(&hex::decode(der).unwrap()).unwrap())
    }

    /// Checked against libsecp256k1 built from shibatoshi 1.0.3's source (the model agreed on 20,229 signatures,
    /// 85 of them refused); the last pair is the Shibacoin GIF piece that sat unmined until it was signed again.
    #[test]
    fn what_the_old_tables_refuse() {
        assert!(!case("cd7da9b358d0ec5be91b277a32975ecaa7a667d4c0e07bd64ed784e89b2c9635", "304402203b696e7bbbd4a71bc02fbc59462cba00fc03fdeb681d05e37289b82283ca46b5022040573482ef51b702e5ebbd71662349ed70b0899d8c70a510efdaaa5195b25452"));
        assert!(!case("9f7fe747280f0d865de861f8655d0fd7111fda8daef1fd34a28437edc65bf220", "3045022100d364de78933832b10059fb6e9891dcabe375106ee6c7cc9f3fdc6d0cb71d5f6f02207f5c56fe38d3026bd97268c622ad8c5623aed824a47c8a513b4f07b89026002d"));
        assert!(!case("bd6567107cd2300e3d67bee34569a432eb44eaa9764a31e5d72f908e2e4455d4", "3045022100fbc9edd3b80a25c5d0139d3ced8bcf3b5970e01b58e1a5fa67168701b3957d4302202d91ca29f111349a655c96ec49f60c9cdb52d2cd42c3cbfb916c69b9a8b94d48"));
        assert!(case("445d7d83c0079ad619d7ada76548aca5df6a50be3906dba5a754c35562ecda7f", "304402207ab4b699984ace7ba247a1f9a1f6c956835c79be2c0b4303a58f64c10b3cb7d702205af06e727f3080e1d909f1500f8376f1d5d5b4faa56bf5a8d488cc3916aeaa94"));
        assert!(case("f9944de8d71e0f604a500b325bb7c6ec05e4509f5f93b72b1e1e3b0ce3e1a684", "30450221009bdd1ce4b10316a04c6cb7f5c252917fa6966115a740c21fe5b9aa860aa3430202201c6e7b417e338453cf50992bbc902264897bc1fd52392f7aca88b33c795d46f7"));
        let gif = "82de878b42ff7b6e412268c732fb71516e0709162eaa41a8485a78eb34d39472";
        assert!(!case(gif, "3044022021252649b2b3424cfa871cb9dcaec08af605f923a419511656698410de9b660902204c4379e8fac7e3620f7d1136baac10897f10a165231ec1602a975f4a8a3cc267"));
        assert!(case(gif, "30450221009d0cf6e5a49bb1ee878e0d87f276f48c9d668f56c2cb6ef34298abbdbee57fd402205e6997eca15f46e97af187bc3434f29d77308df9aa842b5073c09c2a9991568d"));
    }

    #[test]
    fn a_refused_signature_is_made_again_and_the_rest_are_kept() {
        let digest = [0x5a; 32];
        let m = Message::from_digest(digest);
        let (mut kept, mut redone) = (0, 0);
        for k in 1u8..=255 {
            for j in 1u8..=8 {
                let key = SecretKey::from_slice(&[k, j, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30]).unwrap();
                let plain = SECP256K1.sign_ecdsa(&m, &key);
                let sig = sign(&key, &digest);
                assert!(SECP256K1.verify_ecdsa(&m, &sig, &key.public_key(SECP256K1)).is_ok());
                assert!(old_tables_accept(&digest, &sig));
                if sig == plain { kept += 1 } else { redone += 1 }
                assert_eq!(sig, sign(&key, &digest), "the same key and digest give the same signature");
            }
        }
        assert!(redone > 0 && kept > redone * 50, "{kept} kept, {redone} redone");
    }

    #[test]
    fn only_shibacoin_signs_again() {
        let shic = arcade_chain::params::by_key("shic").unwrap();
        let ltc = arcade_chain::params::by_key("ltc").unwrap();
        let digest = [0x5a; 32];
        let m = Message::from_digest(digest);
        let key = (1u8..=255)
            .flat_map(|k| (1u8..=8).map(move |j| [k, j, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30]))
            .map(|b| SecretKey::from_slice(&b).unwrap())
            .find(|k| !old_tables_accept(&digest, &SECP256K1.sign_ecdsa(&m, k)))
            .expect("about 1 in 250 is refused");
        let plain = SECP256K1.sign_ecdsa(&m, &key);
        assert_eq!(sign_for(ltc, &key, &digest), plain, "Litecoin keeps Core's signature");
        let s = sign_for(shic, &key, &digest);
        assert_ne!(s, plain);
        assert!(old_tables_accept(&digest, &s));
        let der = crate::legacy::sign_for(shic, &key, &digest, crate::legacy::ALL);
        assert_eq!(der[..der.len() - 1], s.serialize_der()[..]);
        assert!(crate::legacy::verify(&key.public_key(SECP256K1).serialize(), &der, &digest, crate::legacy::ALL));
    }

    #[test]
    fn digests_at_or_past_the_order_are_reduced() {
        assert!(reduce(&[0; 32]).is_none());
        assert_eq!(reduce(&N), None);
        let mut past = N;
        past[31] += 1;
        assert_eq!(reduce(&past).unwrap().secret_bytes(), { let mut one = [0u8; 32]; one[31] = 1; one });
    }
}
