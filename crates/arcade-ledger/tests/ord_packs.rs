//! Packs (arcade_ledger::ordpack): a coin carrying thousands of inscriptions moves as one row. On a made-up
//! Doginals-dialect chain the packed index must tell everything the per-inscription index tells (every inscription's
//! place, its record with burned and reinscription marks, the token balances and notes, names, maps, what each coin
//! carries), while its journals hold a fraction of the bytes; and its bulk build must equal its walk.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, OutPoint, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::ord::{self, OrdIndexer};
use arcade_ledger::ordpack;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

const RIDERS: &[&str] = &["names", "maps", "tokens"];
/// Inscriptions gathered on one coin.
const N: u64 = 2_600;
/// The value of each inscription's coin.
const V: u64 = 9_000;

fn push(v: &[u8]) -> Vec<u8> {
    let mut s = Vec::new();
    if v.is_empty() {
        s.push(0);
    } else if v.len() <= 75 {
        s.push(v.len() as u8);
        s.extend_from_slice(v);
    } else {
        s.push(0x4c);
        s.push(v.len() as u8);
        s.extend_from_slice(v);
    }
    s
}

fn p2pkh(n: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], vec![n; 20], vec![0x88, 0xac]].concat()
}

fn coinbase(outs: &[u64], nonce: u32) -> Tx {
    let mut o = 1i32.to_le_bytes().to_vec();
    write_varint(&mut o, 1);
    o.extend_from_slice(&[0; 32]);
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, 4);
    o.extend_from_slice(&nonce.to_le_bytes());
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, outs.len() as u64);
    for (i, v) in outs.iter().enumerate() {
        o.extend_from_slice(&v.to_le_bytes());
        let s = p2pkh((nonce as u8).wrapping_mul(16).wrapping_add(i as u8));
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(&s);
    }
    o.extend_from_slice(&0u32.to_le_bytes());
    Tx::parse(&o).unwrap()
}

/// A plain transaction: inputs (coin, scriptSig), outputs (value, address tag).
fn txn(ins: &[(Hash256, u32, Vec<u8>)], outs: &[(u64, u8)]) -> Tx {
    let mut o = 1i32.to_le_bytes().to_vec();
    write_varint(&mut o, ins.len() as u64);
    for (prev, vout, sig) in ins {
        o.extend_from_slice(&prev.0);
        o.extend_from_slice(&vout.to_le_bytes());
        write_varint(&mut o, sig.len() as u64);
        o.extend_from_slice(sig);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    }
    write_varint(&mut o, outs.len() as u64);
    for (v, tag) in outs {
        o.extend_from_slice(&v.to_le_bytes());
        let s = p2pkh(*tag);
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(&s);
    }
    o.extend_from_slice(&0u32.to_le_bytes());
    Tx::parse(&o).unwrap()
}

fn block(prev: Hash256, txs: Vec<Tx>, time: u32) -> Block {
    let ids: Vec<_> = txs.iter().map(|t| t.txid).collect();
    let header = Header { version: 1, prev, merkle_root: merkle_root(&ids), time, bits: 0x207fffff, nonce: 0 };
    let mut raw = header.encode().to_vec();
    write_varint(&mut raw, txs.len() as u64);
    for t in &txs {
        raw.extend_from_slice(&t.raw);
    }
    Block::parse(&raw).unwrap()
}

fn sig() -> Vec<u8> {
    [push(&[0x30; 71]), push(&[2; 33])].concat()
}

/// A whole inscription in one scriptSig: "ord", 1 piece, content type, piece 0.
fn insc(ct: &str, body: &[u8]) -> Vec<u8> {
    [push(b"ord"), vec![0x51], push(ct.as_bytes()), push(&[]), push(body)].concat()
}

struct Chain {
    p: &'static ChainParams,
    blocks: Vec<Block>,
}

impl Chain {
    fn add(&mut self, txs: Vec<Tx>) {
        let n = self.blocks.len() as u32;
        let mut all = vec![coinbase(&[5_000_000_000, 10_000], 1000 + n)];
        all.extend(txs);
        self.blocks.push(block(self.blocks.last().unwrap().hash(), all, n + 1));
    }
}

