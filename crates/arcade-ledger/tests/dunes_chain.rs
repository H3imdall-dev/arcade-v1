//! The dunes index (docs/DUNES.md) on a made-up Dogecoin-shaped chain: etchings (named and
//! reserved), premines, mints, transfers with a pointer, a cenotaph, a plain spend, a burn to an
//! OP_RETURN output, an etching in a coinbase; walked, then built in bulk from the stored blocks
//! (arcade_chaindb::ixbulk) with every table, journal record and state row byte for byte the walk's; and a
//! reorg undone.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, OutPoint, Tx};
use arcade_chaindb::ixbulk::{Plan, Ran};
use arcade_chaindb::journal::DUNES;
use arcade_chaindb::{BlockCtx, Bulk, ChainDb, Indexer, SparseCtx};
use arcade_ledger::dunes::{self, DunesIndexer};
use arcade_store::TableDef;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

fn p2pkh(n: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], vec![n; 20], vec![0x88, 0xac]].concat()
}

fn coinbase(outs: &[u64], nonce: u32) -> Tx {
    let outs: Vec<(u64, Vec<u8>)> = outs.iter().enumerate().map(|(i, v)| (*v, p2pkh((nonce as u8).wrapping_mul(16).wrapping_add(i as u8)))).collect();
    coinbase_to(&outs, nonce)
}

/// A coinbase with these outputs (value, script).
fn coinbase_to(outs: &[(u64, Vec<u8>)], nonce: u32) -> Tx {
    let mut o = 1i32.to_le_bytes().to_vec();
    write_varint(&mut o, 1);
    o.extend_from_slice(&[0; 32]);
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, 4);
    o.extend_from_slice(&nonce.to_le_bytes());
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, outs.len() as u64);
    for (v, s) in outs {
        o.extend_from_slice(&v.to_le_bytes());
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(s);
    }
    o.extend_from_slice(&0u32.to_le_bytes());
    Tx::parse(&o).unwrap()
}

/// Inputs (coin, vout), outputs (value, script).
fn txn(ins: &[(Hash256, u32)], outs: &[(u64, Vec<u8>)]) -> Tx {
    let mut o = 1i32.to_le_bytes().to_vec();
    write_varint(&mut o, ins.len() as u64);
    for (prev, vout) in ins {
        o.extend_from_slice(&prev.0);
        o.extend_from_slice(&vout.to_le_bytes());
        let sig = [vec![71], vec![0x30; 71], vec![33], vec![2; 33]].concat();
        write_varint(&mut o, sig.len() as u64);
        o.extend_from_slice(&sig);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    }
    write_varint(&mut o, outs.len() as u64);
    for (v, s) in outs {
        o.extend_from_slice(&v.to_le_bytes());
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(s);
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

/// A dunestone script from integers (tag, value, ...; 0 then edicts).
fn stone(ints: &[u128]) -> Vec<u8> {
    let mut data = Vec::new();
    for n in ints {
        dunes::varint_put(*n, &mut data);
    }
    let mut s = vec![0x6a, 1, b'D'];
    assert!(data.len() <= 75);
    s.push(data.len() as u8);
    s.extend(data);
    s
}

/// The dunes index as it is, from height 1 of the test chain (Dogecoin's starts at 5,084,000).
struct FromOne;
impl Indexer for FromOne {
    fn name(&self) -> &'static str {
        DunesIndexer.name()
    }
    fn tables(&self) -> Vec<TableDef> {
        DunesIndexer.tables()
    }
    fn start_height(&self, _: &ChainParams) -> u32 {
        1
    }
    fn connect(&self, ctx: &BlockCtx) -> arcade_store::Result<()> {
        DunesIndexer.connect(ctx)
    }
    fn journals(&self) -> Vec<(u8, Vec<&'static str>)> {
        DunesIndexer.journals()
    }
    fn bulk(&self) -> Option<&dyn Bulk> {
        Some(self)
    }
}
impl Bulk for FromOne {
    fn candidate(&self, p: &ChainParams, tx: &Tx) -> bool {
        Bulk::candidate(&DunesIndexer, p, tx)
    }
    fn live_table(&self) -> &'static str {
        DunesIndexer.live_table()
    }
    fn slim(&self, p: &ChainParams) -> bool {
        DunesIndexer.slim(p)
    }
    fn coinbase(&self, p: &ChainParams) -> bool {
        DunesIndexer.coinbase(p)
    }
    fn connect_sparse(&self, ctx: &SparseCtx) -> arcade_store::Result<()> {
        DunesIndexer.connect_sparse(ctx)
    }
}

