#![allow(dead_code)]

use arcade_chain::{Format, Tx};

pub fn data(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/bchn").join(name)
}

pub fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap_or_else(|e| panic!("hex {s}: {e}"))
}

pub fn parse_tx(raw: &[u8]) -> Tx {
    Tx::parse_with(raw, &Format::BITCOIN_CASH).expect("transaction parses")
}

pub fn varint(b: &[u8], at: &mut usize) -> u64 {
    let f = b[*at];
    *at += 1;
    let n = match f {
        0xfd => 2,
        0xfe => 4,
        0xff => 8,
        _ => return f as u64,
    };
    let mut v = 0u64;
    for i in 0..n {
        v |= (b[*at + i] as u64) << (8 * i);
    }
    *at += n;
    v
}

/// A serialized vector of outputs (value, script bytes).
pub fn parse_outputs(b: &[u8]) -> Vec<(u64, Vec<u8>)> {
    let mut at = 0;
    let n = varint(b, &mut at);
    let mut v = Vec::new();
    for _ in 0..n {
        let value = u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        at += 8;
        let l = varint(b, &mut at) as usize;
        v.push((value, b[at..at + l].to_vec()));
        at += l;
    }
    assert_eq!(at, b.len(), "outputs end");
    v
}

pub fn write_varint(o: &mut Vec<u8>, n: u64) {
    arcade_chain::encode::write_varint(o, n);
}

/// A one-input, one-output version-1 transaction.
pub fn simple_tx(prev_txid: [u8; 32], prev_vout: u32, script_sig: &[u8], value: u64, spk: &[u8]) -> Tx {
    let mut r = Vec::new();
    r.extend_from_slice(&1i32.to_le_bytes());
    r.push(1);
    r.extend_from_slice(&prev_txid);
    r.extend_from_slice(&prev_vout.to_le_bytes());
    write_varint(&mut r, script_sig.len() as u64);
    r.extend_from_slice(script_sig);
    r.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
    r.push(1);
    r.extend_from_slice(&value.to_le_bytes());
    write_varint(&mut r, spk.len() as u64);
    r.extend_from_slice(spk);
    r.extend_from_slice(&0u32.to_le_bytes());
    parse_tx(&r)
}
