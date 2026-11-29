//! crate::mwebpass on a made-up chain whose blocks carry made-up extension blocks (as Litecoin
//! Core 0.21 lays them out), each header carrying the roots its body makes: the pass checks them
//! all, follows a reorg with its undo rows, stops at a damaged body, and starts again when the
//! chain is taken back further than its undo rows reach.

use crate::db::ChainDb;
use crate::mwebpass::*;
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::mweb::{MwebBlock, MwebState};
use arcade_chain::params::{ChainParams, PEPECOIN_TEST};
use arcade_chain::{Block, Hash256, Header, Tx};
use std::time::Duration;

fn coinbase(tag: u32) -> Tx {
    let mut o = Vec::new();
    o.extend_from_slice(&1i32.to_le_bytes());
    write_varint(&mut o, 1);
    o.extend_from_slice(&[0; 32]);
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, 4);
    o.extend_from_slice(&tag.to_le_bytes());
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, 1);
    o.extend_from_slice(&50u64.to_le_bytes());
    write_varint(&mut o, 1);
    o.push(0x51);
    o.extend_from_slice(&0u32.to_le_bytes());
    Tx::parse(&o).unwrap()
}

fn block(prev: Hash256, tag: u32, extra: Vec<u8>) -> Block {
    let txs = vec![coinbase(tag)];
    let header = Header { version: 1, prev, merkle_root: merkle_root(&[txs[0].txid]), time: 1 + tag, bits: 0x207fffff, nonce: 0 };
    let mut raw = header.encode().to_vec();
    write_varint(&mut raw, 1);
    raw.extend_from_slice(&txs[0].raw);
    let mut b = Block::parse(&raw).unwrap();
    b.extra = extra;
    b
}

fn core_varint(mut n: u64, out: &mut Vec<u8>) {
    let mut tmp = Vec::new();
    loop {
        tmp.push((n & 0x7f) as u8 | if tmp.is_empty() { 0 } else { 0x80 });
        if n <= 0x7f {
            break;
        }
        n = (n >> 7) - 1;
    }
    out.extend(tmp.iter().rev());
}

/// An extension block's bytes: outputs, inputs (by output tag) and kernels tagged n, with the
/// header roots given (or zero).
fn body(height: u32, roots: Option<([u8; 32], u64, [u8; 32], [u8; 32])>, outs: &[u8], ins: &[u8], ks: &[u8]) -> Vec<u8> {
    let (kr, size, or, lr) = roots.unwrap_or(([0; 32], 0, [0; 32], [0; 32]));
    let mut v = vec![1u8];
    core_varint(height as u64, &mut v);
    v.extend_from_slice(&or);
    v.extend_from_slice(&kr);
    v.extend_from_slice(&lr);
    v.extend_from_slice(&[0; 64]); // kernel and stealth offsets
    core_varint(size, &mut v);
    core_varint(ks.len() as u64, &mut v);
    write_varint(&mut v, ins.len() as u64);
    for &n in ins {
        v.push(0);
        v.extend_from_slice(&output_id(n));
        v.extend_from_slice(&[n; 33 + 33 + 64]); // commitment, output pubkey, signature
    }
    write_varint(&mut v, outs.len() as u64);
    for &n in outs {
        v.extend_from_slice(&output_bytes(n));
    }
    write_varint(&mut v, ks.len() as u64);
    for &n in ks {
        v.push(0);
        v.extend_from_slice(&[n; 33 + 64]); // excess, signature
    }
    v
}

fn output_bytes(n: u8) -> Vec<u8> {
    let mut o = vec![n; 33 * 3]; // commitment, sender and receiver keys
    o.push(0); // message: no fields
    o.extend_from_slice(&[n; 675 + 64]); // range proof, signature
    o
}

/// An output's id, as the parser works it out.
fn output_id(n: u8) -> [u8; 32] {
    let mut v = vec![1u8];
    core_varint(0, &mut v);
    v.extend_from_slice(&[0; 32 * 5]);
    v.extend_from_slice(&[0, 0, 0, 1]);
    v.extend_from_slice(&output_bytes(n));
    v.push(0);
    MwebBlock::parse_extra(&v).unwrap().unwrap().outputs[0].id
}

/// The block's extension bytes with the roots it makes on `st`, and `st` moved on.
fn next(st: &mut MwebState, height: u32, outs: &[u8], ins: &[u8], ks: &[u8]) -> Vec<u8> {
    let draft = MwebBlock::parse_extra(&body(height, None, outs, ins, ks)).unwrap().unwrap();
    let roots = st.roots_after(&draft);
    let v = body(height, Some(roots), outs, ins, ks);
    st.apply(&MwebBlock::parse_extra(&v).unwrap().unwrap()).unwrap();
    v
}

