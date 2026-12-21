//! Packs on Bitcoin-kind ord (arcade_ledger::ordpack; Taproot envelopes, ord-litecoin's rules): on a made-up Litecoin
//! the packed index must tell everything the per-inscription index tells (every inscription's place, its record with
//! its number, curse, burned, lost and reinscription marks, the LTC-20 balances, what each coin carries), through a
//! pack's forming, whole moves, splits, a reinscription on a packed member (at its input's first unit and by a
//! pointer), a whole move into a burn output, members sent to the fee and on to the coinbase, a whole pack sent to the
//! fee (landing whole in a coinbase output) and one lost past the coinbase's outputs; while its journals hold a
//! fraction of the bytes; and its bulk build must equal its walk.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, LITECOIN_MAIN};
use arcade_chain::{Block, Hash256, Header, OutPoint, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::ord::{self, OrdIndexer};
use arcade_ledger::ordpack;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

const RIDERS: &[&str] = &["tokens"];
/// Inscriptions gathered on one coin.
const N: u64 = 2_600;
/// The value of each inscription's coin.
const V: u64 = 9_000;
/// The coinbase's subsidy at these heights (Litecoin's: 50 LTC): a fee's units come after it.
const SUBSIDY: u64 = 5_000_000_000;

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

/// OP_FALSE OP_IF "ord" 1 <ct> [2 <pointer>] OP_0 <body> OP_ENDIF, after a key and OP_CHECKSIG.
fn env(ct: &str, body: &[u8], pointer: Option<u64>) -> Vec<u8> {
    let mut s = vec![0x20];
    s.extend_from_slice(&[7; 32]);
    s.push(0xac);
    s.extend_from_slice(&[0x00, 0x63]);
    s.extend(push(b"ord"));
    s.extend(push(&[1]));
    s.extend(push(ct.as_bytes()));
    if let Some(p) = pointer {
        s.extend(push(&[2]));
        let b = p.to_le_bytes();
        let n = 8 - b.iter().rev().take_while(|x| **x == 0).count();
        s.extend(push(&b[..n.max(1)]));
    }
    s.extend(push(&[]));
    s.extend(push(body));
    s.push(0x68);
    s
}

fn p2pkh(n: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], vec![n; 20], vec![0x88, 0xac]].concat()
}

