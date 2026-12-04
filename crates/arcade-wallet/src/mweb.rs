//! Litecoin MWEB, view side (docs/MWEB.md "Wallet"): the MWEB keys of a recovery phrase, its
//! stealth addresses (`ltcmweb1…`, `tmweb1…` on the test chains), and rewinding an extension
//! block's output with the scan key to see whether it is ours and what it holds. Nothing here
//! spends: no spend secret leaves [`Keychain::from_seed`]; spending is [`crate::mwebtx`].
//!
//! The math is libmw's (Litecoin Core 0.21.5, `libmw/src/wallet/Keychain.cpp`,
//! `libmw/include/mw/crypto/Hasher.h`, `secp256k1-zkp` switch commitments), byte for byte:
//! - hashes are BLAKE3 of one ASCII tag byte then the data; a hash becomes a scalar as is,
//!   unless it is 0 or not below the curve order (then it is hashed again, `SecretKey::FromHash`);
//! - subaddress i: m_i = H('A', LE32(i) ‖ a), spend key B_i = B + m_i·G, scan key A_i = a·B_i;
//!   index 0 is change, 1 peg-in, receive addresses from 2;
//! - an address is classic bech32 (not bech32m) of version 0 and A_i ‖ B_i, with no 90 limit.
//!
//! Where the keys come from: Core keeps them at m/0'/100'/0' and /1' of a legacy wallet's HD
//! seed. A 12-word phrase is not such a seed; the wallets that derive MWEB keys from BIP39 words
//! (Cake Wallet, mwebd) use m/1000'/0' (scan) and m/1000'/1' (spend), and so does this, so the
//! same words show the same MWEB addresses and coins there. [`Keychain::from_core_seed`] is
//! Core's path, for its test vectors.

use crate::keys::{KeyError, XPriv, HARDENED};
use num_bigint::BigUint;
use secp256k1::{PublicKey, Scalar, SecretKey, SECP256K1};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Address prefixes (chainparams mweb_hrp): Litecoin mainnet; testnet and regtest share one.
pub const HRP_MAIN: &str = "ltcmweb";
pub const HRP_TEST: &str = "tmweb";
/// Subaddress indexes (libmw Coin.h).
pub const CHANGE_INDEX: u32 = 0;
pub const PEGIN_INDEX: u32 = 1;
pub const FIRST_RECEIVE: u32 = 2;
/// How many subaddresses a scan recognizes (Core's and Cake Wallet's keypool is 1000 past the
/// two reserved ones).
pub const LOOKAHEAD: u32 = 1002;

/// The value generator H (secp256k1-zkp generator_h).
pub(crate) const GEN_H: [u8; 33] = hex33("0250929b74c1a04954b78b4b6035e97a5e078a5a0f28ec96d547bfee9ace803ac0");
/// The switch-commitment generator J (libmw secp256k1-zkp.h, GENERATOR_J_COMPR).
pub(crate) const GEN_J: [u8; 33] = hex33("02b860f56795fc03f3c21685383d1b5a2f2954f49b7e398b8d2a0193933621155f");

const fn hex33(s: &str) -> [u8; 33] {
    let b = s.as_bytes();
    let mut o = [0u8; 33];
    let mut i = 0;
    while i < 33 {
        o[i] = (nib(b[2 * i]) << 4) | nib(b[2 * i + 1]);
        i += 1;
    }
    o
}

const fn nib(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("hex"),
    }
}

/// libmw Hasher(tag): BLAKE3 of the tag byte then each part.
pub(crate) fn hash(tag: u8, parts: &[&[u8]]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[tag]);
    for p in parts {
        h.update(p);
    }
    *h.finalize().as_bytes()
}

/// libmw SecretKey::FromHash: the hash itself when it is a valid scalar, else re-hashed with a counter.
pub(crate) fn from_hash(h: [u8; 32]) -> SecretKey {
    if let Ok(k) = SecretKey::from_slice(&h) {
        return k;
    }
    for counter in 0u32.. {
        let mut x = blake3::Hasher::new();
        x.update(b"MWEB hash-to-scalar");
        x.update(&h);
        x.update(&counter.to_le_bytes());
        if let Ok(k) = SecretKey::from_slice(x.finalize().as_bytes()) {
            return k;
        }
    }
    unreachable!()
}

