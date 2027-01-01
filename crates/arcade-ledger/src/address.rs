//! Base58Check addresses and hash160.

use crate::script::{classify, ScriptKind};
use arcade_chain::params::ChainParams;

/// RIPEMD-160 of SHA-256 (arcade_chain::hash's, re-exported).
pub use arcade_chain::hash::hash160;

pub fn base58check(version: u8, payload: &[u8]) -> String {
    let mut v = vec![version];
    v.extend_from_slice(payload);
    base58check_payload(&v)
}

/// Base58Check of a whole payload whose version bytes are already in front (extended keys,
/// multi-byte versions).
pub fn base58check_payload(v: &[u8]) -> String {
    bs58::encode(v).with_check().into_string()
}

/// (version, payload) of a Base58Check string.
pub fn decode_base58check(s: &str) -> Option<(u8, Vec<u8>)> {
    let v = bs58::decode(s).with_check(None).into_vec().ok()?;
    let (ver, rest) = v.split_first()?;
    Some((*ver, rest.to_vec()))
}

/// The address an output pays, as the arcade names it: P2PKH and P2PK with the chain's
/// pubkeyhash version, P2SH with its scripthash version. None for everything else.
pub fn address_of(script: &[u8], p: &ChainParams) -> Option<String> {
    if let Some(prefix) = cashaddr_prefix(p) {
        return cash_address_of(prefix, script, false);
    }
    match classify(script) {
        ScriptKind::P2pkh(h) => Some(base58check(p.p2pkh_version, &h)),
        ScriptKind::P2pk(k) => Some(base58check(p.p2pkh_version, &hash160(&k))),
        ScriptKind::P2sh(h) => Some(base58check(p.p2sh_version, &h)),
        _ => None,
    }
}

/// Only P2PKH / P2SH count as a sender (tx.py determine_sender).
pub fn sender_address_of(script: &[u8], p: &ChainParams) -> Option<String> {
    if let Some(prefix) = cashaddr_prefix(p) {
        return cash_address_of(prefix, script, true);
    }
    match classify(script) {
        ScriptKind::P2pkh(h) => Some(base58check(p.p2pkh_version, &h)),
        ScriptKind::P2sh(h) => Some(base58check(p.p2sh_version, &h)),
        _ => None,
    }
}

/// scriptPubKey for a P2PKH address string.
pub fn p2pkh_script(h: &[u8; 20]) -> Vec<u8> {
    let mut s = vec![0x76, 0xa9, 0x14];
    s.extend_from_slice(h);
    s.extend_from_slice(&[0x88, 0xac]);
    s
}

/// scriptPubKey for a P2SH script hash.
pub fn p2sh_script(h: &[u8; 20]) -> Vec<u8> {
    let mut s = vec![0xa9, 0x14];
    s.extend_from_slice(h);
    s.push(0x87);
    s
}

/// The scripthash version a chain still reads from before it had its own (DigiByte and
/// Litecoin "3...", Litecoin testnet "2..."); None where there is none.
pub fn legacy_p2sh_version(p: &ChainParams) -> Option<u8> {
    match p.key {
        "dgb" | "ltc" => Some(5),
        "ltctest" => Some(196),
        _ => None,
    }
}

/// scriptPubKey for an address of chain `p`: P2PKH with its pubkeyhash version, P2SH with its
/// scripthash version (or its legacy one), and on chains with a bech32 prefix SegWit v0
/// (P2WPKH, P2WSH) and v1 (P2TR) addresses. None for another chain's address or a bad one.
/// For lookups (balances, history, explorer) and for paying to an address.
pub fn script_for_address(p: &ChainParams, a: &str) -> Option<Vec<u8>> {
    // Bitcoin Cash: CashAddr, or the Base58 form it had before (still taken by its wallets).
    if let Some(s) = cashaddr_prefix(p).and_then(|prefix| cash_script_for_address(prefix, a)) {
        return Some(s);
    }
    if let Some(hrp) = p.bech32_hrp {
        if a.len() > hrp.len() + 1 && a[..hrp.len() + 1].eq_ignore_ascii_case(&format!("{hrp}1")) {
            let (ver, prog) = bech32::decode_segwit(hrp, a)?;
            return Some(segwit_script(ver, &prog));
        }
    }
    let (v, h) = decode_base58check(a)?;
    let h: [u8; 20] = h.try_into().ok()?;
    if v == p.p2pkh_version {
        Some(p2pkh_script(&h))
    } else if v == p.p2sh_version || Some(v) == legacy_p2sh_version(p) {
        Some(p2sh_script(&h))
    } else {
        None
    }
}