struct Chain {
    p: &'static ChainParams,
    blocks: Vec<Block>,
    /// The ids: A (named, with terms), B (reserved name), C (etched by a coinbase, reserved name).
    a: u128,
    b: u128,
    c: u128,
    /// The coin holding the recipient's 300 A after the transfer (spent later in the reorg test).
    late_coin: (Hash256, u32),
}

impl Chain {
    fn add(&mut self, txs: Vec<Tx>) {
        let n = self.blocks.len() as u32;
        self.add_under(coinbase(&[5_000_000_000], 1000 + n), txs);
    }
    /// A block with this coinbase.
    fn add_under(&mut self, cb: Tx, txs: Vec<Tx>) {
        let n = self.blocks.len() as u32;
        let mut all = vec![cb];
        all.extend(txs);
        self.blocks.push(block(self.blocks.last().unwrap().hash(), all, 1_700_000_000 + n));
    }
    fn empty(&mut self, n: usize) {
        for _ in 0..n {
            self.add(vec![]);
        }
    }
}

const FLAGS: u128 = 2;
const DUNE: u128 = 4;
const LIMIT: u128 = 6;
const POINTER: u128 = 12;
const CAP: u128 = 20;
const PREMINE: u128 = 22;
const DIV: u128 = 1;
const SYM: u128 = 5;
const CLAIM: u128 = dunes::CLAIM_BIT;

fn chain() -> Chain {
    let g = block(Hash256::ZERO, vec![coinbase(&[50], 0)], 1);
    let mut p: ChainParams = DIGIBYTE_MAIN.clone();
    p.net = "doge";
    p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let cb = coinbase(&[100_000_000; 16], 1);
    let prev = g.hash();
    let mut ch = Chain { p, blocks: vec![g, block(prev, vec![cb.clone()], 2)], a: 0, b: 0, c: 0, late_coin: (Hash256::ZERO, 0) };
    let coin = |i: u32| (cb.txid, i);
    let name = dunes::name_value("DUNESTESTINGAB").unwrap();
    let (o1, o2, o3) = (p2pkh(0xa1), p2pkh(0xa2), p2pkh(0xa3));
    // 2: A etched (named, divisibility 2, symbol, cap 3 mints of 50, premine 1000 to output 1); B unnamed, premine 5.
    let ea = txn(&[coin(0)], &[(0, stone(&[FLAGS, 3, DUNE, name, DIV, 2, SYM, 'Ð' as u128, CAP, 3, LIMIT, 50, PREMINE, 1000])), (100_000, o1.clone())]);
    let eb = txn(&[coin(1)], &[(0, stone(&[FLAGS, 1, PREMINE, 5])), (100_000, o1.clone())]);
    // The same name again in the same block: taken, no dune.
    let dup = txn(&[coin(2)], &[(0, stone(&[FLAGS, 1, DUNE, name])), (100_000, o1.clone())]);
    ch.add(vec![ea.clone(), eb.clone(), dup]);
    let a = (2u128 << 16) | 1;
    let b = (2u128 << 16) | 2;
    ch.a = a;
    ch.b = b;
    // 3: four mints of A (cap 3: the fourth mints nothing); one claims B (no terms: nothing).
    let mint = |i: u32| txn(&[coin(i)], &[(0, stone(&[0, a | CLAIM, 0, 1])), (100_000, o2.clone())]);
    let m1 = mint(3);
    let m4 = mint(6);
    let mb = txn(&[coin(7)], &[(0, stone(&[0, b | CLAIM, 0, 1])), (100_000, o2.clone())]);
    ch.add(vec![m1.clone(), mint(4), mint(5), m4, mb]);
    ch.empty(2);
    // 6: A's premine coin with B's: 300 A to output 2, the rest (700 A, 5 B) to the pointer (output 1).
    let send = txn(&[(ea.txid, 1), (eb.txid, 1)], &[(0, stone(&[POINTER, 1, 0, a, 300, 2])), (100_000, o1.clone()), (100_000, o3.clone())]);
    ch.add(vec![send.clone()]);
    // 7: a cenotaph spending a mint's coin (its 50 A burn); a plain spend of the change (all to output 0).
    let ceno = txn(&[(m1.txid, 1)], &[(0, stone(&[24, 1])), (90_000, o2.clone())]);
    let plain = txn(&[(send.txid, 1)], &[(90_000, o2.clone()), (5_000, o1.clone())]);
    ch.add(vec![ceno, plain.clone()]);
    // 8: 100 A to the OP_RETURN output (burned), the rest to output 1; and a split edict (skipped).
    let burn = txn(&[(plain.txid, 0)], &[(0, stone(&[0, a, 100, 0])), (80_000, o3.clone())]);
    ch.add(vec![burn.clone()]);
    let split = txn(&[(burn.txid, 1)], &[(0, stone(&[0, a, 0, 3])), (30_000, o1.clone()), (30_000, o2.clone())]);
    ch.add(vec![split]);
    // 10: the coinbase etches C (no name: the second reserved one; premine 7 to its output 1). The reference reads
    // every transaction of a block, so C is dune number 2 and the last block's etching is number 3 with the third
    // reserved name: a build that never saw the coinbase would number and name both differently.
    let n = ch.blocks.len() as u32;
    let cb_etch = coinbase_to(&[(0, stone(&[FLAGS, 1, PREMINE, 7])), (5_000_000_000, p2pkh(0xc1))], 1000 + n);
    assert!(cb_etch.is_coinbase() && dunes::candidate(&cb_etch));
    ch.c = (n as u128) << 16;
    ch.add_under(cb_etch.clone(), vec![]);
    ch.empty(117);
    // Near and above the settled height: a transfer for the walk that follows a build.
    ch.late_coin = (send.txid, 2);
    let late = txn(&[(send.txid, 2)], &[(0, stone(&[0, a, 100, 2])), (50_000, o1.clone()), (40_000, o2.clone())]);
    // And 3 of the coinbase's C sent on by an edict, the other 4 by default to the first output that isn't an OP_RETURN.
    let c_send = txn(&[(cb_etch.txid, 1)], &[(0, stone(&[0, ch.c, 3, 2])), (60_000, o1.clone()), (60_000, o2.clone())]);
    ch.add(vec![late, c_send]);
    ch.empty(500);
    let last = txn(&[coin(8)], &[(0, stone(&[FLAGS, 1])), (100_000, o3)]);
    ch.add(vec![last]);
    ch.empty(560);
    ch
}