fn order() -> BigUint {
    BigUint::parse_bytes(b"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141", 16).unwrap()
}

fn field_prime() -> BigUint {
    BigUint::parse_bytes(b"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F", 16).unwrap()
}

/// k⁻¹ mod n (Fermat), as libmw's PublicKey::Div does before its multiply.
fn invert(k: &SecretKey) -> SecretKey {
    let n = order();
    let x = BigUint::from_bytes_be(&k.secret_bytes()).modpow(&(&n - 2u32), &n);
    let b = x.to_bytes_be();
    let mut o = [0u8; 32];
    o[32 - b.len()..].copy_from_slice(&b);
    SecretKey::from_slice(&o).expect("the inverse of a valid scalar is valid")
}

pub(crate) fn mul(p: &PublicKey, k: &SecretKey) -> Option<PublicKey> {
    p.mul_tweak(SECP256K1, &Scalar::from(*k)).ok()
}

fn value_scalar(v: u64) -> Option<Scalar> {
    let mut b = [0u8; 32];
    b[24..].copy_from_slice(&v.to_be_bytes());
    (v != 0).then(|| Scalar::from_be_bytes(b).unwrap())
}

/// x·G + v·H, serialized as a Pedersen commitment: 0x08 when y is a quadratic residue, else
/// 0x09, then x (secp256k1-zkp commitment serialize; not SEC1's parity byte).
pub(crate) fn commit(x: &SecretKey, v: u64) -> Option<[u8; 33]> {
    let xg = PublicKey::from_secret_key(SECP256K1, x);
    let p = match value_scalar(v) {
        None => xg,
        Some(s) => xg.combine(&PublicKey::from_slice(&GEN_H).unwrap().mul_tweak(SECP256K1, &s).ok()?).ok()?,
    };
    let u = p.serialize_uncompressed();
    let pr = field_prime();
    let y = BigUint::from_bytes_be(&u[33..65]);
    let quad = y.modpow(&((&pr - 1u32) >> 1), &pr) == BigUint::from(1u32);
    let mut o = [0u8; 33];
    o[0] = if quad { 0x08 } else { 0x09 };
    o[1..].copy_from_slice(&u[1..33]);
    Some(o)
}

/// libmw Commitment::Switch(blind, v): the commitment to v under the switch blind
/// x' = x + SHA-256(commit(x, v) ‖ x·J).
pub fn switch_commit(blind: &SecretKey, v: u64) -> Option<[u8; 33]> {
    commit(&blind_switch(blind, v)?, v)
}

/// libmw Pedersen::BlindSwitch: the switch blind x' = x + SHA-256(commit(x, v) ‖ x·J).
pub fn blind_switch(blind: &SecretKey, v: u64) -> Option<SecretKey> {
    let c0 = commit(blind, v)?;
    let xj = mul(&PublicKey::from_slice(&GEN_J).unwrap(), blind)?.serialize();
    let mut h = Sha256::new();
    h.update(c0);
    h.update(xj);
    let tweak = Scalar::from_be_bytes(h.finalize().into()).ok()?;
    blind.add_tweak(&tweak).ok()
}

/// The view side of an MWEB wallet: the scan secret and the spend public key. It finds the
/// wallet's outputs and reads their values; it cannot spend them.
#[derive(Clone)]
pub struct Keychain {
    scan: SecretKey,
    spend: PublicKey,
}

/// One of the wallet's outputs, as a rewind reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owned {
    /// The subaddress it was sent to.
    pub index: u32,
    pub value: u64,
    pub output_id: [u8; 32],
    /// The shared secret t the sender made the output with: its blind is H('B', t), and with the
    /// spend secret its key is (b + m_i)·H('O', t) ([`crate::mwebtx`]).
    pub shared: [u8; 32],
}