/// scriptPubKey of a SegWit output: OP_n <program>.
pub fn segwit_script(version: u8, program: &[u8]) -> Vec<u8> {
    let mut s = vec![if version == 0 { 0 } else { 0x50 + version }, program.len() as u8];
    s.extend_from_slice(program);
    s
}

/// P2WPKH scriptPubKey of a key hash.
pub fn p2wpkh_script(h: &[u8; 20]) -> Vec<u8> {
    segwit_script(0, h)
}

/// (witness version, program) of a SegWit output script.
pub fn segwit_of(script: &[u8]) -> Option<(u8, &[u8])> {
    let (&op, rest) = script.split_first()?;
    let ver = match op {
        0 => 0,
        0x51..=0x60 => op - 0x50,
        _ => return None,
    };
    let (&n, prog) = rest.split_first()?;
    (n as usize == prog.len() && (2..=40).contains(&prog.len())).then_some((ver, prog))
}

/// The address a wallet shows for an output: address_of, and on chains with a bech32 prefix
/// SegWit outputs as bech32 (v0) or bech32m (v1+). (address_of itself stays as the indexes
/// use it.)
pub fn wallet_address_of(script: &[u8], p: &ChainParams) -> Option<String> {
    if let Some(a) = address_of(script, p) {
        return Some(a);
    }
    let hrp = p.bech32_hrp?;
    let (ver, prog) = segwit_of(script)?;
    Some(bech32::encode_segwit(hrp, ver, prog))
}

/// hash160 of a P2PKH address of chain `p`; None for P2SH, another chain's version byte or a
/// bad payload. For the wallet's own spend paths, which sign for P2PKH keys only.
pub fn p2pkh_hash_of(p: &ChainParams, a: &str) -> Option<[u8; 20]> {
    if let Some((kind, h)) = cashaddr_prefix(p).and_then(|prefix| cashaddr::decode(prefix, a)) {
        return matches!(kind, cashaddr::P2PKH | cashaddr::TOKEN_P2PKH).then(|| h.try_into().ok()).flatten();
    }
    let (v, h) = decode_base58check(a)?;
    if v != p.p2pkh_version {
        return None;
    }
    h.try_into().ok()
}

/// scriptPubKey for a P2PKH address of chain `p` (see p2pkh_hash_of).
pub fn p2pkh_script_for_address(p: &ChainParams, a: &str) -> Option<Vec<u8>> {
    p2pkh_hash_of(p, a).map(|h| p2pkh_script(&h))
}

/// BIP173 bech32 (SegWit v0 addresses).
pub mod bech32 {
    const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

    fn polymod(v: &[u8]) -> u32 {
        const G: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
        let mut chk = 1u32;
        for &x in v {
            let b = chk >> 25;
            chk = ((chk & 0x1ffffff) << 5) ^ x as u32;
            for (i, g) in G.iter().enumerate() {
                if (b >> i) & 1 == 1 {
                    chk ^= g;
                }
            }
        }
        chk
    }