/// Every dunes journal record as `ChainDb::journal` answers it, height by height, keyed as the table keys them: the
/// walk's are table rows, a bulk build's settled ones are in the journal files (arcade_chaindb::jfiles).
fn journals(db: &ChainDb) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut chains: Vec<u16> = db.scan_all("core.v1.state").unwrap().iter().map(|(k, _)| u16::from_be_bytes([k[0], k[1]])).collect();
    chains.dedup();
    let mut out = Vec::new();
    for c in chains {
        let tip = db.tip(c).unwrap().map(|t| t.height).unwrap_or(0);
        for h in 0..=tip {
            if let Some(v) = db.journal(c, DUNES, h).unwrap() {
                let mut k = c.to_be_bytes().to_vec();
                k.push(DUNES);
                k.extend_from_slice(&h.to_be_bytes());
                out.push((k, v));
            }
        }
    }
    out
}

fn index_rows(db: &ChainDb) -> Vec<(String, Vec<(Vec<u8>, Vec<u8>)>)> {
    let mut out = Vec::new();
    for t in dunes::TABLES {
        out.push((t.to_string(), db.scan_all(t).unwrap()));
    }
    out.push(("core.v1.journal".into(), journals(db)));
    let state: Vec<_> = db
        .scan_all("core.v1.state")
        .unwrap()
        .into_iter()
        .filter(|(k, _)| {
            let name = String::from_utf8_lossy(&k[2..]).into_owned();
            name.starts_with("ix:") || name.starts_with("journal_from:")
        })
        .collect();
    out.push(("state".into(), state));
    out
}

fn same(got: &[(String, Vec<(Vec<u8>, Vec<u8>)>)], want: &[(String, Vec<(Vec<u8>, Vec<u8>)>)], what: &str) {
    for ((t, g), (_, w)) in got.iter().zip(want) {
        assert_eq!(g.len(), w.len(), "{what}: {t} has {} rows, the walk's {}", g.len(), w.len());
        for (a, b) in g.iter().zip(w) {
            assert_eq!(a, b, "{what}: a row of {t} differs");
        }
    }
}