fn op_return() -> Vec<u8> {
    vec![0x6a, 0x04, b'b', b'u', b'r', b'n']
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

/// A SegWit spend: each input (coin, its tapscript if it reveals one), outputs (value, script).
fn spend(ins: &[(Hash256, u32, Option<Vec<u8>>)], outs: &[(u64, Vec<u8>)]) -> Tx {
    let mut o = 2i32.to_le_bytes().to_vec();
    o.extend_from_slice(&[0, 1]);
    write_varint(&mut o, ins.len() as u64);
    for (prev, vout, _) in ins {
        o.extend_from_slice(&prev.0);
        o.extend_from_slice(&vout.to_le_bytes());
        o.push(0);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    }
    write_varint(&mut o, outs.len() as u64);
    for (v, s) in outs {
        o.extend_from_slice(&v.to_le_bytes());
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(s);
    }
    for (_, _, script) in ins {
        match script {
            Some(s) => {
                write_varint(&mut o, 2);
                write_varint(&mut o, s.len() as u64);
                o.extend_from_slice(s);
                write_varint(&mut o, 33);
                o.extend_from_slice(&[0xc0; 33]);
            }
            None => {
                write_varint(&mut o, 1);
                write_varint(&mut o, 64);
                o.extend_from_slice(&[1; 64]);
            }
        }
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

struct Chain {
    p: &'static ChainParams,
    blocks: Vec<Block>,
}

impl Chain {
    fn new(nonce: u32) -> Chain {
        let g = block(Hash256::ZERO, vec![coinbase(&[50 + nonce as u64], 0)], 1);
        let mut p: ChainParams = LITECOIN_MAIN.clone();
        p.net = "ltcreg";
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        Chain { p: Box::leak(Box::new(p)), blocks: vec![g] }
    }

    /// A block of `txs` after the coinbase, whose outputs are `cb` (the subsidy first: a fee's units come after it).
    fn add_cb(&mut self, cb: &[u64], txs: Vec<Tx>) -> Tx {
        let n = self.blocks.len() as u32;
        let coin = coinbase(cb, 1000 + n);
        let mut all = vec![coin.clone()];
        all.extend(txs);
        self.blocks.push(block(self.blocks.last().unwrap().hash(), all, n + 1));
        coin
    }

    /// A block whose coinbase takes a fee's first 100,000,000 units in its output 1.
    fn add(&mut self, txs: Vec<Tx>) -> Tx {
        self.add_cb(&[SUBSIDY, 100_000_000], txs)
    }
}

fn j(s: &str) -> Vec<u8> {
    env("text/plain;charset=utf-8", s.as_bytes(), None)
}

/// The main story: inscribe N (three transfer notes), gather them (a pack forms), move it whole, split it three ways
/// and partly into the fee (members on to the coinbase; a group big enough forms a second pack), reinscribe at a
/// packed member's place at offset 0 and by a pointer, split and merge, then part into a burn output and part to the
/// fee.
fn chain() -> (Chain, Vec<OutPoint>) {
    let mut ch = Chain::new(0);
    let cb = ch.add_cb(&vec![10_000; N as usize + 12], vec![]);
    let coin = |i: u32, s: Option<Vec<u8>>| (cb.txid, i, s);
    let (a, b) = (p2pkh(0xa0), p2pkh(0xb0));
    // A token, deployed and minted twice to A (inscription #0 counts for nothing, so one plain first).
    let zero = spend(&[coin(N as u32 + 11, Some(env("text/plain", b"zero", None)))], &[(9000, p2pkh(0xaf))]);
    let deploy = spend(&[coin(N as u32, Some(j(r#"{"p":"ltc-20","op":"deploy","tick":"lite","max":"1000","lim":"100"}"#)))], &[(9000, a.clone())]);
    let mint1 = spend(&[coin(N as u32 + 1, Some(j(r#"{"p":"ltc-20","op":"mint","tick":"lite","amt":"100"}"#)))], &[(9000, a.clone())]);
    let mint2 = spend(&[coin(N as u32 + 2, Some(j(r#"{"p":"ltc-20","op":"mint","tick":"lite","amt":"100"}"#)))], &[(9000, a.clone())]);
    ch.add(vec![zero, deploy, mint1, mint2]);
    // N inscriptions, each on its own coin of V; three are transfer notes of A.
    let mut made = Vec::new();
    for i in 0..N as u32 {
        let s = match i {
            7 | 1500 | 2550 => j(r#"{"p":"ltc-20","op":"transfer","tick":"lite","amt":"30"}"#),
            _ => env("text/plain", format!("#{i}").as_bytes(), None),
        };
        made.push(spend(&[coin(i, Some(s))], &[(V, if matches!(i, 7 | 1500 | 2550) { a.clone() } else { p2pkh(0xa2) })]));
    }
    ch.add(made.clone());
    // Gathered: input i's inscription lands at i·V of the one output; the notes' first move sends their tokens to B.
    let ins: Vec<_> = made.iter().map(|t| (t.txid, 0, None)).collect();
    let gather = spend(&ins, &[(N * V, b.clone())]);
    ch.add(vec![gather.clone()]);
    // Moved whole (a little fee after the last member).
    let whole = spend(&[(gather.txid, 0, None)], &[(N * V - 5_000, p2pkh(0xb1))]);
    ch.add(vec![whole.clone()]);
    // Split: a plain 10,000 first, so member k sits at 10,000 + k·V. Output 0 takes the plain coin and members 0..2,
    // output 1 members 3..1202 (1,200: a new pack, member 3 at its offset 0), output 2 members 1203..2502 (1,300: the
    // pack stays here), the fee the last 97, which land in the coinbase's output 1.
    let pre = 10_000u64;
    let split = spend(&[coin(N as u32 + 3, None), (whole.txid, 0, None)], &[(pre + 3 * V, p2pkh(0xb2)), (1_200 * V, p2pkh(0xb3)), (1_300 * V, p2pkh(0xb4))]);
    let split_cb = ch.add(vec![split.clone()]);
    // A reinscription at offset 0 of the new pack's coin (on its first member); the pack moves whole with it.
    let re = spend(&[(split.txid, 1, Some(env("text/plain", b"again", None)))], &[(1_200 * V, p2pkh(0xb5))]);
    ch.add(vec![re.clone()]);
    // A reinscription by a pointer, from input 1, onto member 5 of that pack (at 5·V in this transaction): cursed (not
    // on input 0, and a pointer), and marked a reinscription; the pack moves whole, the new one lands on it.
    let point = spend(&[(re.txid, 0, None), coin(N as u32 + 4, Some(env("text/plain", b"pointed", Some(5 * V))))], &[(1_200 * V + 10_000, p2pkh(0xb6))]);
    ch.add(vec![point.clone()]);
    // The first pack split in half (a tie: the first output keeps it), the second pack and the new ones after it.
    let halves = spend(&[(split.txid, 2, None), (point.txid, 0, None)], &[(650 * V, p2pkh(0xb7)), (650 * V + 1_200 * V + 10_000, p2pkh(0xb8))]);
    ch.add(vec![halves.clone()]);
    // Everything on one coin: two packs and loose ones together.
    let all = (2_500 + 3) * V + pre + 10_000;
    let merge = spend(&[(halves.txid, 0, None), (halves.txid, 1, None), (split.txid, 0, None)], &[(all, p2pkh(0xb9))]);
    ch.add(vec![merge.clone()]);
    // The first 700·V to an address, the next 1,000·V to a burn (each marked burned), the rest to the fee: into the
    // coinbase's output 1.
    let burn = spend(&[(merge.txid, 0, None)], &[(700 * V, p2pkh(0xba)), (1_000 * V, op_return())]);
    let burn_cb = ch.add(vec![burn.clone()]);
    for _ in 0..12 {
        ch.add(vec![]);
    }
    let coins = vec![
        OutPoint { txid: gather.txid, vout: 0 },
        OutPoint { txid: whole.txid, vout: 0 },
        OutPoint { txid: split.txid, vout: 0 },
        OutPoint { txid: split.txid, vout: 1 },
        OutPoint { txid: split.txid, vout: 2 },
        OutPoint { txid: split_cb.txid, vout: 1 },
        OutPoint { txid: re.txid, vout: 0 },
        OutPoint { txid: point.txid, vout: 0 },
        OutPoint { txid: halves.txid, vout: 0 },
        OutPoint { txid: halves.txid, vout: 1 },
        OutPoint { txid: merge.txid, vout: 0 },
        OutPoint { txid: burn.txid, vout: 0 },
        OutPoint { txid: burn.txid, vout: 1 },
        OutPoint { txid: burn_cb.txid, vout: 1 },
    ];
    (ch, coins)
}

/// The fee story: a pack of M sent to the fee whole lands whole in a coinbase output; it moves on from there; then it
/// goes to the fee whole again in a block whose coinbase has no room for it (each member lost), with loose ones before
/// and after it in the same transaction; and a second pack is split between an output and a fee that partly fits the
/// coinbase (a third pack forms in the coinbase's output 1 from what lands there).
const M: u64 = 1_100;

fn chain_b() -> (Chain, Vec<OutPoint>) {
    let mut ch = Chain::new(1);
    let n = 2 * M as u32;
    let cb = ch.add_cb(&vec![10_000; n as usize + 8], vec![]);
    let coin = |i: u32, s: Option<Vec<u8>>| (cb.txid, i, s);
    let made: Vec<Tx> = (0..n).map(|i| spend(&[coin(i, Some(env("text/plain", format!("f{i}").as_bytes(), None)))], &[(V, p2pkh(0xa2))])).collect();
    let x1 = spend(&[coin(n, Some(env("text/plain", b"x1", None)))], &[(V, p2pkh(0xa3))]);
    let x2 = spend(&[coin(n + 1, Some(env("text/plain", b"x2", None)))], &[(V, p2pkh(0xa4))]);
    let mut all = made.clone();
    all.extend([x1.clone(), x2.clone()]);
    ch.add(all);
    let ins = |r: std::ops::Range<usize>| made[r].iter().map(|t| (t.txid, 0, None)).collect::<Vec<_>>();
    let gather_a = spend(&ins(0..M as usize), &[(M * V, p2pkh(0xb0))]);
    let gather_b = spend(&ins(M as usize..2 * M as usize), &[(M * V, p2pkh(0xb1))]);
    ch.add(vec![gather_a.clone(), gather_b.clone()]);
    // Pack A to the fee whole: behind a plain coin, with one unit out. In the coinbase's value space it sits after the
    // subsidy, all in output 1: it lands there whole.
    let to_fee = spend(&[coin(n + 2, None), (gather_a.txid, 0, None)], &[(1, p2pkh(0xb2))]);
    let fee_cb = ch.add(vec![to_fee.clone()]);
    // From the coinbase output on, whole.
    let on = spend(&[(fee_cb.txid, 1, None)], &[(100_000_000 - 1_000, p2pkh(0xb3))]);
    ch.add(vec![on.clone()]);
    // x1 stays in the one unit out; pack A and x2 go to the fee, and the coinbase has its subsidy only: they are lost.
    let lost = spend(&[(x1.txid, 0, None), (on.txid, 0, None), (x2.txid, 0, None)], &[(1, p2pkh(0xb4))]);
    ch.add_cb(&[SUBSIDY], vec![lost.clone()]);
    // Pack B: its first 50 members to an output (the pack stays there, narrowed to them), the rest to the fee, where
    // the coinbase's output 1 takes the first 1,020·V of it (1,020 members: a new pack there) and the last 30 are lost.
    let part = spend(&[(gather_b.txid, 0, None)], &[(50 * V, p2pkh(0xb5))]);
    let part_cb = ch.add_cb(&[SUBSIDY, 1_020 * V], vec![part.clone()]);
    for _ in 0..12 {
        ch.add(vec![]);
    }
    let coins = vec![
        OutPoint { txid: gather_a.txid, vout: 0 },
        OutPoint { txid: gather_b.txid, vout: 0 },
        OutPoint { txid: to_fee.txid, vout: 0 },
        OutPoint { txid: fee_cb.txid, vout: 1 },
        OutPoint { txid: on.txid, vout: 0 },
        OutPoint { txid: lost.txid, vout: 0 },
        OutPoint { txid: part.txid, vout: 0 },
        OutPoint { txid: part_cb.txid, vout: 1 },
    ];
    (ch, coins)
}

fn indexer(packs: bool) -> OrdIndexer {
    let mut ix = OrdIndexer::new(RIDERS);
    ix.packs_from = packs.then_some(0);
    // Small pages, so a split reads its members across many of them.
    ix.member_page = 97;
    ix
}

/// Connect the chain block by block up to `upto` (exclusive), keeping each height's ord journal bytes. The made-up
/// blocks carry witnesses without a commitment: connected without Block::check.
fn walk(ch: &Chain, packs: bool, upto: usize) -> (tempfile::TempDir, ChainDb, Vec<usize>) {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    db.add_indexer(ch.p.chain_no, Arc::new(indexer(packs))).unwrap();
    db.connect_blocks_checked(ch.p, &ch.blocks[..upto], false).unwrap();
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
        out.push(format!("{id} #{} at {:?} insc {}", u64::from_be_bytes(v[..8].try_into().unwrap()) as i64, ord::location(db, p, &id),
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
    // The block lines (their move hash is the packed index's own) aside, the state rows too.
    for (k, v) in db.scan_all(ord::STATE).unwrap() {
        if !k.ends_with(ordpack::MARKER) {
            out.push(format!("state {} {}", hex::encode(k), hex::encode(v)));
        }
    }
    out
}

fn same(a: &[String], b: &[String]) {
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(b) {
        assert_eq!(x, y);
    }
}

#[test]
fn a_packed_taproot_index_tells_what_the_per_inscription_index_tells() {
    let (ch, coins) = chain();
    let p = ch.p;
    let upto = ch.blocks.len();
    let (_d1, plain, plain_sizes) = walk(&ch, false, upto);
    let (_d2, packed, packed_sizes) = walk(&ch, true, upto);
    let (a, b) = (told(&plain, p, &coins), told(&packed, p, &coins));
    same(&a, &b);
    // The story did what it says: burned ones, the two reinscriptions (one cursed by its pointer), lost ones none here,
    // the notes' tokens moved to B, members that went to the fee landed in the coinbase.
    assert!(a.iter().filter(|l| l.contains("\"burned\"")).count() >= 1_000, "the burn output's members");
    assert_eq!(a.iter().filter(|l| l.contains("\"re\":1")).count(), 2);
    assert!(a.iter().any(|l| l.contains("pointed") || l.contains("\"cursed\":true") || l.contains("\"vindicated\":true")));
    let b_holder = ord::holder(p, &p2pkh(0xb0));
    let bal = arcade_ledger::tokens::balances(&packed, p.chain_no, &b_holder);
    assert!(bal.iter().any(|t| t.0 == "lite" && t.1 == (90u128 * 10u128.pow(18)).to_string()), "the notes' 90 went to B: {bal:?}");
    // Packs were used, and the per-inscription index has none.
    assert!(!packed.scan_all(ordpack::PACK).unwrap().is_empty());
    assert!(plain.scan_all(ordpack::PACK).unwrap().is_empty() && plain.scan_all(ordpack::MEMBER).unwrap().is_empty());
    // A whole move of a pack of 2,600 is a few hundred bytes of journal; the per-inscription one about 300 a piece.
    let (gather_h, whole_h) = (4usize, 5usize);
    eprintln!("ord journal bytes per block, per inscription vs packed: {:?}", (2..13).map(|h| (h, plain_sizes[h], packed_sizes[h])).collect::<Vec<_>>());
    assert!(plain_sizes[whole_h] > N as usize * 250, "per inscription: {}", plain_sizes[whole_h]);
    assert!(packed_sizes[whole_h] < 1_000, "packed: {}", packed_sizes[whole_h]);
    let (pt, kt): (usize, usize) = (plain_sizes.iter().sum(), packed_sizes.iter().sum());
    eprintln!("all ord journals: {pt} bytes per inscription, {kt} packed; the gather {} vs {}", plain_sizes[gather_h], packed_sizes[gather_h]);
    assert!(kt < pt);
    assert!(packed_sizes[gather_h] < plain_sizes[gather_h] * 11 / 10, "forming: {}", packed_sizes[gather_h]);
}

#[test]
fn a_packed_taproot_index_tells_the_same_through_fees_and_losses() {
    let (ch, coins) = chain_b();
    let p = ch.p;
    let upto = ch.blocks.len();
    let (_d1, plain, plain_sizes) = walk(&ch, false, upto);
    let (_d2, packed, packed_sizes) = walk(&ch, true, upto);
    let (a, b) = (told(&plain, p, &coins), told(&packed, p, &coins));
    same(&a, &b);
    assert!(a.iter().filter(|l| l.contains("\"lost\"")).count() >= M as usize + 1 + 30, "pack A, x2 and pack B's last 30 lost");
    // Three packs were left: B's 50 in its output, the 1,020 formed in the coinbase, and none of A.
    assert_eq!(packed.scan_all(ordpack::PACK).unwrap().len(), 2);
    // The pack sent to the fee whole landed whole in the coinbase: a few hundred bytes, not a row each.
    eprintln!("fee story journal bytes: {:?}", (2..9).map(|h| (h, plain_sizes[h], packed_sizes[h])).collect::<Vec<_>>());
    assert!(packed_sizes[4] < 1_000 && plain_sizes[4] > M as usize * 250, "to the fee whole: {} vs {}", packed_sizes[4], plain_sizes[4]);
    assert!(packed_sizes[5] < 1_000, "on from the coinbase: {}", packed_sizes[5]);
}

#[test]
fn a_packed_taproot_index_unwinds_and_reconnects_the_same() {
    let (ch, coins) = chain();
    let p = ch.p;
    let (_d, db, _) = walk(&ch, true, 12);
    let want = told(&db, p, &coins);
    let tables = [ord::LOC, ord::AT, ord::INSC, ordpack::PACK, ordpack::MEMBER, "tok.v1.bal"];
    let rows: Vec<_> = tables.iter().map(|t| db.scan_all(t).unwrap()).collect();
    while db.tip(p.chain_no).unwrap().unwrap().height > 3 {
        db.disconnect_tip(p.chain_no).unwrap();
    }
    assert!(db.scan_all(ordpack::PACK).unwrap().is_empty() && db.scan_all(ordpack::MEMBER).unwrap().is_empty(), "unwound");
    db.connect_blocks_checked(p, &ch.blocks[4..12], false).unwrap();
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
        db.connect_blocks_checked(p, &ch.blocks, false).unwrap();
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

#[test]
fn a_packed_taproot_bulk_build_equals_its_walk() {
    bulk_equals_walk(&chain().0);
}

#[test]
fn a_packed_taproot_bulk_build_equals_its_walk_through_fees() {
    bulk_equals_walk(&chain_b().0);
}

/// Below the pack height nothing changes: an index with packs scheduled ahead of the chain writes exactly the
/// per-inscription rows and journals, and no marker; the block at the height writes the marker.
#[test]
fn below_the_pack_height_a_taproot_index_is_unchanged() {
    let (ch, _) = chain();
    let p = ch.p;
    let c = p.chain_no;
    let upto = ch.blocks.len();
    let (_d1, plain, _) = walk(&ch, false, upto);
    let dir = tempfile::tempdir().unwrap();
    let late = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let mut ix = indexer(true);
    ix.packs_from = Some(upto as u32 + 100);
    late.add_indexer(c, Arc::new(ix)).unwrap();
    late.connect_blocks_checked(p, &ch.blocks, false).unwrap();
    for t in OrdIndexer::new(RIDERS).tables_named() {
        assert!(plain.scan_all(&t).unwrap() == late.scan_all(&t).unwrap(), "{t}");
    }
    assert!(journals(&plain, c, upto as u32 - 1) == journals(&late, c, upto as u32 - 1));
    // From height 4 (the gather) on: the marker at the height.
    let dir = tempfile::tempdir().unwrap();
    let from4 = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let mut ix = indexer(true);
    ix.packs_from = Some(4);
    from4.add_indexer(c, Arc::new(ix)).unwrap();
    from4.connect_blocks_checked(p, &ch.blocks, false).unwrap();
    let marker = from4.store(c).read(|r| r.get(ord::STATE, &[&c.to_be_bytes()[..], ordpack::MARKER].concat())).unwrap();
    assert_eq!(marker, Some(4u32.to_be_bytes().to_vec()));
    assert!(!from4.scan_all(ordpack::PACK).unwrap().is_empty());
}
