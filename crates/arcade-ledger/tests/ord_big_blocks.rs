//! Blocks that change very many ord rows: a coin of 999 inscriptions moved over and over in one block, a pack of
//! thousands burned, packs split again and again, envelopes with nothing in them. The rows and the journals must be
//! exactly what they always were (their hashes are written down here, taken before the undo record was kept in parts
//! and before a split counted only its smaller side), and taking the blocks back must leave every table as it was.
//!
//! The ignored tests measure (run them one at a time, `--release -- --ignored --nocapture --test-threads=1`).
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN, LITECOIN_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::schema::{self as s, JOURNAL, TOUCHED, UNDO};
use arcade_chaindb::ChainDb;
use arcade_ledger::ord::OrdIndexer;
use arcade_ledger::ordpack;
use sha2::{Digest, Sha256};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Counts what the program holds (libmdbx's own memory aside, which it bounds itself), for the measurements, and how
/// often it asks for memory.
struct Counted;
static HELD: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    /// The times this thread asked for memory: a row read asks a few times.
    static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
fn more(n: usize) {
    let _ = ASKED.try_with(|a| a.set(a.get() + 1));
    let now = HELD.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        more(l.size());
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HELD.fetch_sub(l.size(), Ordering::Relaxed);
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        HELD.fetch_sub(l.size(), Ordering::Relaxed);
        more(n);
        System.realloc(p, l, n)
    }
}
#[global_allocator]
static ALLOC: Counted = Counted;

fn push(v: &[u8]) -> Vec<u8> {
    let mut s = Vec::new();
    match v.len() {
        0 => s.push(0),
        1..=75 => s.push(v.len() as u8),
        _ => s.extend([0x4c, v.len() as u8]),
    }
    s.extend_from_slice(v);
    s
}

fn p2pkh(n: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], vec![n; 20], vec![0x88, 0xac]].concat()
}

const BURN: &[u8] = &[0x6a, 0x04, b'b', b'u', b'r', b'n'];