impl Keychain {
    /// The MWEB keys of a BIP39 seed: scan m/1000'/0', spend m/1000'/1' (Cake Wallet's layout).
    pub fn from_seed(seed: &[u8]) -> Result<Keychain, KeyError> {
        let m = XPriv::master(seed)?.derive(&[1000 | HARDENED])?;
        Ok(Keychain { scan: m.child(HARDENED)?.key, spend: m.child(1 | HARDENED)?.public() })
    }

    /// Litecoin Core's keys of a legacy wallet's HD seed: m/0'/100'/0' and /1'.
    pub fn from_core_seed(seed: &[u8]) -> Result<Keychain, KeyError> {
        let m = XPriv::master(seed)?.derive(&[HARDENED, 100 | HARDENED])?;
        Ok(Keychain { scan: m.child(HARDENED)?.key, spend: m.child(1 | HARDENED)?.public() })
    }

    /// From a scan secret and spend pubkey given elsewhere (a view-only import).
    pub fn view_only(scan: SecretKey, spend: PublicKey) -> Keychain {
        Keychain { scan, spend }
    }

    pub fn scan_secret(&self) -> &SecretKey {
        &self.scan
    }

    pub fn spend_pubkey(&self) -> PublicKey {
        self.spend
    }

    /// Subaddress i's spend pubkey B_i = B + m_i·G (None only if it is the point at infinity).
    pub fn spend_key(&self, i: u32) -> Option<PublicKey> {
        let m = from_hash(hash(b'A', &[&i.to_le_bytes(), &self.scan.secret_bytes()]));
        self.spend.combine(&PublicKey::from_secret_key(SECP256K1, &m)).ok()
    }

    /// Subaddress i: (A_i, B_i).
    pub fn subaddress(&self, i: u32) -> Option<(PublicKey, PublicKey)> {
        let b = self.spend_key(i)?;
        Some((mul(&b, &self.scan)?, b))
    }

    /// Subaddress i as an address string (`hrp` from [`hrp_for`]).
    pub fn address(&self, hrp: &str, i: u32) -> Option<String> {
        let (a, b) = self.subaddress(i)?;
        Some(encode(hrp, &a, &b))
    }

    /// The spend pubkeys of subaddresses 0..n, to look a rewound B_i up by (Core keys its
    /// lookup by Hash160(B_i); the 33 bytes are the same key).
    pub fn lookahead(&self, n: u32) -> HashMap<[u8; 33], u32> {
        (0..n).filter_map(|i| Some((self.spend_key(i)?.serialize(), i))).collect()
    }

    /// libmw Keychain::RewindOutput: Some when the output was sent to one of `table`'s
    /// subaddresses and its value, commitment and key exchange key all agree, else None.
    pub fn rewind(&self, out: &arcade_chain::mweb::Output, table: &HashMap<[u8; 33], u32>) -> Option<Owned> {
        let st = out.stealth.as_ref()?;
        let ko = PublicKey::from_slice(&out.receiver_pubkey).ok()?;
        let ke = PublicKey::from_slice(&st.key_exchange).ok()?;
        let shared = mul(&ke, &self.scan)?.serialize();
        if Some(hash(b'T', &[&shared])[0]) != out.view_tag {
            return None;
        }
        let t = from_hash(hash(b'D', &[&shared])).secret_bytes();
        let ko_scalar = from_hash(hash(b'O', &[&t]));
        let b_i = mul(&ko, &invert(&ko_scalar))?;
        let b_ser = b_i.serialize();
        let index = *table.get(&b_ser)?;
        let a_i = mul(&b_i, &self.scan)?.serialize();
        let blind = from_hash(hash(b'B', &[&t]));
        let vmask = hash(b'Y', &[&t]);
        let nmask = hash(b'X', &[&t]);
        let mut v = st.masked_value;
        for (x, m) in v.iter_mut().zip(vmask) {
            *x ^= m;
        }
        let value = u64::from_le_bytes(v);
        let mut nonce = st.masked_nonce;
        for (x, m) in nonce.iter_mut().zip(nmask) {
            *x ^= m;
        }
        if switch_commit(&blind, value)? != out.commitment {
            return None;
        }
        let s = from_hash(hash(b'S', &[&a_i, &b_ser, &value.to_le_bytes(), &nonce]));
        if mul(&b_i, &s)? != ke {
            return None;
        }
        Some(Owned { index, value, output_id: out.id, shared: t })
    }
}