fn params_for(g: &Block) -> &'static ChainParams {
    let mut p = PEPECOIN_TEST.clone();
    p.value_rules = None;
    p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    Box::leak(Box::new(p))
}

fn step(db: &ChainDb, p: &ChainParams) -> MwebStatus {
    db.mweb_step(p, 1000, Duration::from_secs(10)).unwrap()
}

#[test]
fn every_mweb_block_is_checked_through_reorgs_and_damage() {
    TEST_FIRST.with(|t| t.set(Some(2)));
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let g = block(Hash256::ZERO, 0, vec![]);
    let p = params_for(&g);
    db.connect_blocks(p, &[g.clone()]).unwrap();
    let c = p.chain_no;
    // Block 1 has no MWEB; MWEB begins at 2.
    let mut st = MwebState::default();
    let b1 = block(g.hash(), 1, vec![]);
    let b2 = block(b1.hash(), 2, next(&mut st, 2, &[1, 2, 3], &[], &[10]));
    let after2 = st.clone();
    let b3 = block(b2.hash(), 3, next(&mut st, 3, &[4], &[2], &[11]));
    let b4 = block(b3.hash(), 4, next(&mut st, 4, &[5, 6], &[1, 4], &[12, 13]));
    db.connect_blocks(p, &[b1.clone(), b2.clone(), b3.clone(), b4.clone()]).unwrap();
    let s = step(&db, p);
    assert!(s.mweb && s.done() && s.bad.is_none(), "{s:?}");
    assert_eq!((s.at, s.outputs), (Some(4), 6));

    // A reorg from block 3: the pass takes 3 and 4 back off and follows the new branch.
    db.disconnect_tip(c).unwrap();
    db.disconnect_tip(c).unwrap();
    let mut st2 = after2.clone();
    let c3 = block(b2.hash(), 30, next(&mut st2, 3, &[7], &[3], &[20]));
    let c4 = block(c3.hash(), 40, next(&mut st2, 4, &[8], &[], &[21]));
    let c5 = block(c4.hash(), 50, next(&mut st2, 5, &[], &[7, 8], &[22]));
    db.connect_blocks(p, &[c3.clone(), c4.clone(), c5.clone()]).unwrap();
    let s = step(&db, p);
    assert!(s.done() && s.bad.is_none(), "{s:?}");
    assert_eq!((s.at, s.outputs), (Some(5), 5));

    // A damaged body (an output swapped, so the output root doesn't match): the pass stops under it.
    let mut st3 = st2.clone();
    let good6 = next(&mut st3, 6, &[9], &[1], &[23]);
    let mut bad6 = good6.clone();
    // A byte of the output's range proof: the kernel (98 bytes) and its count are last, the
    // output (839 bytes) before them, its range proof 100 bytes in.
    let at = bad6.len() - 98 - 1 - 839 + 100 + 5;
    bad6[at] ^= 1;
    let d6 = block(c5.hash(), 60, bad6);
    db.connect_blocks(p, &[d6]).unwrap();
    let s = step(&db, p);
    assert_eq!(s.at, Some(5));
    assert!(!s.done());
    assert!(s.bad.as_ref().is_some_and(|(h, why)| *h == 6 && why.contains("output root")), "{s:?}");
    assert!(s.why.unwrap().contains("block 6"));
    // Its good copy: on.
    db.disconnect_tip(c).unwrap();
    let e6 = block(c5.hash(), 61, good6);
    db.connect_blocks(p, &[e6.clone()]).unwrap();
    let s = step(&db, p);
    assert!(s.done() && s.bad.is_none(), "{s:?}");
    assert_eq!((s.at, s.outputs), (Some(6), 6));

    // The state a fresh pass makes is the one the reorgs left.
    let rows = |db: &ChainDb| {
        db.store(c)
            .read(|r| Ok([crate::schema::MWEB_UTXO, crate::schema::MWEB_LEAF].map(|t| r.scan_prefix(t, &crate::schema::k_chain(c)).unwrap())))
            .unwrap()
    };
    let kept = rows(&db);
    db.mweb_reset(c).unwrap();
    let s = step(&db, p);
    assert_eq!((s.at, s.outputs), (Some(6), 6));
    assert_eq!(rows(&db), kept);
    TEST_FIRST.with(|t| t.set(None));
}