/// The story: inscribe N (three of them transfer notes), gather them on one coin (a pack forms), move it whole,
/// split it three ways and partly into the fee (a group big enough forms a second pack), reinscribe at offset 0 of
/// a packed coin, split and merge again, and at last send most of it to the fee.
fn chain() -> (Chain, Vec<OutPoint>) {
    let g = block(Hash256::ZERO, vec![coinbase(&[50], 0)], 1);
    let mut p: ChainParams = DIGIBYTE_MAIN.clone();
    p.net = "wjk";
    p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    p.format = arcade_chain::params::PEPECOIN_TEST.format;
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let mut ch = Chain { p, blocks: vec![g] };
    let cb = coinbase(&vec![10_000; N as usize + 8], 1);
    let prev = ch.blocks[0].hash();
    ch.blocks.push(block(prev, vec![cb.clone()], 2));
    let coin = |i: u32, s: Vec<u8>| (cb.txid, i, s);
    let j = |s: &str| insc("text/plain;charset=utf-8", s.as_bytes());
    // A token, minted twice to one holder (tag 0xa0).
    let deploy = txn(&[coin(N as u32, j(r#"{"p":"wjk-20","op":"deploy","tick":"frog","max":"1000","lim":"100"}"#))], &[(9000, 0xa0)]);
    let mint1 = txn(&[coin(N as u32 + 1, j(r#"{"p":"wjk-20","op":"mint","tick":"frog","amt":"100"}"#))], &[(9000, 0xa0)]);
    let mint2 = txn(&[coin(N as u32 + 2, j(r#"{"p":"wjk-20","op":"mint","tick":"frog","amt":"100"}"#))], &[(9000, 0xa0)]);
    ch.add(vec![deploy, mint1, mint2]);
    // N inscriptions, each on its own coin of V; three are transfer notes of the holder (tag 0xa0), a few names.
    let mut made = Vec::new();
    for i in 0..N as u32 {
        let (s, tag) = match i {
            7 | 1500 | 2550 => (j(r#"{"p":"wjk-20","op":"transfer","tick":"frog","amt":"30"}"#), 0xa0),
            100 | 2000 => (insc("text/plain", format!("pack{i}.wjk").as_bytes()), 0xa1),
            _ => (insc("text/plain", format!("#{i}").as_bytes()), 0xa2),
        };
        made.push(txn(&[coin(i, s)], &[(V, tag)]));
    }
    ch.add(made.clone());
    // Gathered: input i's inscription lands at i·V of the one output. The notes' first move: their tokens go to 0xb0.
    let ins: Vec<_> = made.iter().map(|t| (t.txid, 0, sig())).collect();
    let gather = txn(&ins, &[(N * V, 0xb0)]);
    ch.add(vec![gather.clone()]);
    // Moved whole (a little fee: the span ends at (N-1)·V, before the output's end).
    let whole = txn(&[(gather.txid, 0, sig())], &[(N * V - 5_000, 0xb1)]);
    ch.add(vec![whole.clone()]);
    // Split: a plain 10,000 first, so member k sits at 10,000 + k·V. Output 0 takes the plain coin and members 0..2,
    // output 1 members 3..1202 (1,200: a new pack, member 3 at its offset 0), output 2 members 1203..2502 (1,300: the
    // pack stays here), the fee the last 97.
    let pre = 10_000u64;
    let split = txn(
        &[coin(N as u32 + 3, sig()), (whole.txid, 0, sig())],
        &[(pre + 3 * V, 0xb2), (1_200 * V, 0xb3), (1_300 * V, 0xb4)],
    );
    ch.add(vec![split.clone()]);
    // A reinscription at offset 0 of the new pack's coin; the pack moves whole with it.
    let re = txn(&[(split.txid, 1, insc("text/plain", b"again"))], &[(1_200 * V, 0xb5)]);
    ch.add(vec![re.clone()]);
    // The first pack split in half (a tie: the first output keeps it), the second pack and the reinscription after it.
    let halves = txn(&[(split.txid, 2, sig()), (re.txid, 0, sig())], &[(650 * V, 0xb6), (650 * V + 1_200 * V, 0xb7)]);
    ch.add(vec![halves.clone()]);
    // Everything on one coin: two packs and loose ones together.
    let merge = txn(&[(halves.txid, 0, sig()), (halves.txid, 1, sig()), (split.txid, 0, sig())], &[(2_500 * V + pre + 3 * V, 0xb8)]);
    ch.add(vec![merge.clone()]);
    // Most of it to the fee: only the first 700·V stay in an output.
    let burn = txn(&[(merge.txid, 0, sig())], &[(700 * V, 0xb9)]);
    ch.add(vec![burn.clone()]);
    for _ in 0..1_010 {
        ch.add(vec![]);
    }
    let coins = vec![
        OutPoint { txid: gather.txid, vout: 0 },
        OutPoint { txid: whole.txid, vout: 0 },
        OutPoint { txid: split.txid, vout: 0 },
        OutPoint { txid: split.txid, vout: 1 },
        OutPoint { txid: split.txid, vout: 2 },
        OutPoint { txid: re.txid, vout: 0 },
        OutPoint { txid: halves.txid, vout: 0 },
        OutPoint { txid: halves.txid, vout: 1 },
        OutPoint { txid: merge.txid, vout: 0 },
        OutPoint { txid: burn.txid, vout: 0 },
    ];
    (ch, coins)
}

/// A second story, for what the first leaves out (second review of #91): a reinscription whose envelope is on a
/// zero-value input 0 while the pack sits on input 1 (so the pack's first member is at the transaction's first
/// unit all the same), and two whole packs sent to the fee in one transaction with loose inscriptions before,
/// between and on them.
const M: u64 = 1_100;

fn chain_b() -> (Chain, Vec<OutPoint>) {
    let g = block(Hash256::ZERO, vec![coinbase(&[51], 0)], 1);
    let mut p: ChainParams = DIGIBYTE_MAIN.clone();
    p.net = "wjk";
    p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    p.format = arcade_chain::params::PEPECOIN_TEST.format;
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let mut ch = Chain { p, blocks: vec![g] };
    // 2·M coins to inscribe on, eight spare ones, and a coin of no value last.
    let n = 2 * M as u32;
    let mut outs = vec![10_000; n as usize + 8];
    outs.push(0);
    let cb = coinbase(&outs, 1);
    let prev = ch.blocks[0].hash();
    ch.blocks.push(block(prev, vec![cb.clone()], 2));
    let coin = |i: u32, s: Vec<u8>| (cb.txid, i, s);
    let j = |s: &str| insc("text/plain;charset=utf-8", s.as_bytes());
    let deploy = txn(&[coin(n, j(r#"{"p":"wjk-20","op":"deploy","tick":"toad","max":"1000","lim":"100"}"#))], &[(9000, 0xa0)]);
    let mint = txn(&[coin(n + 1, j(r#"{"p":"wjk-20","op":"mint","tick":"toad","amt":"100"}"#))], &[(9000, 0xa0)]);
    ch.add(vec![deploy, mint]);
    let mut made = Vec::new();
    for i in 0..n {
        let (s, tag) = match i {
            7 | 1500 => (j(r#"{"p":"wjk-20","op":"transfer","tick":"toad","amt":"30"}"#), 0xa0),
            100 | 2000 => (insc("text/plain", format!("fee{i}.wjk").as_bytes()), 0xa1),
            _ => (insc("text/plain", format!("b{i}").as_bytes()), 0xa2),
        };
        made.push(txn(&[coin(i, s)], &[(V, tag)]));
    }
    // Two more, each kept loose on its own coin; the second is a transfer note that has not moved yet.
    let x1 = txn(&[coin(n + 2, insc("text/plain", b"x1"))], &[(V, 0xa3)]);
    let x2 = txn(&[coin(n + 3, j(r#"{"p":"wjk-20","op":"transfer","tick":"toad","amt":"5"}"#))], &[(V, 0xa0)]);
    let mut all = made.clone();
    all.extend([x1.clone(), x2.clone()]);
    ch.add(all);
    // Two packs of M, each on its own coin.
    let ins = |r: std::ops::Range<usize>| made[r].iter().map(|t| (t.txid, 0, sig())).collect::<Vec<_>>();
    let gather_a = txn(&ins(0..M as usize), &[(M * V, 0xb0)]);
    let gather_b = txn(&ins(M as usize..2 * M as usize), &[(M * V, 0xb1)]);
    ch.add(vec![gather_a.clone(), gather_b.clone()]);
    // A new inscription whose envelope is on the coin of no value (input 0); pack A is on input 1, so its first
    // member sits at the transaction's first unit: a reinscription.
    let later = txn(&[coin(n + 8, insc("text/plain", b"again")), (gather_a.txid, 0, sig())], &[(M * V, 0xb2)]);
    ch.add(vec![later.clone()]);
    // To the fee: x1 stays in the one output; pack B, then x2, then pack A with the reinscription on it all go.
    let fee = txn(&[(x1.txid, 0, sig()), (gather_b.txid, 0, sig()), (x2.txid, 0, sig()), (later.txid, 0, sig())], &[(V, 0xb3)]);
    ch.add(vec![fee.clone()]);
    for _ in 0..1_010 {
        ch.add(vec![]);
    }
    let coins = vec![
        OutPoint { txid: gather_a.txid, vout: 0 },
        OutPoint { txid: gather_b.txid, vout: 0 },
        OutPoint { txid: later.txid, vout: 0 },
        OutPoint { txid: fee.txid, vout: 0 },
        OutPoint { txid: x1.txid, vout: 0 },
        OutPoint { txid: x2.txid, vout: 0 },
    ];
    (ch, coins)
}

/// A third story, for the order of things that sit at one place: a pack with a loose reinscription on its first
/// member; then a split that sends that member (a leaver) and the loose one to output 0 together with a new
/// inscription from a zero-value input 0, all three at the transaction's first unit; then the rest to the fee.
fn chain_c() -> (Chain, Vec<OutPoint>) {
    const K: u64 = 1_050;
    let g = block(Hash256::ZERO, vec![coinbase(&[52], 0)], 1);
    let mut p: ChainParams = DIGIBYTE_MAIN.clone();
    p.net = "wjk";
    p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    p.format = arcade_chain::params::PEPECOIN_TEST.format;
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let mut ch = Chain { p, blocks: vec![g] };
    let mut outs = vec![10_000; K as usize];
    outs.push(0);
    let cb = coinbase(&outs, 1);
    let prev = ch.blocks[0].hash();
    ch.blocks.push(block(prev, vec![cb.clone()], 2));
    let made: Vec<Tx> = (0..K as u32).map(|i| txn(&[(cb.txid, i, insc("text/plain", format!("c{i}").as_bytes()))], &[(V, 0xa2)])).collect();
    ch.add(made.clone());
    let ins: Vec<_> = made.iter().map(|t| (t.txid, 0, sig())).collect();
    let gather = txn(&ins, &[(K * V, 0xb0)]);
    ch.add(vec![gather.clone()]);
    // A reinscription on the packed coin: loose at offset 0, where the pack's first member is.
    let re = txn(&[(gather.txid, 0, insc("text/plain", b"second"))], &[(K * V, 0xb1)]);
    ch.add(vec![re.clone()]);
    // The first member leaves its pack for output 0 with the loose one, and a third is inscribed on them.
    let tie = txn(&[(cb.txid, K as u32, insc("text/plain", b"third")), (re.txid, 0, sig())], &[(V, 0xb2), ((K - 1) * V, 0xb3)]);
    ch.add(vec![tie.clone()]);
    // One unit stays: the three at the first unit land, the pack goes to the fee whole.
    let fee = txn(&[(tie.txid, 0, sig()), (tie.txid, 1, sig())], &[(1, 0xb4)]);
    ch.add(vec![fee.clone()]);
    for _ in 0..1_010 {
        ch.add(vec![]);
    }
    let coins = vec![
        OutPoint { txid: gather.txid, vout: 0 },
        OutPoint { txid: re.txid, vout: 0 },
        OutPoint { txid: tie.txid, vout: 0 },
        OutPoint { txid: tie.txid, vout: 1 },
        OutPoint { txid: fee.txid, vout: 0 },
    ];
    (ch, coins)
}

fn indexer(packs: bool) -> OrdIndexer {
    let mut ix = OrdIndexer::new(RIDERS);
    ix.packs_from = packs.then_some(0);
    // Small pages, so a split reads its members across many of them (review of #91, point 6).
    ix.member_page = 97;
    ix
}

/// Connect the chain block by block up to `upto` (exclusive), keeping (height, ord journal bytes) of each.
fn walk(ch: &Chain, packs: bool, upto: usize) -> (tempfile::TempDir, ChainDb, Vec<usize>) {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    db.add_indexer(ch.p.chain_no, Arc::new(indexer(packs))).unwrap();
    db.connect_blocks(ch.p, &ch.blocks[..upto]).unwrap();
    let c = ch.p.chain_no;
    let sizes = (0..upto as u32).map(|h| db.journal(c, arcade_chaindb::journal::ORD, h).unwrap().map(|v| v.len()).unwrap_or(0)).collect();
    (dir, db, sizes)
}

/// What the index tells, by every reader: places, records, what each coin carries, the riders' tables.
fn told(db: &ChainDb, p: &ChainParams, coins: &[OutPoint]) -> Vec<String> {
    let c = p.chain_no;
    let mut out = Vec::new();
    for (k, v) in db.scan_all(ord::IDS).unwrap() {
        let iid: [u8; 36] = k[2..].try_into().unwrap();
        let id = ord::iid_str(&iid);
        out.push(format!("{id} #{} at {:?} insc {}", u64::from_be_bytes(v[..8].try_into().unwrap()), ord::location(db, p, &id),
                         db.store(c).read(|r| r.get(ord::INSC, &k)).unwrap().map(|v| String::from_utf8_lossy(&v).into_owned()).unwrap_or_default()));
    }
    for op in coins {
        out.push(format!("coin {}:{} carries {:?} {}", op.txid.to_hex(), op.vout, ord::on_coin_at(db, p, op), ord::carries(db, p, op).unwrap()));
        out.push(format!("first 5 {:?}", db.store(c).read(|r| ord::coin_rows(r, c, op, Some(5))).unwrap()));
    }
    for t in OrdIndexer::new(RIDERS).tables_named() {
        if t.starts_with("ord.v1.") {
            continue;
        }
        for (k, v) in db.scan_all(&t).unwrap() {
            out.push(format!("{t} {} {}", hex::encode(k), hex::encode(v)));
        }
    }
    out
}

#[test]
fn a_packed_index_tells_what_the_per_inscription_index_tells() {
    let (ch, coins) = chain();
    let p = ch.p;
    let upto = ch.blocks.len();
    let (_d1, plain, plain_sizes) = walk(&ch, false, upto);
    let (_d2, packed, packed_sizes) = walk(&ch, true, upto);
    let (a, b) = (told(&plain, p, &coins), told(&packed, p, &coins));
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x, y);
    }
    // Some were burned, the reinscription is marked, the notes' tokens moved.
    assert!(a.iter().filter(|l| l.contains("\"burned\"")).count() > 1_000);
    assert!(a.iter().any(|l| l.contains("\"re\":1")));
    // The packed index used packs: two formed; the second went to the fee whole at the end, the first is left
    // with its 650.
    assert_eq!(packed.scan_all(ordpack::PACK).unwrap().len(), 1);
    assert_eq!(packed.scan_all(ordpack::MEMBER).unwrap().len(), 650);
    assert!(plain.scan_all(ordpack::PACK).unwrap().is_empty() && plain.scan_all(ordpack::MEMBER).unwrap().is_empty());
    // A whole move of a pack of 2,600 is a few hundred bytes of journal; the per-inscription one about 300 a piece.
    let (gather_h, whole_h) = (4usize, 5usize);
    eprintln!("ord journal bytes per block, per inscription vs packed: {:?}", (2..12).map(|h| (h, plain_sizes[h], packed_sizes[h])).collect::<Vec<_>>());
    assert!(plain_sizes[whole_h] > N as usize * 250, "per inscription: {}", plain_sizes[whole_h]);
    assert!(packed_sizes[whole_h] < 1_000, "packed: {}", packed_sizes[whole_h]);
    let (pt, kt): (usize, usize) = (plain_sizes.iter().sum(), packed_sizes.iter().sum());
    eprintln!("all ord journals: {pt} bytes per inscription, {kt} packed; the gather {} vs {}", plain_sizes[gather_h], packed_sizes[gather_h]);
    // Births and burns cost the same either way (each is its own row); a pack's forming costs about one move of
    // today's rows, once; moves of a pack cost a few hundred bytes whatever it holds.
    assert!(kt < pt);
    assert!(packed_sizes[gather_h] < plain_sizes[gather_h] * 11 / 10, "forming: {}", packed_sizes[gather_h]);
}

#[test]
fn a_packed_index_unwinds_and_reconnects_the_same() {
    // Wound back across a pack's forming, moves, splits and burn (heights 4 to 10), then the same blocks again: the
    // same rows.
    let (ch, coins) = chain();
    let p = ch.p;
    let (_d, db, _) = walk(&ch, true, 11);
    let want = told(&db, p, &coins);
    let tables = [ord::LOC, ord::AT, ord::INSC, ordpack::PACK, ordpack::MEMBER, "tok.v1.bal"];
    let rows: Vec<_> = tables.iter().map(|t| db.scan_all(t).unwrap()).collect();
    while db.tip(p.chain_no).unwrap().unwrap().height > 3 {
        db.disconnect_tip(p.chain_no).unwrap();
    }
    assert!(db.scan_all(ordpack::PACK).unwrap().is_empty() && db.scan_all(ordpack::MEMBER).unwrap().is_empty(), "unwound");
    db.connect_blocks(p, &ch.blocks[4..11]).unwrap();
    assert_eq!(told(&db, p, &coins), want);
    let again: Vec<_> = tables.iter().map(|t| db.scan_all(t).unwrap()).collect();
    assert!(again == rows);
}

/// Every journal record of the ord family and its riders' families, height by height.
fn journals(db: &ChainDb, c: u16, tip: u32) -> Vec<(u8, u32, Vec<u8>)> {
    let mut out = Vec::new();
    for f in [1u8, 5, 6, 7] {
        for h in 0..=tip {
            if let Some(v) = db.journal(c, f, h).unwrap() {
                out.push((f, h, v));
            }
        }
    }
    out
}

#[test]
fn a_packed_bulk_build_equals_its_walk() {
    let (ch, _) = chain();
    bulk_equals_walk(&ch);
}

fn bulk_equals_walk(ch: &Chain) {
    let p = ch.p;
    let c = p.chain_no;
    let tip = ch.blocks.len() as u32 - 1;
    let (_d, walked, _) = walk(ch, true, ch.blocks.len());
    let want: Vec<_> = OrdIndexer::new(RIDERS).tables_named().iter().map(|t| walked.scan_all(t).unwrap()).collect();
    let want_j = journals(&walked, c, tip);

    let dir = tempfile::tempdir().unwrap();
    {
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        db.connect_blocks(p, &ch.blocks).unwrap();
    }
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    db.add_indexer(c, Arc::new(indexer(true))).unwrap();
    db.set_index_init_dir(c, Some(dir.path().join("indexinit")));
    db.set_index_init_min(1);
    let ran = db.index_init_run(p, "ord.v1", false, false, Duration::from_secs(30), &AtomicBool::new(false), &mut |_| {}).unwrap();
    eprintln!("bulk build: {ran:?}");
    while db.backfill(p, "ord.v1", 500).unwrap() > 0 {}
    let got: Vec<_> = OrdIndexer::new(RIDERS).tables_named().iter().map(|t| db.scan_all(t).unwrap()).collect();
    for ((t, g), w) in OrdIndexer::new(RIDERS).tables_named().iter().zip(&got).zip(&want) {
        assert_eq!(g.len(), w.len(), "{t}");
        assert!(g == w, "a row of {t} differs");
    }
    assert!(journals(&db, c, tip) == want_j, "the journals differ");
}

/// `ord::inscription()` (explorer pages and owner columns, site claims, D://, name owners, shares) tells the same
/// place and owner on a packed index as on a per-inscription one, packed members included (review of #91, point 4).
#[test]
fn inscription_tells_the_same_on_a_plain_and_a_packed_index() {
    let (ch, _) = chain();
    let p = ch.p;
    let c = p.chain_no;
    // Up to just after the split: one pack of 1,300 and a second of 1,200 are formed then, with loose ones beside them.
    let upto = 7;
    let (_d1, plain, _) = walk(&ch, false, upto);
    let (_d2, packed, _) = walk(&ch, true, upto);
    let mut members = 0;
    let mut checked = 0;
    for (k, _) in plain.scan_all(ord::IDS).unwrap() {
        let iid: [u8; 36] = k[2..].try_into().unwrap();
        let id = ord::iid_str(&iid);
        let (a, b) = (ord::inscription(&plain, p, &id).unwrap(), ord::inscription(&packed, p, &id).unwrap());
        assert_eq!((&a["at"], &a["owner"]), (&b["at"], &b["owner"]), "{id}");
        if !a["at"].is_null() {
            checked += 1;
        }
        let row = packed.store(c).read(|r| r.get(ord::AT, &k)).unwrap().unwrap_or_default();
        if matches!(ordpack::parse_at(&row), Some(ordpack::At::Packed { .. })) {
            members += 1;
            assert!(b["owner"].is_string(), "a packed member has an owner: {id}");
        }
    }
    assert!(members >= 2_000, "packed members checked: {members}");
    assert!(checked > members);
}

/// The block packs start at marks the index (ordpack::MARKER, in `ord.v1.state`): an index that recorded packs from
/// there has it, a per-inscription one hasn't, and unwinding below the height takes it away (review of #91, point 5).
#[test]
fn the_pack_height_marks_the_index() {
    let (ch, _) = chain();
    let p = ch.p;
    let c = p.chain_no;
    let marker = |db: &ChainDb| db.store(c).read(|r| r.get(ord::STATE, &[&c.to_be_bytes()[..], ordpack::MARKER].concat())).unwrap();
    let from = |packs: Option<u32>, upto: usize| {
        let dir = tempfile::tempdir().unwrap();
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        let mut ix = OrdIndexer::new(RIDERS);
        ix.packs_from = packs;
        db.add_indexer(c, Arc::new(ix)).unwrap();
        db.connect_blocks(p, &ch.blocks[..upto]).unwrap();
        (dir, db)
    };
    let (_a, db) = from(Some(4), 8);
    assert_eq!(marker(&db), Some(4u32.to_be_bytes().to_vec()));
    let (_b, before) = from(Some(4), 4);
    assert_eq!(marker(&before), None, "not reached yet");
    let (_c, plain) = from(None, 8);
    assert_eq!(marker(&plain), None, "a per-inscription index has none");
    while db.tip(c).unwrap().unwrap().height >= 4 {
        db.disconnect_tip(c).unwrap();
    }
    assert_eq!(marker(&db), None, "unwound below the height");
    db.connect_blocks(p, &ch.blocks[4..8]).unwrap();
    assert_eq!(marker(&db), Some(4u32.to_be_bytes().to_vec()));
}

/// A database with the story's indexer and nothing connected yet.
fn fresh(ch: &Chain, packs: bool) -> (tempfile::TempDir, ChainDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    db.add_indexer(ch.p.chain_no, Arc::new(indexer(packs))).unwrap();
    (dir, db)
}

/// Everything the readers tell, `ord::inscription()` of every inscription included, must be the same on both.
fn assert_same(plain: &ChainDb, packed: &ChainDb, p: &ChainParams, coins: &[OutPoint], what: &str) {
    let (a, b) = (told(plain, p, coins), told(packed, p, coins));
    assert_eq!(a.len(), b.len(), "{what}");
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x, y, "{what}");
    }
    for (k, _) in plain.scan_all(ord::IDS).unwrap() {
        let id = ord::iid_str(&k[2..]);
        assert_eq!(ord::inscription(plain, p, &id), ord::inscription(packed, p, &id), "{what}: inscription {id}");
    }
}

/// Both indexes block by block over the story's first `upto` blocks, compared after every one; then both wound back
/// block by block to `down`, compared after every one, and connected again to the same rows.
fn same_after_every_block(ch: &Chain, coins: &[OutPoint], upto: usize, down: u32) -> (ChainDb, ChainDb, Vec<tempfile::TempDir>) {
    let p = ch.p;
    let c = p.chain_no;
    let (d1, plain) = fresh(ch, false);
    let (d2, packed) = fresh(ch, true);
    for h in 0..upto {
        plain.connect_blocks(p, &ch.blocks[h..h + 1]).unwrap();
        packed.connect_blocks(p, &ch.blocks[h..h + 1]).unwrap();
        assert_same(&plain, &packed, p, coins, &format!("after block {h}"));
    }
    let tables = [ord::LOC, ord::AT, ord::INSC, ordpack::PACK, ordpack::MEMBER, "tok.v1.bal"];
    let rows: Vec<_> = tables.iter().map(|t| packed.scan_all(t).unwrap()).collect();
    while packed.tip(c).unwrap().unwrap().height > down {
        plain.disconnect_tip(c).unwrap();
        packed.disconnect_tip(c).unwrap();
        assert_same(&plain, &packed, p, coins, &format!("wound back to block {}", packed.tip(c).unwrap().unwrap().height));
    }
    for h in down as usize + 1..upto {
        plain.connect_blocks(p, &ch.blocks[h..h + 1]).unwrap();
        packed.connect_blocks(p, &ch.blocks[h..h + 1]).unwrap();
        assert_same(&plain, &packed, p, coins, &format!("after block {h} again"));
    }
    let again: Vec<_> = tables.iter().map(|t| packed.scan_all(t).unwrap()).collect();
    assert!(again == rows, "the packed rows after winding back and connecting again");
    (plain, packed, vec![d1, d2])
}

/// The first story (forming, a whole move, splits, a reinscription on a packed coin, a merge, most of it to the
/// fee): the same answers after every block, on the way up, on the way back and up again.
#[test]
fn both_indexes_tell_the_same_after_every_block_and_wound_back() {
    let (ch, coins) = chain();
    // An offset tie is among what is compared: after block 7 the reinscription (loose) and the second pack's first
    // member both sit at offset 0 of one coin.
    let (plain, packed, _d) = same_after_every_block(&ch, &coins, 12, 3);
    let c = ch.p.chain_no;
    while packed.tip(c).unwrap().unwrap().height > 7 {
        plain.disconnect_tip(c).unwrap();
        packed.disconnect_tip(c).unwrap();
    }
    let rows = packed.store(c).read(|r| ord::coin_rows(r, c, &coins[5], Some(2))).unwrap();
    assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [0, 0]);
    assert_eq!(rows, plain.store(c).read(|r| ord::coin_rows(r, c, &coins[5], Some(2))).unwrap());
}

/// A reinscription is marked whichever input carries the pack: here the envelope is on a zero-value input 0 and the
/// pack on input 1, its first member at the transaction's first unit (second review of #91, point 2). And two whole
/// packs sent to the fee in one transaction, loose ones around them, burn every member as the per-inscription index
/// burns it (point 3).
#[test]
fn a_pack_on_a_later_input_and_whole_packs_to_the_fee_tell_the_same() {
    let (ch, coins) = chain_b();
    let p = ch.p;
    let (plain, packed, _d) = same_after_every_block(&ch, &coins, 7, 3);
    let again = ch.blocks[5].txs[1].txid.to_hex();
    for db in [&plain, &packed] {
        let row = ord::inscription(db, p, &format!("{again}i0")).unwrap();
        assert_eq!(row["re"], 1, "the reinscription is marked: {row}");
        assert_eq!(row["burned"], 6, "and burned with its pack: {row}");
    }
    // Both packs are gone whole, and only x1 is left anywhere.
    assert!(packed.scan_all(ordpack::PACK).unwrap().is_empty() && packed.scan_all(ordpack::MEMBER).unwrap().is_empty());
    assert_eq!(packed.scan_all(ord::AT).unwrap().len(), 3, "x1 and the token's two inscriptions");
    assert_eq!(packed.scan_all(ord::AT).unwrap(), plain.scan_all(ord::AT).unwrap());
    assert_eq!(packed.scan_all(ord::LOC).unwrap(), plain.scan_all(ord::LOC).unwrap());
    let burned = packed.scan_all(ord::INSC).unwrap().iter().filter(|(_, v)| String::from_utf8_lossy(v).contains("\"burned\":6")).count();
    assert_eq!(burned as u64, 2 * M + 2);
}

/// Three at one place (a loose one, a member leaving its pack, a new inscription): both indexes give them in the
/// same order by every reader, the newest is a reinscription on both, and the pack that is left burns whole.
#[test]
fn inscriptions_at_one_place_tell_the_same_with_a_pack_among_them() {
    let (ch, coins) = chain_c();
    let p = ch.p;
    let (plain, packed, _d) = same_after_every_block(&ch, &coins, 7, 2);
    let c = p.chain_no;
    let rows = |db: &ChainDb| db.store(c).read(|r| ord::coin_rows(r, c, &coins[4], None)).unwrap();
    assert_eq!(rows(&packed).len(), 3);
    assert!(rows(&packed).iter().all(|r| r.0 == 0), "all three at offset 0");
    assert_eq!(rows(&packed), rows(&plain));
    let third = ch.blocks[5].txs[1].txid.to_hex();
    for db in [&plain, &packed] {
        assert_eq!(ord::inscription(db, p, &format!("{third}i0")).unwrap()["re"], 1);
    }
    assert!(packed.scan_all(ordpack::PACK).unwrap().is_empty() && packed.scan_all(ordpack::MEMBER).unwrap().is_empty());
    bulk_equals_walk(&ch);
}

/// The second story's bulk build equals its walk too (the overlay's side of the paged member reads).
#[test]
fn a_bulk_build_of_whole_packs_to_the_fee_equals_its_walk() {
    let (ch, _) = chain_b();
    bulk_equals_walk(&ch);
}
