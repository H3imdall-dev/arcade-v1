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
    let p = ch.p;
    let c = p.chain_no;
    let tip = ch.blocks.len() as u32 - 1;
    let (_d, walked, _) = walk(&ch, true, ch.blocks.len());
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