    fn to5(data: &[u8]) -> Vec<u8> {
        let (mut acc, mut bits, mut out) = (0u32, 0u32, Vec::new());
        for &b in data {
            acc = (acc << 8) | b as u32;
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(((acc >> bits) & 31) as u8);
            }
        }
        if bits > 0 {
            out.push(((acc << (5 - bits)) & 31) as u8);
        }
        out
    }

    const BECH32M: u32 = 0x2bc830a3;

    fn hrp_expand(hrp: &str) -> Vec<u8> {
        let mut v: Vec<u8> = hrp.bytes().map(|c| c >> 5).collect();
        v.push(0);
        v.extend(hrp.bytes().map(|c| c & 31));
        v
    }

    /// A SegWit address of any version: bech32 for v0, bech32m (BIP350) for v1 and up.
    pub fn encode_segwit(hrp: &str, version: u8, program: &[u8]) -> String {
        let mut data = vec![version];
        data.extend(to5(program));
        let mut v = hrp_expand(hrp);
        v.extend(&data);
        v.extend([0u8; 6]);
        let m = polymod(&v) ^ if version == 0 { 1 } else { BECH32M };
        let mut s = format!("{hrp}1");
        for d in data.iter().copied().chain((0..6).map(|i| ((m >> (5 * (5 - i))) & 31) as u8)) {
            s.push(CHARSET[d as usize] as char);
        }
        s
    }

    /// (witness version, program) of a SegWit address with human-readable part `hrp`
    /// (BIP173/BIP350: one case, the right checksum for the version, valid program sizes).
    pub fn decode_segwit(hrp: &str, addr: &str) -> Option<(u8, Vec<u8>)> {
        if addr.len() > 90 || (addr.bytes().any(|c| c.is_ascii_lowercase()) && addr.bytes().any(|c| c.is_ascii_uppercase())) {
            return None;
        }
        let a = addr.to_ascii_lowercase();
        let pos = a.rfind('1')?;
        if &a[..pos] != hrp || a.len() < pos + 7 {
            return None;
        }
        let data: Vec<u8> = a[pos + 1..].bytes().map(|c| CHARSET.iter().position(|x| *x == c).map(|i| i as u8)).collect::<Option<_>>()?;
        let mut v = hrp_expand(hrp);
        v.extend(&data);
        let check = polymod(&v);
        let (&ver, rest) = data[..data.len() - 6].split_first()?;
        if ver > 16 || check != if ver == 0 { 1 } else { BECH32M } {
            return None;
        }
        let (mut acc, mut bits, mut prog) = (0u32, 0u32, Vec::new());
        for &d in rest {
            acc = (acc << 5) | d as u32;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                prog.push(((acc >> bits) & 0xff) as u8);
            }
        }
        if bits >= 5 || (acc & ((1 << bits) - 1)) != 0 {
            return None;
        }
        if !(2..=40).contains(&prog.len()) || (ver == 0 && prog.len() != 20 && prog.len() != 32) {
            return None;
        }
        Some((ver, prog))
    }

    pub fn segwit_v0(hrp: &str, program: &[u8]) -> String {
        let mut data = vec![0u8];
        data.extend(to5(program));
        let mut v: Vec<u8> = hrp.bytes().map(|c| c >> 5).collect();
        v.push(0);
        v.extend(hrp.bytes().map(|c| c & 31));
        v.extend(&data);
        v.extend([0u8; 6]);
        let m = polymod(&v) ^ 1;
        let mut s = format!("{hrp}1");
        for d in data.iter().copied().chain((0..6).map(|i| ((m >> (5 * (5 - i))) & 31) as u8)) {
            s.push(CHARSET[d as usize] as char);
        }
        s
    }

    #[cfg(test)]
    #[test]
    fn bip350_vectors() {
        // BIP173/BIP350 valid addresses and their programs.
        let (v, p) = decode_segwit("bc", "BC1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KV8F3T4").unwrap();
        assert_eq!((v, hex::encode(&p)), (0, "751e76e8199196d454941c45d1b3a323f1433bd6".to_string()));
        let tr = "bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqzk5jj0";
        let (v, p) = decode_segwit("bc", tr).unwrap();
        assert_eq!((v, hex::encode(&p)), (1, "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798".to_string()));
        assert_eq!(encode_segwit("bc", 1, &p), tr);
        // A v1 program with a bech32 (not bech32m) checksum, a mixed-case one, another hrp: refused.
        assert!(decode_segwit("bc", "bc1pw508d6qejxtdg4y5r3zarvary0c5xw7kw508d6qejxtdg4y5r3zarvary0c5xw7k7grplx").is_none());
        assert!(decode_segwit("bc", "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3T4").is_none());
        assert!(decode_segwit("tb", "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4").is_none());
    }

    #[cfg(test)]
    #[test]
    fn bip173_vector() {
        let h = hex::decode("751e76e8199196d454941c45d1b3a323f1433bd6").unwrap();
        assert_eq!(segwit_v0("bc", &h), "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4");
    }
}

/// CashAddr (Bitcoin Cash's addresses; Bitcoin Cash Node cashaddr.cpp, cashaddrenc.cpp): `prefix:payload`, the
/// payload base32 (bech32's alphabet) of a version byte and a hash, with a 40-bit BCH checksum over the prefix too.
/// The version byte is `type << 3 | size`: type 0 P2PKH, 1 P2SH, 2 and 3 the same for a wallet that takes tokens;
/// size 0 for 20-byte hashes, 3 for 32 (P2SH32).
pub mod cashaddr {
    const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

    pub const P2PKH: u8 = 0;
    pub const P2SH: u8 = 1;
    pub const TOKEN_P2PKH: u8 = 2;
    pub const TOKEN_P2SH: u8 = 3;