/// Every dune's counts (`dune.v2.stat`) are the rows they count: its coins in `hold`, its rows in `by_dune`.
fn counts_are_the_rows(db: &ChainDb, what: &str) {
    let mut rows: std::collections::BTreeMap<(u16, u128), (u64, u64)> = Default::default();
    let key = |k: &[u8]| (u16::from_be_bytes([k[0], k[1]]), u128::from_be_bytes(k[2..18].try_into().unwrap()));
    for (k, _) in db.scan_all(dunes::HOLD).unwrap() {
        rows.entry(key(&k)).or_default().0 += 1;
    }
    for (k, _) in db.scan_all(dunes::BY_DUNE).unwrap() {
        rows.entry(key(&k)).or_default().1 += 1;
    }
    for (k, _) in db.scan_all(dunes::META).unwrap() {
        rows.entry(key(&k)).or_default();
    }
    for ((c, id), (holders, events)) in rows {
        assert_eq!((dunes::holder_count(db, c, id), dunes::event_count(db, c, id)), (holders, events), "{what}: the counts of {}", dunes::id_text(id));
    }
    // A by_dune row for every event but a cenotaph's (which is no dune's).
    let evs = db.scan_all(dunes::EV).unwrap();
    assert_eq!(db.scan_all(dunes::BY_DUNE).unwrap().len(), evs.iter().filter(|(_, v)| v[0] != dunes::EV_CENOTAPH).count(), "{what}: a by_dune row per event of a dune");
}