/// The address prefix of a Litecoin chain key ("ltc" mainnet; the test chains share tmweb).
pub fn hrp_for(chain_key: &str) -> Option<&'static str> {
    match chain_key {
        "ltc" => Some(HRP_MAIN),
        "ltctest" | "ltcregtest" => Some(HRP_TEST),
        _ => None,
    }
}

const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn polymod(v: &[u8]) -> u32 {
    const GEN: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    let mut c = 1u32;
    for &x in v {
        let b = c >> 25;
        c = ((c & 0x1ff_ffff) << 5) ^ x as u32;
        for (i, g) in GEN.iter().enumerate() {
            if (b >> i) & 1 == 1 {
                c ^= g;
            }
        }
    }
    c
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut v: Vec<u8> = hrp.bytes().map(|c| c >> 5).collect();
    v.push(0);
    v.extend(hrp.bytes().map(|c| c & 31));
    v
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
    let (mut acc, mut bits, mut out) = (0u32, 0u32, Vec::new());
    let maxv = (1 << to) - 1;
    for &d in data {
        if (d as u32) >> from != 0 {
            return None;
        }
        acc = (acc << from) | d as u32;
        bits += from;
        while bits >= to {
            bits -= to;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }
    if pad {
        if bits > 0 {
            out.push(((acc << (to - bits)) & maxv) as u8);
        }
    } else if bits >= from || ((acc << (to - bits)) & maxv) != 0 {
        return None;
    }
    Some(out)
}

/// A stealth address: bech32 (constant 1) of version 0 then A ‖ B in 5-bit groups (key_io.cpp).
pub fn encode(hrp: &str, scan: &PublicKey, spend: &PublicKey) -> String {
    let mut bytes = scan.serialize().to_vec();
    bytes.extend(spend.serialize());
    let mut data = vec![0u8];
    data.extend(convert_bits(&bytes, 8, 5, true).unwrap());
    let mut v = hrp_expand(hrp);
    v.extend(&data);
    v.extend([0u8; 6]);
    let m = polymod(&v) ^ 1;
    let mut s = format!("{hrp}1");
    for d in data.iter().copied().chain((0..6).map(|i| ((m >> (5 * (5 - i))) & 31) as u8)) {
        s.push(CHARSET[d as usize] as char);
    }
    s
}

/// Reads a stealth address of prefix `hrp`: (A, B). Stricter than Core's decoder, which skips
/// the version symbol and the point checks: this wants version 0 and two valid keys.
pub fn decode(hrp: &str, s: &str) -> Option<(PublicKey, PublicKey)> {
    if s.bytes().any(|c| c.is_ascii_uppercase()) && s.bytes().any(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let s = s.to_ascii_lowercase();
    let (h, rest) = s.rsplit_once('1')?;
    if h != hrp || rest.len() < 7 {
        return None;
    }
    let data: Vec<u8> = rest.bytes().map(|c| CHARSET.iter().position(|&x| x == c).map(|p| p as u8)).collect::<Option<_>>()?;
    let mut v = hrp_expand(h);
    v.extend(&data);
    if polymod(&v) != 1 || data[0] != 0 {
        return None;
    }
    let bytes = convert_bits(&data[1..data.len() - 6], 5, 8, false)?;
    if bytes.len() != 66 {
        return None;
    }
    Some((PublicKey::from_slice(&bytes[..33]).ok()?, PublicKey::from_slice(&bytes[33..]).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::mweb::{Output, Stealth};

    fn hx(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    /// Core's StealthAddresses test (wallet/test/scriptpubkeyman_tests.cpp): the HD seed of the
    /// WIF 6usgJoGKXW12i7Ruxy8Z1C5hrRMVGfLmi9NU9uDQJMPXDJ6tQAH.
    fn core() -> Keychain {
        Keychain::from_core_seed(&hx("63227045132b2c5c3c992f427b646fd7fb2532fb1a4d6f5758bcfdbd3fea3ca3")).unwrap()
    }

    #[test]
    fn core_keychain_vectors() {
        let k = core();
        assert_eq!(hex::encode(k.scan.secret_bytes()), "918271168655385e387907612ee09d755be50c4685528f9f53eabae380ecba97");
        let m = XPriv::master(&hx("63227045132b2c5c3c992f427b646fd7fb2532fb1a4d6f5758bcfdbd3fea3ca3")).unwrap();
        let b = m.derive(&[HARDENED, 100 | HARDENED, 1 | HARDENED]).unwrap().key;
        assert_eq!(hex::encode(b.secret_bytes()), "2396e5c33b07dfa2d9e70da1dcbdad0ad2399e5672ff2d4afbe3b20bccf3ba1b");
        assert_eq!(k.address(HRP_MAIN, 0).unwrap(), "ltcmweb1qq20e2arnhvxw97katjkmsd35agw3capxjkrkh7dk8d30rczm8ypxuq329nwh2twmchhqn3jqh7ua4ps539f6aazh79jy76urqht4qa59ts3at6gf");
        assert_eq!(k.address(HRP_MAIN, 1).unwrap(), "ltcmweb1qqg5hddkl4uhspjwg9tkmatxa4s6gswdaq9swl8vsg5xxznmye7phcqatzc62mzkg788tsrfcuegxe9q3agf5cplw7ztqdusqf7x3n2tl55x4gvyt");
        let recv = k.address(HRP_MAIN, 2).unwrap();
        assert_eq!(recv, "ltcmweb1qq0yq03ewm830ugmkkvrvjmyyeslcpwk8ayd7k27qx63sryy6kx3ksqm3k6jd24ld3r5dp5lzx7rm7uyxfujf8sn7v4nlxeqwrcq6k6xxwqdc6tl3");
        assert_eq!(recv.len(), 121);
        let test = k.address(HRP_TEST, 2).unwrap();
        assert_eq!(test, "tmweb1qq0yq03ewm830ugmkkvrvjmyyeslcpwk8ayd7k27qx63sryy6kx3ksqm3k6jd24ld3r5dp5lzx7rm7uyxfujf8sn7v4nlxeqwrcq6k6xxwqv3murx");
        // B_2 = (b + m_2)·G, the spend secret's own derivation.
        assert_eq!(hex::encode(k.spend_key(2).unwrap().serialize()), "0371b6a4d557ed88e8d0d3e23787bf70864f2493c27e6567f3640e1e01ab68c670");
        let (a, bb) = decode(HRP_MAIN, &recv).unwrap();
        assert_eq!((a, bb), k.subaddress(2).unwrap());
        assert!(decode(HRP_TEST, &recv).is_none(), "another chain's prefix");
        let mut bad = recv.clone().into_bytes();
        bad[40] = if bad[40] == b'q' { b'p' } else { b'q' };
        assert!(decode(HRP_MAIN, std::str::from_utf8(&bad).unwrap()).is_none(), "checksum");
    }

    /// The sender's side (libmw Output::Create), to make outputs for the rewind tests.
    fn send(to: (PublicKey, PublicKey), value: u64, sender: [u8; 32]) -> Output {
        let (a, b) = to;
        let n: [u8; 16] = hash(b'N', &[&sender])[..16].try_into().unwrap();
        let s = from_hash(hash(b'S', &[&a.serialize(), &b.serialize(), &value.to_le_bytes(), &n]));
        let sa = mul(&a, &s).unwrap().serialize();
        let t = from_hash(hash(b'D', &[&sa])).secret_bytes();
        let ko = mul(&b, &from_hash(hash(b'O', &[&t]))).unwrap();
        let ke = mul(&b, &s).unwrap();
        let vm = hash(b'Y', &[&t]);
        let nm = hash(b'X', &[&t]);
        let mut mv = value.to_le_bytes();
        mv.iter_mut().zip(vm).for_each(|(x, m)| *x ^= m);
        let mut mn = n;
        mn.iter_mut().zip(nm).for_each(|(x, m)| *x ^= m);
        Output {
            commitment: switch_commit(&from_hash(hash(b'B', &[&t])), value).unwrap(),
            receiver_pubkey: ko.serialize(),
            features: 1,
            view_tag: Some(hash(b'T', &[&sa])[0]),
            id: [9; 32],
            stealth: Some(Stealth { key_exchange: ke.serialize(), masked_value: mv, masked_nonce: mn }),
        }
    }

    #[test]
    fn rewinds_its_own_outputs_only() {
        let k = core();
        let table = k.lookahead(LOOKAHEAD);
        assert_eq!(table.len(), LOOKAHEAD as usize);
        let out = send(k.subaddress(2).unwrap(), 123_456_789, [1; 32]);
        // The regression vector the spec's reference code computed for this send.
        assert_eq!(hex::encode(out.commitment), "08ca6dd586ba3f156a9b3b597c2abc6395bb4c6ff6a4d00247af19845fda1df364");
        assert_eq!(hex::encode(out.receiver_pubkey), "024a882b48e994b332154ca8b71a6fd547f6df37085491298a040461623d06deb0");
        assert_eq!(out.view_tag, Some(0xaf));
        assert_eq!(k.rewind(&out, &table).map(|o| (o.index, o.value, o.output_id)), Some((2, 123_456_789, [9; 32])));
        // To index 700, and a zero value.
        let o2 = send(k.subaddress(700).unwrap(), 0, [2; 32]);
        assert_eq!(k.rewind(&o2, &table).map(|o| (o.index, o.value)), Some((700, 0)));
        // Another wallet's output, or ours past the lookahead: not ours.
        let other = Keychain::from_seed(&[5; 64]).unwrap();
        assert_eq!(k.rewind(&send(other.subaddress(2).unwrap(), 5, [3; 32]), &table), None);
        assert_eq!(k.rewind(&send(k.subaddress(LOOKAHEAD + 5).unwrap(), 5, [3; 32]), &table), None);
        // A wrong value claim: the commitment no longer matches.
        let mut lie = out.clone();
        lie.stealth.as_mut().unwrap().masked_value[0] ^= 1;
        assert_eq!(k.rewind(&lie, &table), None);
        // A bad key exchange point, no standard fields, a wrong view tag: refused, no panic.
        let mut bad = out.clone();
        bad.stealth.as_mut().unwrap().key_exchange = [0x02; 33];
        assert_eq!(k.rewind(&bad, &table), None);
        let mut plain = out.clone();
        plain.stealth = None;
        assert_eq!(k.rewind(&plain, &table), None);
        let mut tag = out;
        tag.view_tag = tag.view_tag.map(|t| t ^ 1);
        assert_eq!(k.rewind(&tag, &table), None);
    }

    #[test]
    fn phrase_keys_follow_the_bip39_layout() {
        let seed = crate::keys::seed_from_phrase("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap();
        let k = Keychain::from_seed(&seed[..]).unwrap();
        let m = XPriv::master(&seed[..]).unwrap();
        assert_eq!(k.scan, m.derive(&[1000 | HARDENED, HARDENED]).unwrap().key);
        assert_eq!(k.spend, m.derive(&[1000 | HARDENED, 1 | HARDENED]).unwrap().public());
        let a = k.address(HRP_TEST, FIRST_RECEIVE).unwrap();
        assert!(a.starts_with("tmweb1q") && a.len() == 119, "{a}");
        // A view-only keychain made of the same two keys gives the same addresses.
        assert_eq!(Keychain::view_only(k.scan, k.spend).address(HRP_TEST, FIRST_RECEIVE).unwrap(), a);
    }
}