    fn polymod(v: &[u8]) -> u64 {
        let mut c: u64 = 1;
        for &d in v {
            let c0 = (c >> 35) as u8;
            c = ((c & 0x07_ffff_ffff) << 5) ^ d as u64;
            for (i, g) in [0x98_f2bc_8e61u64, 0x79_b76d_99e2, 0xf3_3e5f_b3c4, 0xae_2eab_e2a8, 0x1e_4f43_e470].iter().enumerate() {
                if c0 & (1 << i) != 0 {
                    c ^= g;
                }
            }
        }
        c ^ 1
    }

    fn expand(prefix: &str) -> Vec<u8> {
        let mut v: Vec<u8> = prefix.bytes().map(|b| b & 0x1f).collect();
        v.push(0);
        v
    }

    fn convert(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
        let (mut acc, mut bits, mut out) = (0u32, 0u32, Vec::new());
        let max = (1u32 << to) - 1;
        for &d in data {
            if (d as u32) >> from != 0 {
                return None;
            }
            acc = (acc << from) | d as u32;
            bits += from;
            while bits >= to {
                bits -= to;
                out.push(((acc >> bits) & max) as u8);
            }
        }
        if pad {
            if bits > 0 {
                out.push(((acc << (to - bits)) & max) as u8);
            }
        } else if bits >= from || ((acc << (to - bits)) & max) != 0 {
            return None;
        }
        Some(out)
    }

    fn size_code(len: usize) -> Option<u8> {
        Some(match len {
            20 => 0,
            24 => 1,
            28 => 2,
            32 => 3,
            40 => 4,
            48 => 5,
            56 => 6,
            64 => 7,
            _ => return None,
        })
    }

    /// The address of a hash of this type, under `prefix`.
    pub fn encode(prefix: &str, kind: u8, hash: &[u8]) -> Option<String> {
        let mut payload = vec![(kind << 3) | size_code(hash.len())?];
        payload.extend_from_slice(hash);
        let data = convert(&payload, 8, 5, true)?;
        let mut v = expand(prefix);
        v.extend_from_slice(&data);
        v.extend_from_slice(&[0; 8]);
        let m = polymod(&v);
        let mut s = format!("{prefix}:");
        for d in data.iter().copied().chain((0..8).map(|i| ((m >> (5 * (7 - i))) & 0x1f) as u8)) {
            s.push(CHARSET[d as usize] as char);
        }
        Some(s)
    }

    /// (type, hash) of an address under `prefix`; the prefix may be left off. One case only, as Bitcoin Cash Node.
    pub fn decode(prefix: &str, a: &str) -> Option<(u8, Vec<u8>)> {
        if a.bytes().any(|b| b.is_ascii_lowercase()) && a.bytes().any(|b| b.is_ascii_uppercase()) {
            return None;
        }
        let a = a.to_ascii_lowercase();
        let body = match a.split_once(':') {
            Some((p, b)) if p == prefix => b,
            Some(_) => return None,
            None => a.as_str(),
        };
        let data: Vec<u8> = body.bytes().map(|b| CHARSET.iter().position(|&c| c == b).map(|i| i as u8)).collect::<Option<_>>()?;
        if data.len() < 8 + 1 {
            return None;
        }
        let mut v = expand(prefix);
        v.extend_from_slice(&data);
        if polymod(&v) != 0 {
            return None;
        }
        let payload = convert(&data[..data.len() - 8], 5, 8, false)?;
        let (&ver, hash) = payload.split_first()?;
        if ver & 0x80 != 0 || size_code(hash.len())? != ver & 7 {
            return None;
        }
        Some((ver >> 3, hash.to_vec()))
    }
}

/// The CashAddr prefix of a Bitcoin Cash network; None for other chains.
pub fn cashaddr_prefix(p: &ChainParams) -> Option<&'static str> {
    match p.key {
        "bch" => Some("bitcoincash"),
        "bchtest" | "bchchip" => Some("bchtest"),
        _ => None,
    }
}

/// P2SH32's output script (Bitcoin Cash, May 2023): OP_HASH256 <32 bytes> OP_EQUAL.
pub fn p2sh32_script(h: &[u8; 32]) -> Vec<u8> {
    let mut s = vec![0xaa, 0x20];
    s.extend_from_slice(h);
    s.push(0x87);
    s
}