/// What the walk's readers answer: a dune's activity (only what an edict placed, mints, etchings and burns), its
/// counts, and the pages of both.
fn activity_and_counts(db: &ChainDb, ch: &Chain) {
    let c = ch.p.chain_no;
    counts_are_the_rows(db, "walk");
    // A: its etching and premine (2), three mints each landing by its edict (6), 300 sent by edict, the cenotaph's
    // burn, the burn to the OP_RETURN, the late 100 by edict. Twelve; and its coins: two mints', the split's, the
    // late transfer's two.
    assert_eq!((dunes::event_count(db, c, ch.a), dunes::holder_count(db, c, ch.a)), (12, 5));
    assert_eq!((dunes::event_count(db, c, ch.b), dunes::holder_count(db, c, ch.b)), (2, 1), "B: etched and premined, then only carried along");
    assert_eq!((dunes::event_count(db, c, ch.c), dunes::holder_count(db, c, ch.c)), (3, 2));
    let (n, evs) = dunes::events(db, c, ch.a, 0, 100).unwrap();
    assert_eq!((n, evs.len()), (12, 12));
    let late = ch.blocks.len() as u64 - 1062;
    assert_eq!((evs[0]["kind"].as_str(), evs[0]["height"].as_u64(), evs[0]["amount"].as_str(), evs[0]["vout"].as_u64()), (Some("transfer"), Some(late), Some("100"), Some(2)));
    assert_eq!((evs[11]["kind"].as_str(), evs[11]["height"].as_u64()), (Some("etch"), Some(2)));
    let kinds: Vec<&str> = evs.iter().rev().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["etch", "transfer", "mint", "transfer", "mint", "transfer", "mint", "transfer", "transfer", "burn", "burn", "transfer"]);
    let place = |e: &serde_json::Value| (e["height"].as_u64().unwrap() as u32, e["tx_index"].as_u64().unwrap() as u32, e["n"].as_u64().unwrap() as u32);
    assert!(evs.windows(2).all(|w| place(&w[0]) > place(&w[1])), "newest first");
    // Balances that only passed through left no event (2026-12-07: version 1 wrote one per dune on the coin):
    // the send's 700 A and 5 B to the pointer, and the plain spend of that coin with both on it.
    let send = dunes::tx_events(db, c, 6, 1);
    assert_eq!(send.len(), 1, "{send:?}");
    assert_eq!((send[0]["kind"].as_str(), send[0]["amount"].as_str(), send[0]["vout"].as_u64()), (Some("transfer"), Some("300"), Some(2)));
    assert!(dunes::tx_events(db, c, 7, 2).is_empty(), "a spend without a dunestone moves balances and writes no event");
    assert_eq!(dunes::tx_events(db, c, 7, 1).iter().map(|e| e["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>(), ["cenotaph", "burn"]);
    // Pages: by offset, and from the last event seen (a seek); an offset past the most skipped answers no rows.
    let (_, page1) = dunes::events(db, c, ch.a, 0, 5).unwrap();
    let (_, page2) = dunes::events(db, c, ch.a, 5, 100).unwrap();
    assert_eq!([page1.clone(), page2.clone()].concat(), evs);
    assert_eq!(dunes::events_before(db, c, ch.a, Some(place(&page1[4])), 100).unwrap(), page2);
    assert_eq!(dunes::events_before(db, c, ch.a, None, 3).unwrap(), evs[..3].to_vec());
    assert!(dunes::events_before(db, c, ch.a, Some(place(&evs[11])), 100).unwrap().is_empty());
    assert_eq!(dunes::events(db, c, ch.a, dunes::MAX_OFFSET + 1, 10).unwrap(), (12, vec![]));
    assert!(dunes::events(db, c, ch.b, 0, 100).unwrap().1.iter().all(|e| e["id"] == dunes::id_text(ch.b)), "only its own");
    let all = dunes::holders(db, ch.p, ch.a, 0, 100).unwrap();
    assert_eq!(all.len(), 5);
    assert_eq!(all.iter().map(|h| h["amount"].as_str().unwrap().parse::<u128>().unwrap()).sum::<u128>(), 1000);
    let first2 = dunes::holders(db, ch.p, ch.a, 0, 2).unwrap();
    assert_eq!([first2.clone(), dunes::holders(db, ch.p, ch.a, 2, 100).unwrap()].concat(), all);
    let seen = OutPoint { txid: Hash256::from_hex(first2[1]["txid"].as_str().unwrap()).unwrap(), vout: first2[1]["vout"].as_u64().unwrap() as u32 };
    assert_eq!(dunes::holders_after(db, ch.p, ch.a, Some(&seen), 100).unwrap(), all[2..].to_vec());
    assert_eq!(dunes::holders_after(db, ch.p, ch.a, None, 100).unwrap(), all);
    assert!(dunes::holders(db, ch.p, ch.a, dunes::MAX_OFFSET + 1, 10).unwrap().is_empty());
    // The list reads each dune's count, newest first (the last etching has no premine: nobody holds it).
    let list = dunes::list(db, c, 0, 10, None);
    assert_eq!(list.iter().map(|d| d["holders"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 2, 1, 5]);
}

#[test]
fn walk_bulk_and_reorg() {
    let ch = chain();
    let c = ch.p.chain_no;

    // The walk.
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    db.add_indexer(c, Arc::new(FromOne)).unwrap();
    db.connect_blocks(ch.p, &ch.blocks).unwrap();
    assert_eq!(db.journal_from(c, DUNES).unwrap(), Some(1), "journals run from the index's start");
    assert_eq!(dunes::count(&db, c), 4, "A, B, the coinbase's C and the last block's reserved etching");
    let ea = dunes::entry(&db, c, ch.a).unwrap();
    assert_eq!(dunes::spaced_name(ea.dune, ea.spacers), "DUNESTESTINGAB");
    assert_eq!((ea.premine, ea.supply, ea.mints, ea.burned), (1000, 150, 3, 150), "premine, 3 mints of 50, 50 + 100 burned");
    assert_eq!(ea.symbol, Some('Ð'));
    let eb = dunes::entry(&db, c, ch.b).unwrap();
    assert_eq!((eb.premine, eb.dune), (5, dunes::RESERVED));
    assert_eq!(dunes::resolve(&db, c, "DUNES•TESTING•AB"), Some(ch.a));
    // The coinbase's etching: position 0 of its block, dune number 2, the second reserved name; its 7 moved on.
    let ec = dunes::entry(&db, c, ch.c).unwrap();
    assert_eq!((ch.c & 0xffff, ec.number, ec.dune, ec.premine), (0, 2, dunes::RESERVED + 1, 7));
    let c_send = &ch.blocks[ch.blocks.len() - 1062].txs[2];
    assert_eq!(dunes::balances_on(&db, c, &OutPoint { txid: c_send.txid, vout: 2 }), vec![(ch.c, 3)]);
    assert_eq!(dunes::balances_on(&db, c, &OutPoint { txid: c_send.txid, vout: 1 }), vec![(ch.c, 4)]);
    let last_id = ((ch.blocks.len() as u128 - 561) << 16) | 1;
    let el = dunes::entry(&db, c, last_id).unwrap();
    assert_eq!((el.number, el.dune), (3, dunes::RESERVED + 2), "numbered and named after the coinbase's");
    // The late transfer: 100 to output 2, 200 by default to the first non-OP_RETURN output.
    let late_tx = &ch.blocks[ch.blocks.len() - 1062].txs[1];
    assert_eq!(dunes::balances_on(&db, c, &OutPoint { txid: late_tx.txid, vout: 2 }), vec![(ch.a, 100)]);
    assert_eq!(dunes::balances_on(&db, c, &OutPoint { txid: late_tx.txid, vout: 1 }), vec![(ch.a, 200)]);
    assert!(!dunes::carries(&db, c, &OutPoint { txid: ch.late_coin.0, vout: ch.late_coin.1 }).unwrap(), "spent");
    // Supply held on coins: premine 1000 + minted 150 - burned 150 = 1000 A.
    let held: u128 = db.scan_all(dunes::HOLD).unwrap().iter().filter(|(k, _)| k[2..18] == ch.a.to_be_bytes()).map(|(_, v)| dunes::varint_decode(v).0).sum();
    assert_eq!(held, 1000);
    activity_and_counts(&db, &ch);
    let want = index_rows(&db);

    // The bulk build from the stored blocks, then the walk for the last blocks: the same rows.
    let dir2 = tempfile::tempdir().unwrap();
    let db2 = ChainDb::open(dir2.path().join("chain.mdbx")).unwrap();
    db2.connect_blocks(ch.p, &ch.blocks).unwrap();
    db2.add_indexer(c, Arc::new(FromOne)).unwrap();
    db2.set_index_init_dir(c, Some(dir2.path().join("indexinit")));
    db2.set_index_init_min(1);
    let settled = ch.blocks.len() as u32 - 1 - 1000;
    assert_eq!(db2.index_init_plan(ch.p, dunes::INDEX, false, false).unwrap(), Plan::Extract { from: 1, to: settled });
    let ran = db2.index_init_run(ch.p, dunes::INDEX, false, false, Duration::from_secs(5), &AtomicBool::new(false), &mut |_| {}).unwrap();
    assert_eq!(ran, Ran::Done { blocks: settled as u64 });
    while db2.backfill(ch.p, dunes::INDEX, 500).unwrap() > 0 {}
    same(&index_rows(&db2), &want, "bulk");
    counts_are_the_rows(&db2, "bulk");
    assert_eq!(dunes::entry(&db2, c, ch.c), Some(ec), "the bulk build read the coinbase's etching");

    // A reorg takes the tip's dunes with it: the chain one block shorter, walked, has the same rows.
    let dir3 = tempfile::tempdir().unwrap();
    let db3 = ChainDb::open(dir3.path().join("chain.mdbx")).unwrap();
    db3.add_indexer(c, Arc::new(FromOne)).unwrap();
    let cut = ch.blocks.len() - 561; // the block with the last etching
    // First a run of blocks undone and done again, a block at a time, every row compared at every step: the two
    // etchings and the one that found its name taken (2), the mints (3), the transfer by edict (6), the cenotaph
    // and the plain spend (7), the burn (8), the skipped split (9) and the coinbase's etching (10).
    let (first, last) = (2usize, 11usize);
    db3.connect_blocks(ch.p, &ch.blocks[..first]).unwrap();
    let mut after = vec![index_rows(&db3)];
    for i in first..=last {
        db3.connect_blocks(ch.p, &ch.blocks[i..i + 1]).unwrap();
        counts_are_the_rows(&db3, "walked up");
        after.push(index_rows(&db3));
    }
    // A by now: etched and premined, three mints landed, 300 sent, 50 and 100 burned; on two mints' coins and the split's.
    assert_eq!((dunes::count(&db3, c), dunes::holder_count(&db3, c, ch.a), dunes::event_count(&db3, c, ch.a)), (3, 4, 11));
    for round in 0..2 {
        for i in (first..=last).rev() {
            db3.disconnect_tip(c).unwrap();
            same(&index_rows(&db3), &after[i - first], &format!("round {round}: block {i} undone"));
            counts_are_the_rows(&db3, "undone");
        }
        assert_eq!(dunes::count(&db3, c), 0);
        assert!(dunes::TABLES.iter().all(|t| db3.scan_all(t).unwrap().is_empty()), "round {round}: every dunes row is gone");
        for i in first..=last {
            db3.connect_blocks(ch.p, &ch.blocks[i..i + 1]).unwrap();
            same(&index_rows(&db3), &after[i - first + 1], &format!("round {round}: block {i} done again"));
        }
    }
    // Part of the run only: back to after the mints, and on again.
    for i in (4..=last).rev() {
        db3.disconnect_tip(c).unwrap();
        same(&index_rows(&db3), &after[i - first], &format!("block {i} undone"));
    }
    assert_eq!((dunes::entry(&db3, c, ch.a).unwrap().mints, dunes::holder_count(&db3, c, ch.a)), (3, 4));
    db3.connect_blocks(ch.p, &ch.blocks[4..cut]).unwrap();
    let before = index_rows(&db3);
    db3.connect_blocks(ch.p, &ch.blocks[cut..cut + 1]).unwrap();
    assert_eq!(dunes::count(&db3, c), 4);
    db3.disconnect_tip(c).unwrap();
    assert_eq!(dunes::count(&db3, c), 3);
    same(&index_rows(&db3), &before, "reorg");
}

/// What a spend of a coin holding many dunes costs (2026-12-07, the review of dune.v1: each spend wrote an event
/// and a by-dune row per dune on the coin, kept for good, so one coin with 100,000 cheap dunes made every
/// 200-byte spend of it 200,000 permanent rows). Now the balances move and nothing else is written: a `hold` row
/// gone and one made per dune, one `out` row gone and one made, no event, no count.
#[test]
fn a_spend_of_a_coin_with_many_dunes_moves_its_balances_and_writes_nothing_else() {
    const K: usize = 60;
    let g = block(Hash256::ZERO, vec![coinbase(&[50], 0)], 1);
    let mut p: ChainParams = DIGIBYTE_MAIN.clone();
    p.net = "doge";
    p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let cb = coinbase(&[100_000_000; K], 1);
    let prev = g.hash();
    let mut ch = Chain { p, blocks: vec![g, block(prev, vec![cb.clone()], 2)], a: 0, b: 0, c: 0, late_coin: (Hash256::ZERO, 0) };
    let to = p2pkh(0xd1);
    // 2: K unnamed dunes, each with a premine of 9 on its own coin.
    let etches: Vec<Tx> = (0..K as u32).map(|i| txn(&[(cb.txid, i)], &[(0, stone(&[FLAGS, 1, PREMINE, 9])), (100_000, to.clone())])).collect();
    ch.add(etches.clone());
    // 3: all K coins into one (no dunestone: everything to the first output). 4: that coin spent on, plainly.
    let ins: Vec<(Hash256, u32)> = etches.iter().map(|t| (t.txid, 1)).collect();
    let merge = txn(&ins, &[(1_000_000, to.clone())]);
    ch.add(vec![merge.clone()]);
    let hop = txn(&[(merge.txid, 0)], &[(900_000, to.clone())]);
    ch.add(vec![hop.clone()]);
    // 5: and on once more under a dunestone that sends 2 of one dune elsewhere: one event, whatever rides along.
    let one = (2u128 << 16) | 7;
    let pay = txn(&[(hop.txid, 0)], &[(0, stone(&[0, one, 2, 2])), (800_000, to.clone()), (50_000, p2pkh(0xd2))]);
    ch.add(vec![pay.clone()]);

    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let c = p.chain_no;
    db.add_indexer(c, Arc::new(FromOne)).unwrap();
    db.connect_blocks(p, &ch.blocks).unwrap();
    assert_eq!(dunes::count(&db, c), K as u64);
    assert_eq!(dunes::balances_on(&db, c, &OutPoint { txid: pay.txid, vout: 1 }).len(), K);
    assert_eq!(dunes::balances_on(&db, c, &OutPoint { txid: pay.txid, vout: 2 }), vec![(one, 2)]);
    counts_are_the_rows(&db, "many dunes");

    // A block's journal record is every row it changed: (rows gone, rows written) per table.
    let changed = |h: u32| {
        let mut by: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
        for (table, _, val) in arcade_chaindb::journal::decode(&db.journal(c, DUNES, h).unwrap().unwrap()).unwrap() {
            let x = by.entry(table).or_default();
            if val.is_some() {
                x.1 += 1;
            } else {
                x.0 += 1;
            }
        }
        by.into_iter().collect::<Vec<_>>()
    };
    // The merge: K coins' rows gone, one coin's made; each dune is still on one coin, so no count changes.
    assert_eq!(changed(3), vec![(dunes::HOLD.to_string(), (K, K)), (dunes::OUT.to_string(), (K, 1))]);
    // The plain spend: the balances move to the new coin, and that is all.
    assert_eq!(changed(4), vec![(dunes::HOLD.to_string(), (K, K)), (dunes::OUT.to_string(), (1, 1))]);
    assert!(dunes::tx_events(&db, c, 3, 1).is_empty() && dunes::tx_events(&db, c, 4, 1).is_empty());
    // The send by edict: one more coin holds that one dune (its count), and one event with its by-dune row.
    assert_eq!(
        changed(5),
        vec![
            (dunes::BY_DUNE.to_string(), (0, 1)),
            (dunes::EV.to_string(), (0, 1)),
            (dunes::HOLD.to_string(), (K, K + 1)),
            (dunes::OUT.to_string(), (1, 2)),
            (dunes::STAT.to_string(), (0, 1)),
        ]
    );
    assert_eq!((dunes::holder_count(&db, c, one), dunes::event_count(&db, c, one)), (2, 3));
}

/// The first index's tables, as an arcade that ran it has them.
struct FirstIndex;
impl Indexer for FirstIndex {
    fn name(&self) -> &'static str {
        dunes::V1_INDEX
    }
    fn tables(&self) -> Vec<TableDef> {
        dunes::V1_TABLES.iter().map(|t| TableDef::plain(t)).collect()
    }
    fn start_height(&self, _: &ChainParams) -> u32 {
        1
    }
    fn connect(&self, _: &BlockCtx) -> arcade_store::Result<()> {
        Ok(())
    }
}

/// An arcade that ran `dune.v1` (2026-12-04 to 2026-12-07) builds `dune.v2` from scratch: the old journals of
/// family 14 are forgotten before the new index reads a block, the old rows are deleted, and the index built
/// again (in bulk, then walked) is the one an arcade that never had the first index has, row for row.
#[test]
fn the_first_index_goes_and_the_new_one_is_built_as_on_a_fresh_arcade() {
    let ch = chain();
    let c = ch.p.chain_no;
    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh = ChainDb::open(fresh_dir.path().join("chain.mdbx")).unwrap();
    fresh.add_indexer(c, Arc::new(FromOne)).unwrap();
    fresh.connect_blocks(ch.p, &ch.blocks).unwrap();
    let want = index_rows(&fresh);

    // The old arcade: journals of family 14 in files (a bulk build's) and rows (the walk's), which stand in for
    // dune.v1's; rows in the old tables; the old index's progress row.
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    db.connect_blocks(ch.p, &ch.blocks).unwrap();
    db.add_indexer(c, Arc::new(FromOne)).unwrap();
    db.set_index_init_dir(c, Some(dir.path().join("indexinit")));
    db.set_index_init_min(1);
    db.index_init_run(ch.p, dunes::INDEX, false, false, Duration::from_secs(5), &AtomicBool::new(false), &mut |_| {}).unwrap();
    while db.backfill(ch.p, dunes::INDEX, 500).unwrap() > 0 {}
    assert!(db.journal_files_bytes(c) > 0 && !journals(&db).is_empty());
    db.add_indexer(c, Arc::new(FirstIndex)).unwrap();
    db.remove_indexer(c, dunes::V1_INDEX);
    db.store(c)
        .write(|w| {
            for (i, t) in dunes::V1_TABLES.iter().enumerate() {
                for n in 0..7u8 {
                    w.put(t, &[&c.to_be_bytes()[..], &[i as u8, n]].concat(), b"old")?;
                }
            }
            Ok(())
        })
        .unwrap();
    db.set_indexed_to(c, dunes::V1_INDEX, Some(600)).unwrap();
    // The new index's own rows are those of an index that hasn't started (as on the arcade's first start with it).
    let tables: Vec<String> = dunes::TABLES.iter().map(|t| t.to_string()).collect();
    while db.remove_index_batch(c, dunes::INDEX, &tables, 50).unwrap() > 0 {}
    assert_eq!(db.indexed_to(c, dunes::INDEX).unwrap(), None);
    assert!(!journals(&db).is_empty(), "the old journals are still answered");

    // What arcaded does where the index is added: the family's journals forgotten, then the index on, the old rows gone.
    assert!(db.forget_journals(c, DUNES).unwrap() > 0);
    assert!(journals(&db).is_empty() && db.journal_from(c, DUNES).unwrap().is_none());
    assert_eq!(db.forget_journals(c, DUNES).unwrap(), 0, "again changes nothing");
    db.add_indexer(c, Arc::new(FromOne)).unwrap();
    let old: Vec<String> = dunes::V1_TABLES.iter().map(|t| t.to_string()).collect();
    while db.remove_index_batch(c, dunes::V1_INDEX, &old, 20).unwrap() > 0 {}
    assert_eq!(db.indexed_to(c, dunes::V1_INDEX).unwrap(), None, "the old index's progress row goes with its last rows");
    assert!(dunes::V1_TABLES.iter().all(|t| db.scan_all(t).unwrap().is_empty()));

    db.index_init_run(ch.p, dunes::INDEX, false, false, Duration::from_secs(5), &AtomicBool::new(false), &mut |_| {}).unwrap();
    while db.backfill(ch.p, dunes::INDEX, 500).unwrap() > 0 {}
    same(&index_rows(&db), &want, "built again");
    counts_are_the_rows(&db, "built again");
}