fn tx_bytes(ins: &[(Hash256, u32, Vec<u8>, Option<Vec<u8>>)], outs: &[(u64, Vec<u8>)], segwit: bool) -> Tx {
    let mut o = 2i32.to_le_bytes().to_vec();
    if segwit {
        o.extend([0, 1]);
    }
    write_varint(&mut o, ins.len() as u64);
    for (prev, vout, sig, _) in ins {
        o.extend_from_slice(&prev.0);
        o.extend_from_slice(&vout.to_le_bytes());
        write_varint(&mut o, sig.len() as u64);
        o.extend_from_slice(sig);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    }
    write_varint(&mut o, outs.len() as u64);
    for (v, s) in outs {
        o.extend_from_slice(&v.to_le_bytes());
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(s);
    }
    if segwit {
        for (_, _, _, script) in ins {
            let items: Vec<Vec<u8>> = match script {
                Some(s) => vec![s.clone(), vec![0xc0; 33]],
                None => vec![vec![1; 64]],
            };
            write_varint(&mut o, items.len() as u64);
            for i in items {
                write_varint(&mut o, i.len() as u64);
                o.extend(i);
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

/// A coin the tests spend: where it is and its value.
type Coin = (Hash256, u32, u64);

struct Chain {
    p: &'static ChainParams,
    blocks: Vec<Block>,
    taproot: bool,
}

const SUBSIDY: u64 = 5_000_000_000;

impl Chain {
    fn new(taproot: bool, tag: u64) -> Chain {
        let g = block(Hash256::ZERO, vec![Self::coinbase(&[50 + tag], 0)], 1);
        let mut p: ChainParams = if taproot { LITECOIN_MAIN.clone() } else { DIGIBYTE_MAIN.clone() };
        p.net = if taproot { "ltcreg" } else { "wjk" };
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        if !taproot {
            p.format = arcade_chain::params::PEPECOIN_TEST.format;
        }
        Chain { p: Box::leak(Box::new(p)), blocks: vec![g], taproot }
    }

    fn coinbase(outs: &[u64], nonce: u32) -> Tx {
        let sig = [vec![4], nonce.to_le_bytes().to_vec()].concat();
        let outs: Vec<_> = outs.iter().enumerate().map(|(i, v)| (*v, p2pkh(i as u8))).collect();
        tx_bytes(&[(Hash256::ZERO, u32::MAX, sig, None)], &outs, false)
    }

    /// A block whose coinbase pays `cb`; its coinbase.
    fn add_cb(&mut self, cb: &[u64], txs: Vec<Tx>) -> Tx {
        let n = self.blocks.len() as u32;
        let coin = Self::coinbase(cb, 1000 + n);
        let mut all = vec![coin.clone()];
        all.extend(txs);
        self.blocks.push(block(self.blocks.last().unwrap().hash(), all, n + 1));
        coin
    }

    fn add(&mut self, txs: Vec<Tx>) -> Tx {
        self.add_cb(&[SUBSIDY, 100_000_000], txs)
    }

    /// A plain spend.
    fn spend(&self, ins: &[Coin], outs: &[(u64, Vec<u8>)]) -> Tx {
        let sig = if self.taproot { Vec::new() } else { [push(&[0x30; 71]), push(&[2; 33])].concat() };
        let ins: Vec<_> = ins.iter().map(|c| (c.0, c.1, sig.clone(), None)).collect();
        tx_bytes(&ins, outs, self.taproot)
    }
}

/// A Taproot envelope without key or content: a pointer (when one is given), a content type and body (when given).
fn env(pointer: Option<u64>, body: Option<&[u8]>, parent: Option<&[u8]>) -> Vec<u8> {
    let mut s = vec![0x00, 0x63, 3, b'o', b'r', b'd'];
    if let Some(p) = pointer {
        let b = p.to_le_bytes();
        let n = 8 - b.iter().rev().take_while(|x| **x == 0).count();
        s.extend(push(&[2]));
        s.extend(push(&b[..n.max(1)]));
    }
    if let Some(p) = parent {
        s.extend(push(&[3]));
        s.extend(push(p));
    }
    if let Some(b) = body {
        s.extend(push(&[1]));
        s.extend(push(b"text/plain"));
        s.extend(push(&[]));
        s.extend(push(b));
    }
    s.push(0x68);
    s
}

/// `n` inscriptions on one coin, `step` units apart, made by one transaction from `coin`.
fn many(coin: Coin, n: u64, step: u64) -> Tx {
    let script: Vec<u8> = (0..n).flat_map(|i| env(Some(i * step), (i % 7 == 0).then_some(&b"seven"[..]), None)).collect();
    tx_bytes(&[(coin.0, coin.1, Vec::new(), Some(script))], &[(coin.2, p2pkh(1))], true)
}

fn open(ch: &Chain, riders: &[&str]) -> (tempfile::TempDir, ChainDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let mut ix = OrdIndexer::new(riders);
    ix.packs_from = Some(0);
    ix.member_page = 97;
    db.add_indexer(ch.p.chain_no, Arc::new(ix)).unwrap();
    (dir, db)
}

const RIDERS: &[&str] = &["names", "maps", "tokens"];

/// The index's tables and the chain's own (the undo records aside), every row.
fn rows(db: &ChainDb) -> Vec<(String, Vec<(Vec<u8>, Vec<u8>)>)> {
    let mut t = OrdIndexer::new(RIDERS).tables_named();
    t.extend([s::OUTPUTS, s::SPENDS, s::BY_SCRIPT, s::SCRIPT_HIST, s::TXS, s::HEIGHT, s::JOURNAL].map(String::from));
    t.into_iter().map(|n| (n.clone(), db.scan_all(&n).unwrap())).collect()
}

/// A hash of the index's rows, and one of every journal record, height by height.
fn hashes(db: &ChainDb, ch: &Chain) -> (String, String) {
    let mut h = Sha256::new();
    for t in OrdIndexer::new(RIDERS).tables_named() {
        for (k, v) in db.scan_all(&t).unwrap() {
            h.update(t.as_bytes());
            h.update((k.len() as u32).to_le_bytes());
            h.update(k);
            h.update((v.len() as u32).to_le_bytes());
            h.update(v);
        }
    }
    let mut j = Sha256::new();
    for f in [1u8, 5, 6, 7, 15] {
        for b in 0..ch.blocks.len() as u32 {
            let r = db.journal(ch.p.chain_no, f, b).unwrap().unwrap_or_default();
            j.update([f]);
            j.update((r.len() as u32).to_le_bytes());
            j.update(r);
        }
    }
    (hex::encode(&h.finalize()[..8]), hex::encode(&j.finalize()[..8]))
}

fn undo_bytes(db: &ChainDb) -> (usize, usize) {
    let v = db.scan_all(UNDO).unwrap();
    (v.len(), v.iter().map(|x| x.1.len()).sum())
}

/// A small generator (the same numbers every run).
struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n.max(1)
    }
}

/// `steps` spends, each of one to three of `coins` into one to eight outputs (some of no value, some burns), with
/// what is left going to the fee now and then; a few in every block.
fn shuffle(ch: &mut Chain, mut coins: Vec<Coin>, steps: usize, seed: u64) {
    let mut r = Rng(seed);
    let mut left = steps;
    while left > 0 {
        let mut txs = Vec::new();
        for _ in 0..(1 + r.next(6)).min(left as u64) {
            left -= 1;
            let take = (1 + r.next(3) as usize).min(coins.len());
            let ins: Vec<Coin> = (0..take).map(|_| coins.remove(r.next(coins.len() as u64) as usize)).collect();
            let total: u64 = ins.iter().map(|c| c.2).sum();
            let n = 1 + r.next(8);
            let mut room = total - if r.next(4) == 0 { r.next(total / 10) } else { 0 };
            let mut outs = Vec::new();
            for i in 0..n {
                let v = if i + 1 == n { room } else if r.next(9) == 0 { 0 } else { r.next(room / 2 + 1) };
                room -= v;
                outs.push((v, if ch.taproot && r.next(12) == 0 { BURN.to_vec() } else { p2pkh(r.next(250) as u8) }));
            }
            let t = ch.spend(&ins, &outs);
            for (i, (v, s)) in outs.iter().enumerate() {
                if *v > 0 && s[0] != 0x6a {
                    coins.push((t.txid, i as u32, *v));
                }
            }
            txs.push(t);
        }
        ch.add(txs);
        if coins.is_empty() {
            return;
        }
    }
}

/// Taproot: 999 inscriptions on a coin moved 40 times in one block, twice over; 6,000 in packs split and merged at
/// random; children with parents; a pack burned whole.
fn taproot_story() -> Chain {
    let mut ch = Chain::new(true, 0);
    let cb = ch.add_cb(&[SUBSIDY, 999_000, 3_000_000, 3_000_000, 500_000, 1_500_000], vec![]);
    let c = |i: u32| (cb.txid, i, cb.outputs[i as usize].value);
    let (a, b, d, e) = (many(c(1), 999, 1_000), many(c(2), 3_000, 1_000), many(c(3), 3_000, 1_000), many(c(5), 1_500, 1_000));
    // Children that name their parent (moved in the same transaction), some twice, some a stranger.
    let parent = [&b.txid.0[..], &[5]].concat();
    let kids: Vec<u8> = (0..300u64).flat_map(|i| env(Some(i), None, Some(if i % 3 == 0 { &a.txid.0[..] } else { &parent }))).collect();
    let kid = tx_bytes(&[(cb.txid, 4, vec![], Some(kids)), (b.txid, 0, vec![], None)], &[(3_500_000, p2pkh(9))], true);
    ch.add(vec![a.clone(), b, d.clone(), e.clone()]);
    ch.add(vec![kid.clone()]);
    let mut at: Coin = (a.txid, 0, 999_000);
    for _ in 0..2 {
        let mut txs = Vec::new();
        for i in 0..40 {
            let t = ch.spend(&[at], &[(999_000, p2pkh(i))]);
            at = (t.txid, 0, 999_000);
            txs.push(t);
        }
        ch.add(txs);
    }
    let packed = ch.spend(&[(e.txid, 0, 1_500_000)], &[(1_500_000, p2pkh(3))]);
    let burned = ch.spend(&[(packed.txid, 0, 1_500_000)], &[(1_500_000, BURN.to_vec())]);
    ch.add(vec![packed]);
    ch.add(vec![burned]);
    shuffle(&mut ch, vec![at, (kid.txid, 0, 3_500_000), (d.txid, 0, 3_000_000)], 120, 0x9e3779b97f4a7c15);
    ch
}

/// scriptSig ord: 2,300 inscriptions gathered on two coins, split and merged at random, some to the fee.
fn scriptsig_story() -> Chain {
    let mut ch = Chain::new(false, 1);
    let cb = ch.add_cb(&vec![1_000; 2_300], vec![]);
    let made: Vec<Tx> = (0..2_300u32)
        .map(|i| {
            let sig = [push(b"ord"), vec![0x51], push(b"text/plain"), push(&[]), push(format!("{i}").as_bytes())].concat();
            tx_bytes(&[(cb.txid, i, sig, None)], &[(1_000, p2pkh(2))], false)
        })
        .collect();
    ch.add(made.clone());
    let coins: Vec<Coin> = made.iter().map(|t| (t.txid, 0, 1_000)).collect();
    let (a, b) = (ch.spend(&coins[..1_200], &[(1_200_000, p2pkh(3))]), ch.spend(&coins[1_200..], &[(1_100_000, p2pkh(4))]));
    ch.add(vec![a.clone(), b.clone()]);
    shuffle(&mut ch, vec![(a.txid, 0, 1_200_000), (b.txid, 0, 1_100_000)], 120, 0x1234567);
    ch
}

/// Connect block by block, then take every block back to the first, each step leaving exactly the rows there were
/// before it, and connect again.
fn there_and_back(ch: &Chain, db: &ChainDb) {
    let c = ch.p.chain_no;
    let mut were = Vec::new();
    for b in &ch.blocks {
        were.push(rows(db));
        db.connect_blocks_checked(ch.p, std::slice::from_ref(b), false).unwrap();
    }
    let end = hashes(db, ch);
    for h in (1..ch.blocks.len()).rev() {
        db.disconnect_tip(c).unwrap();
        for ((t, got), (_, want)) in rows(db).iter().zip(&were[h]) {
            assert!(got == want, "block {h} taken back: {t} isn't as it was");
        }
    }
    assert_eq!(undo_bytes(db), (0, 0), "no undo record is left");
    db.connect_blocks_checked(ch.p, &ch.blocks[1..], false).unwrap();
    assert_eq!(hashes(db, ch), end, "read again");
}

/// Each story's rows and journals ([`hashes`]) as the code before wrote them.
const TAPROOT: (&str, &str) = ("38bcc586ff1e39ca", "06c7cfcc64a5491d");
const SCRIPTSIG: (&str, &str) = ("aae2ea7c0e9f787a", "b6f8e5d97fe76677");

/// A story with its records whole, and in parts of about 20 KB: the rows and journals are the ones written down, no
/// record's row is much longer than a part, every pack's row counts its members, and the blocks come off again.
fn told_the_same(ch: &Chain, want: (&str, &str)) {
    let c = ch.p.chain_no;
    for part in [None, Some(20_000)] {
        let (_d, db) = open(ch, RIDERS);
        if let Some(p) = part {
            db.set_undo_part(p);
        }
        there_and_back(ch, &db);
        let got = hashes(&db, ch);
        assert_eq!((got.0.as_str(), got.1.as_str()), want, "the rows, the journals");
        assert!(db.scan_all(TOUCHED).unwrap().is_empty());
        let packs = db.scan_all(ordpack::PACK).unwrap();
        assert!(!packs.is_empty());
        for (k, v) in packs {
            let pk = ordpack::Pack::decode(&v).unwrap();
            let rels: Vec<u64> = db.store(c).read(|r| r.scan_prefix(ordpack::MEMBER, &k)).unwrap().iter().map(|m| ordpack::member_of(&m.0).unwrap().0).collect();
            assert_eq!(rels.len() as u64, pk.count);
            assert!(rels.first() >= Some(&pk.lo) && rels.last() <= Some(&pk.hi));
        }
        for t in [UNDO, JOURNAL] {
            let long = db.scan_all(t).unwrap().iter().map(|r| r.1.len()).max().unwrap();
            assert!(if part.is_some() { long < 25_000 } else { long > 100_000 }, "{t}: a row of {long} bytes");
        }
        // Moved to the journal files the records are the same, and leave no part behind.
        let j = |f: u8| (0..ch.blocks.len() as u32).map(|h| db.journal(c, f, h).unwrap()).collect::<Vec<_>>();
        let were = j(1);
        while db.move_settled_journals(c, 1, ch.blocks.len() as u32, 1_000).unwrap().0 > 0 {}
        assert!(j(1) == were);
        assert!(db.scan_all(JOURNAL).unwrap().iter().all(|r| r.0[2] != 1));
    }
}

#[test]
fn a_taproot_story_of_big_blocks_keeps_its_rows_and_goes_back() {
    told_the_same(&taproot_story(), TAPROOT);
}

#[test]
fn a_scriptsig_story_of_big_blocks_keeps_its_rows_and_goes_back() {
    told_the_same(&scriptsig_story(), SCRIPTSIG);
}

/// Splitting one inscription off a pack doesn't read the pack: 100 such splits of a pack of 10,000 in one block. Counted
/// by the memory asked for, which each row read does.
#[test]
fn a_split_reads_what_leaves_the_pack() {
    let ch = peeled(10_000, 100, 2);
    let (_d, db) = open(&ch, &[]);
    let n = ch.blocks.len();
    db.connect_blocks_checked(ch.p, &ch.blocks[..n - 1], false).unwrap();
    let before = ASKED.get();
    db.connect_blocks_checked(ch.p, &ch.blocks[n - 1..], false).unwrap();
    let asked = ASKED.get() - before;
    assert!(asked < 500_000, "{asked}");
    let packs = db.scan_all(ordpack::PACK).unwrap();
    assert_eq!(ordpack::Pack::decode(&packs[0].1).unwrap().count, 9_900);
}

/// Whether the parents an inscription names are in its transaction is asked of a set: 60,000 envelopes that each name one
/// take about as long as 60,000 that name none.
#[test]
fn naming_parents_costs_little_more_than_naming_none() {
    let took = |named: bool| {
        let ch = envelopes(60_000, named);
        let (_d, db) = open(&ch, &[]);
        let t = Instant::now();
        db.connect_blocks_checked(ch.p, &ch.blocks, false).unwrap();
        t.elapsed()
    };
    let none = took(false);
    // A busy machine gets a second and a third try.
    assert!((0..3).any(|_| took(true) < none * 3));
}

// ---------------- measurements ----------------

/// Connect the last block of `ch` alone: seconds, the most memory held meanwhile, its undo record and its journal.
fn measured(what: &str, ch: &Chain, db: &ChainDb, per: u64) {
    let c = ch.p.chain_no;
    let n = ch.blocks.len();
    db.connect_blocks_checked(ch.p, &ch.blocks[..n - 1], false).unwrap();
    let before = undo_bytes(db).1;
    let base = HELD.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let t = Instant::now();
    db.connect_blocks_checked(ch.p, &ch.blocks[n - 1..], false).unwrap();
    let took = t.elapsed().as_secs_f64();
    let peak = PEAK.load(Ordering::Relaxed) - base;
    let undo = undo_bytes(db).1 - before;
    let j = db.journal(c, 1, n as u32 - 1).unwrap().unwrap().len();
    let t = Instant::now();
    db.disconnect_tip(c).unwrap();
    println!(
        "MEASURE {what}: {took:.2}s, peak {} MB, undo {undo} ({} each), journal {j} ({} each), back in {:.2}s",
        peak >> 20,
        undo as u64 / per,
        j as u64 / per,
        t.elapsed().as_secs_f64()
    );
}

fn moves(n: u64) -> Chain {
    let mut ch = Chain::new(true, 2);
    let cb = ch.add_cb(&[SUBSIDY, 999_000], vec![]);
    let a = many((cb.txid, 1, 999_000), 999, 1_000);
    ch.add(vec![a.clone()]);
    let mut at: Coin = (a.txid, 0, 999_000);
    let txs = (0..n)
        .map(|i| {
            let t = ch.spend(&[at], &[(999_000, p2pkh(i as u8))]);
            at = (t.txid, 0, 999_000);
            t
        })
        .collect();
    ch.add(txs);
    ch
}

/// A pack of `n`, `then` in the last block.
fn packed(n: u64, then: impl FnOnce(&Chain, Coin) -> Vec<Tx>) -> Chain {
    let mut ch = Chain::new(true, 3);
    let cb = ch.add_cb(&[SUBSIDY, n * 1_000], vec![]);
    let a = many((cb.txid, 1, n * 1_000), n, 1_000);
    ch.add(vec![a.clone()]);
    let t = ch.spend(&[(a.txid, 0, n * 1_000)], &[(n * 1_000, p2pkh(1))]);
    ch.add(vec![t.clone()]);
    let txs = then(&ch, (t.txid, 0, n * 1_000));
    ch.add(txs);
    ch
}

/// `n` envelopes with nothing in them in one transaction; `named`: each names a parent that isn't there.
fn envelopes(n: u64, named: bool) -> Chain {
    let mut ch = Chain::new(true, 4);
    let cb = ch.add_cb(&[SUBSIDY, 10_000], vec![]);
    let parent = |i: u64| [&[7u8; 32][..], &(i as u32).to_le_bytes()].concat();
    let script: Vec<u8> = (0..n).flat_map(|i| env(None, None, named.then(|| parent(i)).as_deref())).collect();
    ch.add(vec![tx_bytes(&[(cb.txid, 1, vec![], Some(script))], &[(10_000, p2pkh(1))], true)]);
    ch
}

/// A pack of `n` whose first member is split off `splits` times in the last block, each time by a transaction of
/// `outs` outputs (those between the first and the last are for nothing).
fn peeled(n: u64, splits: u64, outs: usize) -> Chain {
    packed(n, |ch, mut c| {
        (0..splits)
            .map(|_| {
                let mut o = vec![(1_000, p2pkh(5))];
                o.extend(vec![(0, p2pkh(6)); outs - 2]);
                o.push((c.2 - 1_000, p2pkh(7)));
                let t = ch.spend(&[c], &o);
                c = (t.txid, o.len() as u32 - 1, c.2 - 1_000);
                t
            })
            .collect()
    })
}

#[test]
#[ignore]
fn measure_moves() {
    for n in [100u64, 400] {
        let ch = moves(n);
        let (_d, db) = open(&ch, &[]);
        measured(&format!("{n} moves of a coin of 999"), &ch, &db, n);
    }
}

#[test]
#[ignore]
fn measure_burn() {
    for n in [50_000u64, 200_000] {
        let ch = packed(n, |ch, c| vec![ch.spend(&[c], &[(c.2, BURN.to_vec())])]);
        let (_d, db) = open(&ch, &[]);
        measured(&format!("a pack of {n} burned"), &ch, &db, n);
    }
}

#[test]
#[ignore]
fn measure_splits() {
    for (n, splits, outs) in [(100_000u64, 1u64, 2usize), (100_000, 10, 2), (400_000, 1, 2), (400_000, 10, 2), (100_000, 1, 10_000)] {
        let ch = peeled(n, splits, outs);
        let (_d, db) = {
            let dir = tempfile::tempdir().unwrap();
            let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
            let mut ix = OrdIndexer::new(&[]);
            ix.packs_from = Some(0);
            db.add_indexer(ch.p.chain_no, Arc::new(ix)).unwrap();
            (dir, db)
        };
        measured(&format!("a pack of {n} split {splits} times, {outs} outputs"), &ch, &db, splits);
    }
}

#[test]
#[ignore]
fn measure_empty() {
    for n in [50_000u64, 200_000] {
        let ch = envelopes(n, false);
        let (_d, db) = open(&ch, &[]);
        measured(&format!("{n} empty envelopes"), &ch, &db, n);
    }
}

#[test]
#[ignore]
fn measure_parents() {
    for n in [10_000u64, 20_000] {
        let ch = envelopes(n, true);
        let (_d, db) = open(&ch, &[]);
        measured(&format!("{n} envelopes naming a parent that isn't there"), &ch, &db, n);
    }
}