/// A Bitcoin Cash output's CashAddr: P2PKH (and P2PK, by its key's hash), P2SH and P2SH32; the token prefix of a
/// token coin read past (the address is its locking script's, of the plain type).
fn cash_address_of(prefix: &str, script: &[u8], sender: bool) -> Option<String> {
    let script = arcade_chain::cashtoken::locking(script);
    if script.len() == 35 && script[..2] == [0xaa, 0x20] && script[34] == 0x87 {
        return cashaddr::encode(prefix, cashaddr::P2SH, &script[2..34]);
    }
    match classify(script) {
        ScriptKind::P2pkh(h) => cashaddr::encode(prefix, cashaddr::P2PKH, &h),
        ScriptKind::P2pk(k) if !sender => cashaddr::encode(prefix, cashaddr::P2PKH, &hash160(&k)),
        ScriptKind::P2sh(h) => cashaddr::encode(prefix, cashaddr::P2SH, &h),
        _ => None,
    }
}

/// The output script a CashAddr pays (a token-aware address pays the same script; the tokens go in the prefix).
fn cash_script_for_address(prefix: &str, a: &str) -> Option<Vec<u8>> {
    let (kind, h) = cashaddr::decode(prefix, a)?;
    match (kind, h.len()) {
        (cashaddr::P2PKH | cashaddr::TOKEN_P2PKH, 20) => Some(p2pkh_script(&h.try_into().ok()?)),
        (cashaddr::P2SH | cashaddr::TOKEN_P2SH, 20) => Some(p2sh_script(&h.try_into().ok()?)),
        (cashaddr::P2SH | cashaddr::TOKEN_P2SH, 32) => Some(p2sh32_script(&h.try_into().ok()?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::params::{DIGIBYTE_MAIN, LITECOIN_MAIN};
    use sha2::{Digest, Sha256};

    #[test]
    fn hash160_vectors() {
        // hash160 of "" and of a compressed pubkey (secp256k1 generator), as Bitcoin Core gives them.
        assert_eq!(hex::encode(hash160(b"")), "b472a266d0bd89c13706a4132ccfb16f7c3b9fcb");
        let g = hex::decode("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798").unwrap();
        assert_eq!(hex::encode(hash160(&g)), "751e76e8199196d454941c45d1b3a323f1433bd6");
    }

    /// Conformance vectors from the existing arcade (tests/conformance/vectors.json):
    /// H160 = sha256(b"conformance hash160")[:20].
    #[test]
    fn conformance_addresses() {
        let h: [u8; 20] = Sha256::digest(b"conformance hash160")[..20].try_into().unwrap();
        assert_eq!(address_of(&p2pkh_script(&h), &DIGIBYTE_MAIN).unwrap(), "DRTVyZzxyvPNZdh8HhCaCipnXVegVJPaY1");
        assert_eq!(address_of(&p2pkh_script(&h), &LITECOIN_MAIN).unwrap(), "LfYMhXN9mAj9HSCgjFCJvyiwraHfLShFTN");
        let mut p2sh = vec![0xa9, 0x14];
        p2sh.extend_from_slice(&h);
        p2sh.push(0x87);
        assert_eq!(address_of(&p2sh, &DIGIBYTE_MAIN).unwrap(), "ShcQU9qUQsgHYwHz6YC6CrokJ99oyQCgQw");
        assert_eq!(address_of(&p2sh, &LITECOIN_MAIN).unwrap(), "MUDZfjxjBXetvJUrn5rwuEGX7aoYmW1q62");
        assert_eq!(decode_base58check("DRTVyZzxyvPNZdh8HhCaCipnXVegVJPaY1").unwrap(), (30, h.to_vec()));
    }

    #[test]
    fn address_to_script() {
        use arcade_chain::params::PEPECOIN_TEST;
        let h: [u8; 20] = Sha256::digest(b"conformance hash160")[..20].try_into().unwrap();
        let dgb_pkh = "DRTVyZzxyvPNZdh8HhCaCipnXVegVJPaY1";
        let dgb_sh = "ShcQU9qUQsgHYwHz6YC6CrokJ99oyQCgQw";
        let ltc_pkh = "LfYMhXN9mAj9HSCgjFCJvyiwraHfLShFTN";
        let p2sh = [&[0xa9u8, 0x14][..], &h, &[0x87]].concat();
        assert_eq!(p2sh_script(&h), p2sh);
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, dgb_pkh), Some(p2pkh_script(&h)));
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, dgb_sh), Some(p2sh));
        // Another chain's version byte is not an address of this chain.
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, ltc_pkh), None);
        assert_eq!(script_for_address(&LITECOIN_MAIN, dgb_pkh), None);
        assert_eq!(script_for_address(&PEPECOIN_TEST, dgb_pkh), None);
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, "not an address"), None);
        // Spend paths: P2PKH of this chain only.
        assert_eq!(p2pkh_script_for_address(&DIGIBYTE_MAIN, dgb_pkh), Some(p2pkh_script(&h)));
        assert_eq!(p2pkh_hash_of(&DIGIBYTE_MAIN, dgb_pkh), Some(h));
        assert_eq!(p2pkh_script_for_address(&DIGIBYTE_MAIN, dgb_sh), None);
        assert_eq!(p2pkh_script_for_address(&DIGIBYTE_MAIN, ltc_pkh), None);
        // SegWit on chains with a bech32 prefix: v0 key hash, v1 taproot, the legacy "3..." P2SH.
        let wpkh = bech32::segwit_v0("dgb", &h);
        assert!(wpkh.starts_with("dgb1q"));
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, &wpkh), Some(p2wpkh_script(&h)));
        assert_eq!(wallet_address_of(&p2wpkh_script(&h), &DIGIBYTE_MAIN).as_deref(), Some(wpkh.as_str()));
        let tr = bech32::encode_segwit("dgb", 1, &[9u8; 32]);
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, &tr), Some(segwit_script(1, &[9u8; 32])));
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, &base58check(5, &h)), Some(p2sh_script(&h)));
        assert_eq!(script_for_address(&LITECOIN_MAIN, &wpkh), None); // another chain's prefix
        assert_eq!(script_for_address(&PEPECOIN_TEST, &base58check(5, &h)), None);
        // 20-byte payloads only.
        let long = base58check(DIGIBYTE_MAIN.p2pkh_version, &[7u8; 21]);
        assert_eq!(script_for_address(&DIGIBYTE_MAIN, &long), None);
    }

    /// Bitcoin Cash Node's cashaddr_token_types.json: every type and size encodes to its address and back.
    #[test]
    fn bitcoin_cash_node_cashaddr_vectors() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../testdata/bchn/cashaddr_token_types.json")).unwrap();
        let v = v.as_array().unwrap();
        assert_eq!(v.len(), 67);
        for t in v {
            let a = t["cashaddr"].as_str().unwrap();
            let (prefix, _) = a.split_once(':').unwrap();
            let hash = hex::decode(t["payload"].as_str().unwrap()).unwrap();
            let kind = t["type"].as_u64().unwrap() as u8;
            assert_eq!(cashaddr::encode(prefix, kind, &hash).as_deref(), Some(a), "{t}");
            assert_eq!(cashaddr::decode(prefix, a), Some((kind, hash.clone())), "{t}");
            assert_eq!(cashaddr::decode(prefix, &a.to_ascii_uppercase()), Some((kind, hash)), "{t}");
        }
    }

    #[test]
    fn bitcoin_cash_addresses() {
        use arcade_chain::params::{BITCOIN_CASH_MAIN as M, BITCOIN_CASH_TEST as T};
        let h: [u8; 20] = hex::decode("76a04053bda0a88bda5177b86a15c3b29f559873").unwrap().try_into().unwrap();
        let s = p2pkh_script(&h);
        assert_eq!(address_of(&s, &M).as_deref(), Some("bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a"));
        assert_eq!(address_of(&p2sh_script(&h), &M).as_deref(), Some("bitcoincash:ppm2qsznhks23z7629mms6s4cwef74vcwvn0h829pq"));
        // Paid from the address, its prefix left off, or its Base58 form; a token-aware one pays the same script.
        for a in ["bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a", "qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a", "1BpEi6DfDAUFd7GtittLSdBeYJvcoaVggu", "bitcoincash:zpm2qsznhks23z7629mms6s4cwef74vcwvrqekrq9w"] {
            assert_eq!(script_for_address(&M, a), Some(s.clone()), "{a}");
        }
        // Not the testnet's, nor a broken one.
        assert_eq!(script_for_address(&T, "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a"), None);
        assert_eq!(script_for_address(&M, "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6b"), None);
        assert!(address_of(&s, &T).unwrap().starts_with("bchtest:q"));
        // A token coin's address is its locking script's.
        let t = arcade_chain::cashtoken::Token { category: [1; 32], bitfield: 0x10, commitment: vec![], amount: 5 };
        assert_eq!(address_of(&arcade_chain::cashtoken::wrap(&t, &s), &M), address_of(&s, &M));
        assert_eq!(p2pkh_hash_of(&M, "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a"), Some(h));
    }
}
