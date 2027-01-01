use crate::db::*;
use crate::schema::*;
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, PEPECOIN_TEST};
use arcade_chain::{Block, Hash256, Header, OutPoint, Tx};

fn p2pkh(tag: u8) -> Vec<u8> {
    let mut s = vec![0x76, 0xa9, 0x14];
    s.extend_from_slice(&[tag; 20]);
    s.extend_from_slice(&[0x88, 0xac]);
    s
}

fn tx(inputs: &[(Hash256, u32)], outputs: &[(u64, Vec<u8>)], nonce: u32) -> Tx {
    let mut o = Vec::new();
    o.extend_from_slice(&1i32.to_le_bytes());
    if inputs.is_empty() {
        write_varint(&mut o, 1);
        o.extend_from_slice(&[0; 32]);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut o, 4);
        o.extend_from_slice(&nonce.to_le_bytes()); // unique coinbase
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    } else {
        write_varint(&mut o, inputs.len() as u64);
        for (t, v) in inputs {
            o.extend_from_slice(&t.0);
            o.extend_from_slice(&v.to_le_bytes());
            write_varint(&mut o, 0);
            o.extend_from_slice(&u32::MAX.to_le_bytes());
        }
    }
    write_varint(&mut o, outputs.len() as u64);
    for (v, s) in outputs {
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

/// Test chain params whose genesis is our synthetic genesis.
fn params_for(genesis: &Block) -> &'static ChainParams {
    let mut p = PEPECOIN_TEST.clone();
        // Made-up chains for indexing tests: no coin rules (consensus has its own tests).
        p.value_rules = None;
    p.genesis = Box::leak(genesis.hash().to_hex().into_boxed_str());
    p.genesis_header = "";
    Box::leak(Box::new(p))
}

static LOGGED: &[&str] = &[HEADERS, HEIGHT, TXS, OUTPUTS, SPENDS, BY_SCRIPT, SCRIPT_HIST, STATE];

fn dump(db: &ChainDb) -> Vec<(String, Vec<(Vec<u8>, Vec<u8>)>)> {
    LOGGED
        .iter()
        .map(|t| (t.to_string(), db.scan_all(t).unwrap()))
        .collect()
}

struct Fixture {
    _dir: tempfile::TempDir,
    db: ChainDb,
    p: &'static ChainParams,
    g: Block,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
    let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
    let p = params_for(&g);
    db.connect_blocks(p, &[g.clone()]).unwrap();
    Fixture { _dir: dir, db, p, g }
}

/// The rich list adds up each address's unspent coins: spent ones and emptied addresses drop out, the biggest first,
/// and its first coin says where to read the script it pays.
#[test]
fn the_rich_list_adds_up_unspent_coins_per_address() {
    let f = fixture();
    let c = f.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1)), (700, p2pkh(4)), (300, p2pkh(4))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    let spend = tx(&[(cb1.txid, 0)], &[(3000, p2pkh(2)), (1900, p2pkh(1))], 0);
    let cb2 = tx(&[], &[(5000, p2pkh(3))], 2);
    let b2 = block(b1.hash(), vec![cb2, spend.clone()], 3);
    f.db.connect_blocks(f.p, &[b1, b2]).unwrap();
    let mut paced = 0;
    let r = f.db.rich_list(c, 3, || paced += 1).unwrap();
    let sid = |n: u8| crate::schema::script_id(&p2pkh(n));
    assert_eq!(r.top.iter().map(|x| (x.sid, x.balance, x.coins)).collect::<Vec<_>>(), vec![(sid(3), 5000, 1), (sid(2), 3000, 1), (sid(1), 1900, 1)]);
    assert_eq!((r.holders, r.coins, r.total), (4, 5, 5000 + 3000 + 1900 + 1000), "address 4 holds 1000 in two coins, below the top 3");
    // Its first coin reads back the script it pays (spend's output 0).
    let (b, pos, vout) = r.top[1].first;
    assert_eq!(f.db.tx_at(f.p, b, pos).unwrap().unwrap().outputs[vout as usize].script_pubkey, p2pkh(2));
    let all = f.db.rich_list(c, 10, || {}).unwrap();
    assert_eq!(all.top.iter().find(|x| x.sid == sid(4)).map(|x| (x.balance, x.coins)), Some((1000, 2)));
}

#[test]
fn coins_spends_history_and_raw_reads() {
    let f = fixture();
    let c = f.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1)), (0, vec![0x6a, 1, 2])], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    let spend = tx(&[(cb1.txid, 0)], &[(3000, p2pkh(2)), (1900, p2pkh(1))], 0);
    let cb2 = tx(&[], &[(5000, p2pkh(3))], 2);
    let b2 = block(b1.hash(), vec![cb2, spend.clone()], 3);
    let tip = f.db.connect_blocks(f.p, &[b1.clone(), b2.clone()]).unwrap();
    assert_eq!(tip.height, 2);

    // Genesis outputs are not coins; OP_RETURN is never a coin.
    assert!(f.db.coin(f.p, &OutPoint { txid: f.g.txs[0].txid, vout: 0 }).unwrap().is_none());
    assert!(f.db.coin(f.p, &OutPoint { txid: cb1.txid, vout: 1 }).unwrap().is_none());
    // cb1:0 was spent by `spend` (block 2's position 1, input 0).
    assert!(f.db.coin(f.p, &OutPoint { txid: cb1.txid, vout: 0 }).unwrap().is_none());
    let (_, p, vin) = f.db.spender(f.p, &OutPoint { txid: cb1.txid, vout: 0 }).unwrap().unwrap();
    assert_eq!((p, vin), (1, 0));
    // Balances by address script.
    assert_eq!(f.db.balance_for_script(c, &p2pkh(1)).unwrap(), 1900);
    assert_eq!(f.db.balance_for_script(c, &p2pkh(2)).unwrap(), 3000);
    assert_eq!(f.db.coins_for_script(f.p, &p2pkh(3)).unwrap().len(), 1);
    // History for address 1: received 5000 at h1; at h2 received 1900 and spent 5000.
    let hist = f.db.history_for_script(c, &p2pkh(1)).unwrap();
    assert_eq!(hist.len(), 2);
    assert_eq!((hist[1].2, hist[1].3), (1900, 5000), "h2: received change, spent the coinbase");
    // Raw reads rebuild exactly.
    assert_eq!(f.db.block_raw(c, &b2.hash()).unwrap().unwrap(), b2.encode());
    assert_eq!(f.db.tx_raw(f.p, &spend.txid).unwrap().unwrap().0, spend.raw);
    assert_eq!(f.db.hash_at(c, 1).unwrap(), Some(b1.hash()));
}

#[test]
fn disconnect_restores_every_index_exactly() {
    let f = fixture();
    let c = f.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    f.db.connect_blocks(f.p, &[b1.clone()]).unwrap();
    let before = dump(&f.db);

    let spend = tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0);
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(9))], 2), spend], 3);
    f.db.connect_blocks(f.p, &[b2.clone()]).unwrap();
    assert_ne!(dump(&f.db), before);

    let t = f.db.disconnect_tip(c).unwrap();
    assert_eq!(t.hash, b1.hash());
    // Indexes are byte-for-byte what they were, except that b2's header record keeps its
    // block number (its bytes stay stored, forks included) — compare everything else.
    let after = dump(&f.db);
    for ((name, a), (_, b)) in before.iter().zip(after.iter()) {
        if name == STATE {
            // The block-number counter only moves forward (numbers are never reused).
            let nb = k_state(c, "next_b");
            let strip = |v: &Vec<(Vec<u8>, Vec<u8>)>| v.iter().filter(|(k, _)| *k != nb).cloned().collect::<Vec<_>>();
            assert_eq!(strip(a), strip(b), "{name}");
        } else if name == HEADERS {
            let b2k = k_header(c, &b2.hash().0);
            let b: Vec<_> = b.iter().filter(|(k, _)| *k != b2k).cloned().collect();
            assert_eq!(a, &b, "{name}");
        } else {
            assert_eq!(a, b, "{name}");
        }
    }
    assert_eq!(f.db.balance_for_script(c, &p2pkh(1)).unwrap(), 5000);
    // Reconnecting reuses the stored block.
    f.db.connect_blocks(f.p, &[b2.clone()]).unwrap();
    assert_eq!(f.db.balance_for_script(c, &p2pkh(2)).unwrap(), 4000);
    assert_eq!(f.db.block_raw(c, &b2.hash()).unwrap().unwrap(), b2.encode());
}

#[test]
fn reorg_to_other_branch() {
    let f = fixture();
    let c = f.p.chain_no;
    let a1 = block(f.g.hash(), vec![tx(&[], &[(10, p2pkh(1))], 1)], 2);
    let a2 = block(a1.hash(), vec![tx(&[], &[(10, p2pkh(1))], 2)], 3);
    f.db.connect_blocks(f.p, &[a1.clone(), a2]).unwrap();
    assert_eq!(f.db.balance_for_script(c, &p2pkh(1)).unwrap(), 20);
    f.db.disconnect_tip(c).unwrap();
    f.db.disconnect_tip(c).unwrap();
    let b1 = block(f.g.hash(), vec![tx(&[], &[(7, p2pkh(2))], 11)], 2);
    let tip = f.db.connect_blocks(f.p, &[b1.clone()]).unwrap();
    assert_eq!((tip.height, tip.hash), (1, b1.hash()));
    assert_eq!(f.db.balance_for_script(c, &p2pkh(1)).unwrap(), 0);
    assert_eq!(f.db.balance_for_script(c, &p2pkh(2)).unwrap(), 7);
    assert!(f.db.disconnect_tip(c).is_ok());
    assert!(f.db.disconnect_tip(c).is_err(), "genesis stays");
}

#[test]
fn bad_block_rolls_back_whole_batch() {
    let f = fixture();
    let c = f.p.chain_no;
    let b1 = block(f.g.hash(), vec![tx(&[], &[(10, p2pkh(1))], 1)], 2);
    let ghost = tx(&[(Hash256([7; 32]), 0)], &[(1, p2pkh(2))], 0);
    let b2 = block(b1.hash(), vec![tx(&[], &[(10, p2pkh(1))], 2), ghost], 3);
    let before = dump(&f.db);
    assert!(f.db.connect_blocks(f.p, &[b1, b2]).is_err());
    assert_eq!(dump(&f.db), before, "nothing from the failed batch was kept");
    assert_eq!(f.db.tip(c).unwrap().unwrap().height, 0);
}

#[test]
fn block_must_extend_tip() {
    let f = fixture();
    let stray = block(Hash256([1; 32]), vec![tx(&[], &[(1, p2pkh(1))], 5)], 2);
    assert!(f.db.connect_blocks(f.p, &[stray]).is_err());
}

#[test]
fn serves_headers_like_p2p() {
    let f = fixture();
    let b1 = block(f.g.hash(), vec![tx(&[], &[(10, p2pkh(1))], 1)], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(10, p2pkh(1))], 2)], 3);
    f.db.connect_blocks(f.p, &[b1.clone(), b2.clone()]).unwrap();
    let pl = f.db.headers_payload(f.p, &[f.g.hash()], 2000).unwrap();
    let hs = arcade_chain::p2p::parse_headers(&pl, &f.p.format).unwrap();
    assert_eq!(hs.iter().map(|e| e.header.hash()).collect::<Vec<_>>(), vec![b1.hash(), b2.hash()]);
    let pl = f.db.headers_payload(f.p, &[b2.hash(), f.g.hash()], 2000).unwrap();
    assert_eq!(arcade_chain::p2p::parse_headers(&pl, &f.p.format).unwrap().len(), 0);
    let pl = f.db.headers_payload(f.p, &[Hash256([9; 32])], 1).unwrap();
    assert_eq!(arcade_chain::p2p::parse_headers(&pl, &f.p.format).unwrap()[0].header.hash(), f.g.hash());
}

#[test]
fn mempool_add_conflict_and_settle() {
    let f = fixture();
    let c = f.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    f.db.connect_blocks(f.p, &[b1.clone()]).unwrap();
    let spend = tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0);
    let rival = tx(&[(cb1.txid, 0)], &[(4500, p2pkh(3))], 0);
    assert!(f.db.mempool_add(f.p, &spend, 100).unwrap());
    assert!(!f.db.mempool_add(f.p, &spend, 101).unwrap(), "already pooled");
    assert!(!f.db.mempool_add(f.p, &rival, 102).unwrap(), "double spend of a pooled coin");
    assert_eq!(f.db.mempool(c).unwrap().len(), 1);
    assert_eq!(f.db.mempool_size(c).unwrap(), (1, spend.raw.len() as u64));
    assert_eq!(f.db.mempool_spender(c, &OutPoint { txid: cb1.txid, vout: 0 }).unwrap(), Some(spend.txid));
    // The rival confirms instead: our pooled spend is dropped.
    let b2 = block(b1.hash(), vec![tx(&[], &[(1, p2pkh(9))], 2), rival], 3);
    f.db.connect_blocks(f.p, &[b2]).unwrap();
    assert!(f.db.mempool(c).unwrap().is_empty());
    assert_eq!(f.db.mempool_spender(c, &OutPoint { txid: cb1.txid, vout: 0 }).unwrap(), None);
    // Expiry.
    let cb3 = tx(&[], &[(1, p2pkh(4))], 3);
    assert!(f.db.mempool_add(f.p, &cb3, 10).unwrap());
    assert_eq!(f.db.mempool_expire(f.p, 10 + 3601, 3600).unwrap(), 1);
}

/// A toy indexer: counts transactions per block height in an add-on table.
struct CountTx;
impl crate::Indexer for CountTx {
    fn name(&self) -> &'static str { "count" }
    fn tables(&self) -> Vec<arcade_store::TableDef> { vec![arcade_store::TableDef::plain("addon.v1.count")] }
    fn start_height(&self, _p: &ChainParams) -> u32 { 1 }
    fn connect(&self, ctx: &crate::BlockCtx) -> arcade_store::Result<()> {
        let spent: u64 = ctx.prevouts.iter().flatten().map(|p| p.value).sum();
        let mut v = (ctx.block.txs.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(&spent.to_be_bytes());
        ctx.l.put("addon.v1.count", &ctx.height.to_be_bytes(), &v)
    }
}

/// A toy indexer whose row's key is far too long for a table, between two ordinary ones.
struct LongKey;
impl crate::Indexer for LongKey {
    fn name(&self) -> &'static str { "longkey" }
    fn tables(&self) -> Vec<arcade_store::TableDef> { vec![arcade_store::TableDef::plain("addon.v1.long")] }
    fn start_height(&self, _p: &ChainParams) -> u32 { 1 }
    fn connect(&self, ctx: &crate::BlockCtx) -> arcade_store::Result<()> {
        let h = ctx.height.to_be_bytes();
        ctx.l.put("addon.v1.long", &[&b"a"[..], &h].concat(), b"1")?;
        ctx.l.put("addon.v1.long", &[&vec![b'b'; 5000][..], &h].concat(), b"2")?;
        assert_eq!(ctx.l.get("addon.v1.long", &[&vec![b'b'; 5000][..], &h].concat())?, None);
        ctx.l.del("addon.v1.long", &[&vec![b'b'; 5000][..], &h].concat())?;
        ctx.l.put("addon.v1.long", &[&b"c"[..], &h].concat(), b"3")
    }
}

/// A row whose key no table takes is left out; its block connects, and is taken back, like any other.
#[test]
fn a_key_too_long_for_a_table_never_stops_the_chain() {
    let f = fixture();
    f.db.add_indexer(f.p.chain_no, std::sync::Arc::new(LongKey)).unwrap();
    let b1 = block(f.g.hash(), vec![tx(&[], &[(5000, p2pkh(1))], 1)], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(1))], 2)], 3);
    f.db.connect_blocks(f.p, &[b1, b2]).unwrap();
    assert_eq!(f.db.tip(f.p.chain_no).unwrap().unwrap().height, 2);
    assert_eq!(f.db.scan_all("addon.v1.long").unwrap().len(), 4);
    f.db.disconnect_tip(f.p.chain_no).unwrap();
    assert_eq!(f.db.scan_all("addon.v1.long").unwrap().len(), 2);
}

#[test]
fn indexer_in_commit_undo_and_backfill_agree() {
    // A: indexer present from the start.
    let a = fixture();
    a.db.add_indexer(a.p.chain_no, std::sync::Arc::new(CountTx)).unwrap();
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(a.g.hash(), vec![cb1.clone()], 2);
    let spend = tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0);
    let b2 = block(b1.hash(), vec![tx(&[], &[(1, p2pkh(9))], 2), spend], 3);
    a.db.connect_blocks(a.p, &[b1.clone(), b2.clone()]).unwrap();
    let rows_a = a.db.scan_all("addon.v1.count").unwrap();
    assert_eq!(rows_a.len(), 2);
    assert_eq!(&rows_a[1].1[4..], &5000u64.to_be_bytes(), "prevout values reach the indexer");
    assert_eq!(a.db.indexed_to(a.p.chain_no, "count").unwrap(), Some(2));
    // Reorg undoes the index row with the block.
    a.db.disconnect_tip(a.p.chain_no).unwrap();
    assert_eq!(a.db.scan_all("addon.v1.count").unwrap().len(), 1);
    assert_eq!(a.db.indexed_to(a.p.chain_no, "count").unwrap(), Some(1));
    a.db.connect_blocks(a.p, &[b2.clone()]).unwrap();

    // B: same chain, indexer added afterwards and backfilled.
    let dir = tempfile::tempdir().unwrap();
    let bdb = ChainDb::open(dir.path().join("c.mdbx")).unwrap();
    bdb.connect_blocks(a.p, &[a.g.clone(), b1, b2]).unwrap();
    bdb.add_indexer(a.p.chain_no, std::sync::Arc::new(CountTx)).unwrap();
    // With no time left, each write takes one block (and commits it) however many are asked for.
    let mut calls = 0;
    while bdb.backfill_for(a.p, "count", 500, std::time::Duration::ZERO).unwrap() > 0 {
        calls += 1;
    }
    assert_eq!(calls, 2, "one block per write: b1, then b2");
    assert_eq!(bdb.scan_all("addon.v1.count").unwrap(), a.db.scan_all("addon.v1.count").unwrap());
    // Backfilled rows inside the undo window are undone by a reorg too.
    bdb.disconnect_tip(a.p.chain_no).unwrap();
    assert_eq!(bdb.scan_all("addon.v1.count").unwrap().len(), 1);
}

/// A walk held for now (tx index rows still in the log) returns 0 while blocks are left: `walk_left` says so, so a walk
/// loop waits instead of stopping with the index empty for good (node 2, 2026-12-07: arcnames.v2 added at a start).
#[test]
fn a_held_walk_still_has_blocks_left() {
    let a = fixture();
    let c = a.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(a.g.hash(), vec![cb1.clone()], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(1, p2pkh(9))], 2)], 3);
    a.db.connect_blocks(a.p, &[b1, b2]).unwrap();
    assert!(!a.db.walk_left(a.p, "count").unwrap(), "no such index: nothing to walk");
    a.db.add_indexer(c, std::sync::Arc::new(CountTx)).unwrap();
    assert!(a.db.walk_left(a.p, "count").unwrap(), "added after blocks 1 and 2: both left");
    let flag = k_state(c, crate::addrbuild::TXS_PENDING);
    a.db.wstore(c).unwrap().write(|w| w.put(STATE, &flag, b"1")).unwrap();
    assert_eq!(a.db.backfill(a.p, "count", 500).unwrap(), 0, "held while tx index rows wait");
    assert!(a.db.walk_left(a.p, "count").unwrap(), "held is not caught up");
    a.db.wstore(c).unwrap().write(|w| w.del(STATE, &flag).map(|_| ())).unwrap();
    assert_eq!(a.db.backfill(a.p, "count", 500).unwrap(), 2);
    assert_eq!(a.db.indexed_to(c, "count").unwrap(), Some(2));
    assert!(!a.db.walk_left(a.p, "count").unwrap(), "caught up");
}

/// A running total of transactions, under the chain's own prefix: a block counted twice shows.
struct Total;
impl crate::Indexer for Total {
    fn name(&self) -> &'static str { "total" }
    fn tables(&self) -> Vec<arcade_store::TableDef> { vec![arcade_store::TableDef::plain("addon.v1.total")] }
    fn start_height(&self, _p: &ChainParams) -> u32 { 1 }
    fn connect(&self, ctx: &crate::BlockCtx) -> arcade_store::Result<()> {
        let k = k_chain(ctx.params.chain_no);
        let was = ctx.l.get("addon.v1.total", &k)?.map_or(0, |v| u32::from_be_bytes(v[..4].try_into().unwrap()));
        ctx.l.put("addon.v1.total", &k, &(was + ctx.block.txs.len() as u32).to_be_bytes())
    }
}

/// An index taken in as a copy has no undo records. When the chain then goes another way below the copy's height, its
/// rows are never carried on from: its progress is forgotten at once, and the walk clears them and reads the blocks.
#[test]
fn a_copy_the_chain_went_below_is_built_again() {
    for group in [false, true] {
        let f = fixture();
        let c = f.p.chain_no;
        let total = |db: &ChainDb| db.scan_all("addon.v1.total").unwrap().first().map(|(_, v)| u32::from_be_bytes(v[..4].try_into().unwrap()));
        let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
        let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
        let spend = tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0);
        let b2 = block(b1.hash(), vec![tx(&[], &[(1, p2pkh(9))], 2), spend.clone()], 3);
        let b3 = block(b2.hash(), vec![tx(&[], &[(1, p2pkh(9))], 3)], 4);
        f.db.connect_blocks(f.p, &[b1.clone(), b2, b3]).unwrap();
        f.db.add_indexer(c, std::sync::Arc::new(Total)).unwrap();
        // The copy: rows of blocks 1 to 2 (three transactions), then block 3 walked here.
        f.db.wstore(c).unwrap().write(|w| w.put("addon.v1.total", &k_chain(c), &3u32.to_be_bytes())).unwrap();
        f.db.set_indexed_to(c, "total", Some(2)).unwrap();
        assert_eq!(f.db.backfill(f.p, "total", 500).unwrap(), 1);
        assert_eq!(total(&f.db), Some(4));
        // Block 3 has its undo record: nothing to build again.
        f.db.disconnect_tip(c).unwrap();
        assert_eq!((total(&f.db), f.db.indexed_to(c, "total").unwrap(), f.db.index_redo(c, "total").unwrap()), (Some(3), Some(2), false));
        // Below the copy: not read as answering any more.
        f.db.disconnect_tip(c).unwrap();
        assert_eq!((f.db.indexed_to(c, "total").unwrap(), f.db.index_redo(c, "total").unwrap()), (None, true));
        // The other branch, with the same spend mined again: counted once.
        let n2 = block(b1.hash(), vec![tx(&[], &[(7, p2pkh(8))], 12), spend], 13);
        f.db.connect_blocks(f.p, &[n2]).unwrap();
        assert_eq!(f.db.indexed_to(c, "total").unwrap(), None, "a new block doesn't go on from the old rows");
        assert!(f.db.walk_left(f.p, "total").unwrap());
        let mut calls = 0;
        while (if group { f.db.backfill_group(f.p, &["total"], 500, std::time::Duration::from_secs(5)) } else { f.db.backfill(f.p, "total", 500) }).unwrap() > 0 {
            calls += 1;
            assert!(calls < 10);
        }
        assert_eq!((total(&f.db), f.db.indexed_to(c, "total").unwrap(), f.db.index_redo(c, "total").unwrap()), (Some(3), Some(2), false));
    }
}

/// CountTx with a journal: its table is family 7's.
struct JournaledCount;
impl crate::Indexer for JournaledCount {
    fn name(&self) -> &'static str { "count" }
    fn tables(&self) -> Vec<arcade_store::TableDef> { CountTx.tables() }
    fn start_height(&self, p: &ChainParams) -> u32 { CountTx.start_height(p) }
    fn connect(&self, ctx: &crate::BlockCtx) -> arcade_store::Result<()> {
        // Written twice and in another order than the journal's: the journal holds the last.
        ctx.l.put("addon.v1.count", &[0xff], &[ctx.height as u8])?;
        CountTx.connect(ctx)?;
        ctx.l.put("addon.v1.count", &[0xff], &[ctx.height as u8, 1])
    }
    fn journals(&self) -> Vec<(u8, Vec<&'static str>)> {
        vec![(7, vec!["addon.v1.count"])]
    }
}

/// A CountTx under another name and table, for walks of several indexes.
struct NamedCount(&'static str, &'static str);
impl crate::Indexer for NamedCount {
    fn name(&self) -> &'static str { self.0 }
    fn tables(&self) -> Vec<arcade_store::TableDef> { vec![arcade_store::TableDef::plain(self.1)] }
    fn start_height(&self, _p: &ChainParams) -> u32 { 1 }
    fn connect(&self, ctx: &crate::BlockCtx) -> arcade_store::Result<()> {
        let spent: u64 = ctx.prevouts.iter().flatten().map(|p| p.value).sum();
        let mut v = (ctx.block.txs.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(&spent.to_be_bytes());
        ctx.l.put(self.1, &ctx.height.to_be_bytes(), &v)
    }
    fn journals(&self) -> Vec<(u8, Vec<&'static str>)> {
        vec![(if self.0 == "one" { 7 } else { 8 }, vec![self.1])]
    }
}

/// Indexes walked together (ChainDb::backfill_group) end where each walked alone ends: the same rows, journals and
/// heights, with one of them already further on (it joins when the walk reaches it), and a reorg undoes both.
#[test]
fn indexes_walked_together_match_each_walked_alone() {
    let a = fixture();
    let c = a.p.chain_no;
    let blocks = busy_chain(&a.g, 40);
    a.db.connect_blocks(a.p, &blocks).unwrap();
    a.db.add_indexer(c, std::sync::Arc::new(NamedCount("one", "addon.v1.one"))).unwrap();
    a.db.add_indexer(c, std::sync::Arc::new(NamedCount("two", "addon.v1.two"))).unwrap();
    while a.db.backfill_for(a.p, "one", 7, std::time::Duration::from_secs(60)).unwrap() > 0 {}
    while a.db.backfill_for(a.p, "two", 7, std::time::Duration::from_secs(60)).unwrap() > 0 {}

    let dir = tempfile::tempdir().unwrap();
    let bdb = ChainDb::open(dir.path().join("c.mdbx")).unwrap();
    let mut all = vec![a.g.clone()];
    all.extend(blocks.iter().cloned());
    bdb.connect_blocks(a.p, &all).unwrap();
    bdb.add_indexer(c, std::sync::Arc::new(NamedCount("one", "addon.v1.one"))).unwrap();
    bdb.add_indexer(c, std::sync::Arc::new(NamedCount("two", "addon.v1.two"))).unwrap();
    // "two" is ahead: the group walks "one" alone up to it, then both.
    bdb.backfill_for(a.p, "two", 15, std::time::Duration::from_secs(60)).unwrap();
    let mut calls = 0;
    while bdb.backfill_group(a.p, &["one", "two"], 7, std::time::Duration::from_secs(60)).unwrap() > 0 {
        calls += 1;
    }
    assert!(calls >= 6, "{calls} walks of at most 7 blocks for 40");
    for t in ["addon.v1.one", "addon.v1.two"] {
        assert_eq!(bdb.scan_all(t).unwrap(), a.db.scan_all(t).unwrap(), "{t}");
    }
    for (name, fam) in [("one", 7u8), ("two", 8)] {
        assert_eq!(bdb.indexed_to(c, name).unwrap(), a.db.indexed_to(c, name).unwrap(), "{name}");
        for h in 1..=40 {
            assert_eq!(bdb.journal(c, fam, h).unwrap(), a.db.journal(c, fam, h).unwrap(), "{name} block {h}");
        }
    }
    // A reorg takes the tip block's rows of both back.
    bdb.disconnect_tip(c).unwrap();
    assert_eq!(bdb.indexed_to(c, "one").unwrap(), Some(39));
    assert_eq!(bdb.indexed_to(c, "two").unwrap(), Some(39));
    assert_eq!(bdb.scan_all("addon.v1.two").unwrap().len(), 39);
}

/// Settled journal rows move from the table to the journal files (crate::jfiles) a few at a
/// time, and every height answers the same bytes before, between and after; a sealed range's
/// files go with its rows.
/// Sealed heights' plain copies go as they seal: table rows from the mark on (no row read), files wholly sealed;
/// what is gone answers from the sealed reader (the open segment), the rest from the table as before.
#[test]
fn sealed_journals_drop_their_plain_copies_and_answer_from_the_seal() {
    let a = fixture();
    let c = a.p.chain_no;
    a.db.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    let mut prev = a.g.hash();
    let mut blocks = Vec::new();
    for h in 1..=30u32 {
        let b = block(prev, vec![tx(&[], &[(1000 + h as u64, p2pkh(h as u8))], h)], h + 1);
        prev = b.hash();
        blocks.push(b);
    }
    a.db.connect_blocks(a.p, &blocks).unwrap();
    let want: Vec<Option<Vec<u8>>> = (0..=30).map(|h| a.db.journal(c, 7, h).unwrap()).collect();
    let rows = |db: &ChainDb| -> Vec<u32> { db.scan_all("core.v1.journal").unwrap().iter().filter(|(k, _)| k[2] == 7).map(|(k, _)| u32::from_be_bytes(k[3..7].try_into().unwrap())).collect() };
    // The seal holds 1..=12 (a stand-in for the open segment).
    let sealed = want.clone();
    a.db.set_sealed_journal_reader(std::sync::Arc::new(move |_, f, h| (f == 7 && (1..=12).contains(&h)).then(|| sealed[h as usize].clone()).flatten()));
    let (n, _) = a.db.prune_sealed_journals(c, 7, 0, 0, 12).unwrap();
    assert_eq!(n, 12);
    assert_eq!(rows(&a.db), (13..=30).collect::<Vec<_>>());
    // From the mark on: nothing again below it, the next sealed heights after it.
    assert_eq!(a.db.prune_sealed_journals(c, 7, 0, 13, 12).unwrap().0, 0);
    for h in 1..=30u32 {
        assert_eq!(a.db.journal(c, 7, h).unwrap(), want[h as usize], "height {h}");
    }
    // Another family's rows stay.
    assert_eq!(a.db.prune_sealed_journals(c, 5, 0, 0, 30).unwrap().0, 0);
    assert_eq!(rows(&a.db), (13..=30).collect::<Vec<_>>());
}

#[test]
fn settled_journals_move_to_files_and_answer_the_same() {
    let a = fixture();
    let c = a.p.chain_no;
    a.db.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    let mut prev = a.g.hash();
    let mut blocks = Vec::new();
    for h in 1..=30u32 {
        let b = block(prev, vec![tx(&[], &[(1000 + h as u64, p2pkh(h as u8))], h)], h + 1);
        prev = b.hash();
        blocks.push(b);
    }
    a.db.connect_blocks(a.p, &blocks).unwrap();
    let all = |db: &ChainDb| -> Vec<Option<Vec<u8>>> { (0..=32).map(|h| db.journal(c, 7, h).unwrap()).collect() };
    let rows = |db: &ChainDb| -> Vec<u32> { db.scan_all("core.v1.journal").unwrap().iter().map(|(k, _)| u32::from_be_bytes(k[3..7].try_into().unwrap())).collect() };
    let want = all(&a.db);
    assert!(want[1..=30].iter().all(|r| r.is_some()) && want[0].is_none() && want[31].is_none());
    assert_eq!(rows(&a.db), (1..=30).collect::<Vec<_>>());
    assert_eq!(a.db.journal_files_bytes(c), 0);
    // A chain this short has nothing settled (1,000 blocks under the tip, down to a range start).
    assert_eq!(a.db.move_settled_journals_all(a.p, 100).unwrap(), (0, 0));
    assert_eq!(a.db.move_settled_journals(c, 5, 20, 100).unwrap(), (0, 0), "another family has no rows");

    // A stop between the files and the table: both hold the records, the table answers, and the
    // move does them again.
    let two: Vec<(u32, Vec<u8>)> = (1..=2).map(|h| (h, want[h as usize].clone().unwrap())).collect();
    crate::jfiles::append(&a.db.journal_dir(c), 7, two.iter().map(|(h, v)| (*h, v.as_slice()))).unwrap();
    assert_eq!(all(&a.db), want);

    let mut moved = (0u64, 0u64);
    let mut calls = 0;
    loop {
        let (n, b) = a.db.move_settled_journals(c, 7, 20, 7).unwrap();
        if n == 0 {
            break;
        }
        assert!(n <= 7);
        moved = (moved.0 + n, moved.1 + b);
        calls += 1;
        assert_eq!(all(&a.db), want, "after {calls} moves");
        assert_eq!(rows(&a.db), (1 + moved.0 as u32..=30).collect::<Vec<_>>());
    }
    assert_eq!((moved.0, calls), (19, 3));
    assert_eq!(moved.1, want[1..20].iter().map(|r| r.as_ref().unwrap().len() as u64).sum::<u64>());
    assert!(a.db.journal_files_bytes(c) > 0);
    for h in 1..20 {
        assert_eq!(crate::jfiles::get(&a.db.journal_dir(c), 7, h).unwrap(), want[h as usize], "height {h} from the file");
    }
    // The rows left in the table are still a reorg's to take back.
    a.db.disconnect_tip(c).unwrap();
    assert_eq!(a.db.journal(c, 7, 30).unwrap(), None);
    a.db.connect_blocks(a.p, &blocks[29..]).unwrap();
    assert_eq!(all(&a.db), want);

    // A segment that covers part of a range: its table rows go, the file stays.
    let table: u64 = want[20..=25].iter().map(|r| r.as_ref().unwrap().len() as u64).sum();
    assert_eq!(a.db.prune_journals(c, 7, 20, 25).unwrap(), table);
    assert_eq!(a.db.journal(c, 7, 22).unwrap(), None);
    assert_eq!(a.db.journal(c, 7, 19).unwrap(), want[19]);
    // One that covers the whole range: the rest of the rows and the file.
    let files = a.db.journal_files_bytes(c);
    let table: u64 = want[26..=30].iter().map(|r| r.as_ref().unwrap().len() as u64).sum();
    assert_eq!(a.db.prune_journals(c, 7, 0, crate::jfiles::RANGE - 1).unwrap(), table + files);
    assert_eq!(a.db.journal_files_bytes(c), 0);
    assert!(all(&a.db).iter().all(|r| r.is_none()));
}

#[test]
fn an_index_journals_each_block_the_same_live_and_backfilled() {
    let a = fixture();
    let c = a.p.chain_no;
    a.db.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(a.g.hash(), vec![cb1.clone()], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(1, p2pkh(9))], 2), tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0)], 3);
    a.db.connect_blocks(a.p, &[b1.clone(), b2.clone()]).unwrap();
    let j2 = crate::journal::decode(&a.db.journal(c, 7, 2).unwrap().unwrap()).unwrap();
    let mut want_count = 2u32.to_be_bytes().to_vec();
    want_count.extend_from_slice(&5000u64.to_be_bytes());
    assert_eq!(j2, vec![
        ("addon.v1.count".to_string(), 2u32.to_be_bytes().to_vec(), Some(want_count)),
        ("addon.v1.count".to_string(), vec![0xff], Some(vec![2, 1])),
    ]);
    assert_eq!(a.db.journal_from(c, 7).unwrap(), Some(1));
    assert_eq!(a.db.journal(c, 7, 0).unwrap(), None, "before the index starts");
    // A reorg takes the block's journal with it.
    a.db.disconnect_tip(c).unwrap();
    assert_eq!(a.db.journal(c, 7, 2).unwrap(), None);
    a.db.connect_blocks(a.p, &[b2.clone()]).unwrap();

    // The same index added later and backfilled journals the same bytes.
    let dir = tempfile::tempdir().unwrap();
    let bdb = ChainDb::open(dir.path().join("c.mdbx")).unwrap();
    bdb.connect_blocks(a.p, &[a.g.clone(), b1, b2]).unwrap();
    bdb.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    while bdb.backfill(a.p, "count", 1).unwrap() > 0 {}
    for h in 1..=2 {
        assert_eq!(bdb.journal(c, 7, h).unwrap(), a.db.journal(c, 7, h).unwrap());
    }
    assert_eq!(bdb.journal_from(c, 7).unwrap(), Some(1));

    // Pruned, a record comes back from the sealed copy (here a stand-in).
    let kept = a.db.journal(c, 7, 1).unwrap().unwrap();
    assert!(a.db.prune_journals(c, 7, 1, 1).unwrap() > 0);
    assert_eq!(a.db.journal(c, 7, 1).unwrap(), None);
    let k2 = kept.clone();
    a.db.set_sealed_journal_reader(std::sync::Arc::new(move |_, f, h| (f == 7 && h == 1).then(|| k2.clone())));
    assert_eq!(a.db.journal(c, 7, 1).unwrap(), Some(kept));
}

#[test]
fn remove_chain_deletes_only_that_chain() {
    let f = fixture();
    let b1 = block(f.g.hash(), vec![tx(&[], &[(10, p2pkh(1))], 1)], 2);
    f.db.connect_blocks(f.p, &[b1]).unwrap();
    // A second chain number with its own genesis.
    let mut p2 = f.p.clone();
    p2.chain_no = 9;
    let g2 = block(Hash256::ZERO, vec![tx(&[], &[(5, p2pkh(7))], 99)], 1);
    p2.genesis = Box::leak(g2.hash().to_hex().into_boxed_str());
    let p2: &'static ChainParams = Box::leak(Box::new(p2));
    f.db.connect_blocks(p2, &[g2.clone(), block(g2.hash(), vec![tx(&[], &[(5, p2pkh(7))], 98)], 2)]).unwrap();
    while f.db.remove_chain_batch(9, 3).unwrap() > 0 {}
    assert!(f.db.tip(9).unwrap().is_none());
    assert_eq!(f.db.tip(f.p.chain_no).unwrap().unwrap().height, 1, "the other chain is untouched");
    assert_eq!(f.db.balance_for_script(f.p.chain_no, &p2pkh(1)).unwrap(), 10);
}

#[test]
fn prune_and_restore_a_block_body() {
    let f = fixture();
    let c = f.p.chain_no;
    // A nonstandard output script (stored only in the tx, not inlined) stays spendable.
    let odd = vec![0x51, 0x52, 0x93, 0x53, 0x87]; // 1 2 ADD 3 EQUAL
    let cb1 = tx(&[], &[(5000, p2pkh(1)), (700, odd.clone())], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    let cb2 = tx(&[], &[(5000, p2pkh(3))], 2);
    let b2 = block(b1.hash(), vec![cb2.clone()], 3);
    f.db.connect_blocks(f.p, &[b1.clone(), b2.clone()]).unwrap();
    let b = f.db.header(c, &b1.hash()).unwrap().unwrap().b;

    let freed = f.db.prune_block(f.p, b).unwrap();
    assert!(freed > 0);
    assert!(f.db.is_block_pruned(c, b).unwrap());
    assert_eq!(f.db.prune_block(f.p, b).unwrap(), 0, "pruning twice frees nothing");
    // The body is gone, but txids, coins, scripts and history still answer.
    assert!(f.db.block_raw(c, &b1.hash()).unwrap().is_none());
    assert!(f.db.tx_raw(f.p, &cb1.txid).unwrap().is_none());
    assert_eq!(f.db.tx_location(f.p, &cb1.txid).unwrap(), Some((b, 0)));
    assert_eq!(f.db.txid_at(f.p, b, 0).unwrap(), Some(cb1.txid));
    assert_eq!(f.db.coins_for_script(f.p, &p2pkh(1)).unwrap()[0].0.txid, cb1.txid);
    assert_eq!(f.db.coin(f.p, &OutPoint { txid: cb1.txid, vout: 1 }).unwrap().unwrap().script, odd);
    assert_eq!(f.db.txids_by_t12(f.p, &cb1.txid.t12()).unwrap(), vec![cb1.txid]);
    // A later block can still spend the pruned block's coins (scripts were inlined).
    let spend = tx(&[(cb1.txid, 1), (cb1.txid, 0)], &[(5600, p2pkh(4))], 0);
    let cb3 = tx(&[], &[(5000, p2pkh(5))], 3);
    let b3 = block(b2.hash(), vec![cb3, spend], 4);
    f.db.connect_blocks(f.p, &[b3]).unwrap();
    assert_eq!(f.db.balance_for_script(c, &p2pkh(4)).unwrap(), 5600);
    // Restoring checks the header and txids, then rebuilds byte-identically.
    assert!(f.db.restore_block(f.p, b, &b2).is_err());
    f.db.restore_block(f.p, b, &b1).unwrap();
    assert!(!f.db.is_block_pruned(c, b).unwrap());
    assert_eq!(f.db.block_raw(c, &b1.hash()).unwrap().unwrap(), b1.encode());
}

/// Lost bodies (pruned, no sealed copy) are listed for chains.refill; restore_check refuses
/// what restore_block would, without writing.
#[test]
fn lost_bodies_are_listed_and_checked_before_a_refill() {
    let f = fixture();
    let c = f.p.chain_no;
    let b1 = block(f.g.hash(), vec![tx(&[], &[(5000, p2pkh(1))], 1)], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(2))], 2)], 3);
    let b3 = block(b2.hash(), vec![tx(&[], &[(5000, p2pkh(3))], 3)], 4);
    f.db.connect_blocks(f.p, &[b1.clone(), b2.clone(), b3.clone()]).unwrap();
    let n = |h: &Block| f.db.header(c, &h.hash()).unwrap().unwrap().b;
    assert!(f.db.bodies_missing(c, 0, 3, 100).unwrap().is_empty(), "nothing pruned: nothing missing");
    f.db.prune_blocks(f.p, &[n(&b1), n(&b3)]).unwrap();
    assert_eq!(f.db.bodies_missing(c, 0, 3, 100).unwrap(), vec![(1, n(&b1), b1.hash()), (3, n(&b3), b3.hash())]);
    assert_eq!(f.db.bodies_missing(c, 0, 3, 1).unwrap().len(), 1, "at most max");
    assert_eq!(f.db.bodies_missing(c, 2, 9, 100).unwrap(), vec![(3, n(&b3), b3.hash())], "heights past the tip are skipped");
    // A body the sealed copy answers for isn't lost.
    let raw1 = b1.encode();
    let h1 = b1.hash();
    f.db.set_sealed_reader(std::sync::Arc::new(move |_c, h| if *h == h1 { Some(raw1.clone()) } else { None }));
    assert_eq!(f.db.bodies_missing(c, 0, 3, 100).unwrap(), vec![(3, n(&b3), b3.hash())]);
    // The checks: the right block passes, another block or a bad merkle root doesn't; nothing is written.
    f.db.restore_check(f.p, n(&b3), &b3).unwrap();
    assert!(f.db.restore_check(f.p, n(&b3), &b2).is_err());
    let mut bad = b3.clone();
    bad.txs[0] = tx(&[], &[(4999, p2pkh(3))], 3);
    assert!(f.db.restore_check(f.p, n(&b3), &bad).is_err(), "a transaction not under the merkle root");
    assert!(f.db.is_block_pruned(c, n(&b3)).unwrap(), "checking writes nothing");
    f.db.restore_block(f.p, n(&b3), &b3).unwrap();
    assert!(f.db.bodies_missing(c, 0, 3, 100).unwrap().is_empty());
}

/// A pruned block held sealed (one copy): its bytes, its transactions by id and by place come
/// back through the sealed reader, checked against the block's hash.
#[test]
fn a_pruned_block_reads_back_from_its_sealed_copy() {
    let f = fixture();
    let c = f.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1)), (700, p2pkh(2))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(3))], 2)], 3);
    f.db.connect_blocks(f.p, &[b1.clone(), b2.clone()]).unwrap();
    let b = f.db.header(c, &b1.hash()).unwrap().unwrap().b;
    f.db.prune_block(f.p, b).unwrap();
    assert!(f.db.block_raw(c, &b1.hash()).unwrap().is_none(), "no sealed reader yet: gone");
    // The sealed copy answers for b1 only; a reader that hands back the wrong block is refused.
    let raw1 = b1.encode();
    let wrong = b2.encode();
    let h1 = b1.hash();
    f.db.set_sealed_reader(std::sync::Arc::new(move |_c, h| if *h == h1 { Some(raw1.clone()) } else { None }));
    assert_eq!(f.db.block_raw(c, &b1.hash()).unwrap().unwrap(), b1.encode());
    assert_eq!(f.db.tx_raw(f.p, &cb1.txid).unwrap().unwrap(), (cb1.raw.clone(), b));
    assert_eq!(f.db.tx_at(f.p, b, 0).unwrap().unwrap().txid, cb1.txid);
    assert_eq!(f.db.block_raw(c, &b2.hash()).unwrap().unwrap(), b2.encode(), "an unpruned block reads as before");
    f.db.set_sealed_reader(std::sync::Arc::new(move |_c, _h| Some(wrong.clone())));
    assert!(f.db.block_raw(c, &b1.hash()).unwrap().is_none(), "bytes of another block are not taken");
    assert!(f.db.tx_raw(f.p, &cb1.txid).unwrap().is_none());
}

/// An index added after Earn ARCADE sealed the blocks and pruned their plain bodies: the
/// backfill reads each block, and each spent output's transaction, from the sealed copy, and
/// builds the same journal as from plain blocks (it used to stop at the first pruned block).
#[test]
fn an_index_backfills_through_sealed_pruned_blocks() {
    let a = fixture();
    let c = a.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(a.g.hash(), vec![cb1.clone()], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(1, p2pkh(9))], 2), tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0)], 3);
    a.db.connect_blocks(a.p, &[b1.clone(), b2.clone()]).unwrap();
    a.db.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    while a.db.backfill(a.p, "count", 1).unwrap() > 0 {}

    let dir = tempfile::tempdir().unwrap();
    let bdb = ChainDb::open(dir.path().join("c.mdbx")).unwrap();
    bdb.connect_blocks(a.p, &[a.g.clone(), b1.clone(), b2.clone()]).unwrap();
    let n = |h: &Block| bdb.header(c, &h.hash()).unwrap().unwrap().b;
    bdb.prune_blocks(a.p, &[n(&b1), n(&b2)]).unwrap();
    bdb.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    assert!(bdb.backfill(a.p, "count", 5).is_err(), "no sealed copy: the backfill can't read the pruned blocks");
    let sealed: std::collections::HashMap<Hash256, Vec<u8>> = [(b1.hash(), b1.encode()), (b2.hash(), b2.encode())].into_iter().collect();
    bdb.set_sealed_reader(std::sync::Arc::new(move |_c, h| sealed.get(h).cloned()));
    while bdb.backfill(a.p, "count", 1).unwrap() > 0 {}
    assert_eq!(bdb.indexed_to(c, "count").unwrap(), a.db.indexed_to(c, "count").unwrap());
    for h in 1..=2 {
        assert_eq!(bdb.journal(c, 7, h).unwrap(), a.db.journal(c, 7, h).unwrap(), "block {h}");
    }
}

/// A pruned block with no sealed copy here (Shared storage, a copy handed over): readers fetch it
/// through the block fetcher, which arcaded points at the arcades that hold it and the coin's
/// network. Only bytes of the block asked for are taken, and an index backfills through it.
#[test]
fn a_pruned_block_with_no_sealed_copy_is_fetched() {
    let a = fixture();
    let c = a.p.chain_no;
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(a.g.hash(), vec![cb1.clone()], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(1, p2pkh(9))], 2), tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0)], 3);
    a.db.connect_blocks(a.p, &[b1.clone(), b2.clone()]).unwrap();
    a.db.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    while a.db.backfill(a.p, "count", 1).unwrap() > 0 {}

    let dir = tempfile::tempdir().unwrap();
    let bdb = ChainDb::open(dir.path().join("c.mdbx")).unwrap();
    bdb.connect_blocks(a.p, &[a.g.clone(), b1.clone(), b2.clone()]).unwrap();
    let n = |h: &Block| bdb.header(c, &h.hash()).unwrap().unwrap().b;
    bdb.prune_blocks(a.p, &[n(&b1), n(&b2)]).unwrap();
    // A fetcher that hands back another block's bytes is refused.
    let wrong = b2.encode();
    bdb.set_block_fetcher(std::sync::Arc::new(move |_c, _h| Some(wrong.clone())));
    assert!(bdb.block_raw(c, &b1.hash()).unwrap().is_none());
    assert!(bdb.tx_raw(a.p, &cb1.txid).unwrap().is_none());
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fetched: std::collections::HashMap<Hash256, Vec<u8>> = [(b1.hash(), b1.encode()), (b2.hash(), b2.encode())].into_iter().collect();
    let count = asked.clone();
    bdb.set_block_fetcher(std::sync::Arc::new(move |_c, h| {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        fetched.get(h).cloned()
    }));
    assert_eq!(bdb.block_raw(c, &b1.hash()).unwrap().unwrap(), b1.encode());
    assert_eq!(bdb.tx_raw(a.p, &cb1.txid).unwrap().unwrap(), (cb1.raw.clone(), n(&b1)));
    let before = asked.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(bdb.tx_at(a.p, n(&b1), 0).unwrap().unwrap().txid, cb1.txid);
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), before, "a block just fetched is kept, not fetched again");
    bdb.add_indexer(c, std::sync::Arc::new(JournaledCount)).unwrap();
    while bdb.backfill(a.p, "count", 1).unwrap() > 0 {}
    assert_eq!(bdb.indexed_to(c, "count").unwrap(), a.db.indexed_to(c, "count").unwrap());
    for h in 1..=2 {
        assert_eq!(bdb.journal(c, 7, h).unwrap(), a.db.journal(c, 7, h).unwrap(), "block {h}");
    }
}

/// A chain with spends across blocks, scripts paid twice in one tx, and paying-and-spending
/// the same script in one tx.
fn busy_chain(g: &Block, n: u32) -> Vec<Block> {
    let mut coins: Vec<(Hash256, u32, u64, u8)> = Vec::new();
    let mut prev = g.hash();
    let mut out = Vec::new();
    let mut seed = 7u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        seed >> 8
    };
    for h in 1..=n {
        let cb = tx(&[], &[(1000 + h as u64, p2pkh((h % 5) as u8))], h);
        let mut txs = vec![cb.clone()];
        let mut fresh = vec![(cb.txid, 0, 1000 + h as u64, (h % 5) as u8)];
        for k in 0..2 {
            if coins.len() < 2 {
                break;
            }
            let a = coins.remove((rnd() as usize) % coins.len());
            let b = coins.remove((rnd() as usize) % coins.len());
            let total = a.2 + b.2;
            let t1 = (rnd() % 5) as u8;
            // Sometimes pay the spent script back, sometimes the same script twice.
            let t2 = if k == 0 { a.3 } else { t1 };
            let s = tx(&[(a.0, a.1), (b.0, b.1)], &[(total / 2, p2pkh(t1)), (total - total / 2, p2pkh(t2))], 0);
            fresh.push((s.txid, 0, total / 2, t1));
            fresh.push((s.txid, 1, total - total / 2, t2));
            txs.push(s);
        }
        coins.extend(fresh);
        let blk = block(prev, txs, 10 + h);
        prev = blk.hash();
        out.push(blk);
    }
    out
}

fn address_tables(db: &ChainDb) -> Vec<Vec<(Vec<u8>, Vec<u8>)>> {
    [SCRIPT_HIST, BY_SCRIPT, SPENDS, OUTPUTS, ADDR_LOG].iter().map(|t| db.scan_all(t).unwrap()).collect()
}

fn build(f: &Fixture) {
    let stop = std::sync::atomic::AtomicBool::new(false);
    let tmp = f._dir.path().join("tmp");
    while f.db.addresses_pending(f.p.chain_no).unwrap() {
        assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |_| {}).unwrap());
    }
}

/// Addresses built from blocks whose bodies are sealed (pruned here, read back through the sealed
/// copy) match the live build: each spent coin's transaction comes from its parsed block, kept for
/// the next spends of the same block.
#[test]
fn addresses_built_from_sealed_blocks_match_live() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;

    let f = fixture();
    f.db.set_addresses_off(c).unwrap();
    f.db.connect_blocks(f.p, &blocks).unwrap();
    let n = |h: &Block| f.db.header(c, &h.hash()).unwrap().unwrap().b;
    f.db.prune_blocks(f.p, &blocks.iter().map(n).collect::<Vec<_>>()).unwrap();
    let sealed: std::collections::HashMap<Hash256, Vec<u8>> = blocks.iter().map(|b| (b.hash(), b.encode())).collect();
    f.db.set_sealed_reader(std::sync::Arc::new(move |_c, h| sealed.get(h).cloned()));
    // Every transaction of every block, asked out of order, is the one stored.
    for (i, b) in blocks.iter().enumerate().rev() {
        for (p, t) in b.txs.iter().enumerate().rev() {
            assert_eq!(f.db.tx_at(f.p, n(b), p as u32).unwrap().unwrap(), *t, "block {} tx {p}", i + 1);
        }
    }
    f.db.set_addresses_on(c).unwrap();
    build(&f);
    assert_eq!(address_tables(&f.db), want, "built from sealed blocks");
}

#[test]
fn addresses_built_later_match_live() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    assert!(want[0].len() > 100 && want[2].len() > 50, "the test chain has history and spends");
    let c = live.p.chain_no;

    // All of it logged, then built.
    let f = fixture();
    f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
    assert!(f.db.addresses_pending(c).unwrap());
    assert!(f.db.store(c).read(|r| r.scan_prefix(SCRIPT_HIST, b"")).unwrap().is_empty());
    build(&f);
    assert_eq!(address_tables(&f.db), want, "logged then built");

    // Off while stored, then turned on: built from the blocks.
    let f = fixture();
    f.db.set_addresses_off(c).unwrap();
    f.db.connect_blocks(f.p, &blocks).unwrap();
    assert!(f.db.store(c).read(|r| r.scan_prefix(BY_SCRIPT, b"")).unwrap().is_empty());
    f.db.set_addresses_on(c).unwrap();
    // Step 1 (reading the stored blocks) shows on its bar while it runs, in blocks.
    let mut seen: Option<crate::addrbuild::StepProgress> = None;
    let tmp = f._dir.path().join("tmp");
    let stop = std::sync::atomic::AtomicBool::new(false);
    assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
        if s.contains("step 1 of 4") && seen.is_none() {
            seen = f.db.build_progress(c).map(|p| p[0].clone());
        }
    }).unwrap());
    let s1 = seen.expect("step 1 reported while reading the blocks");
    assert!(s1.state == 1 && s1.unit == "blocks" && s1.total >= blocks.len() as u64, "{s1:?}");
    assert_eq!(address_tables(&f.db), want, "built from stored blocks");

    // Logged for a while, then live (spending logged coins), then built.
    let f = fixture();
    f.db.connect_blocks_with(f.p, &blocks[..20], true, true).unwrap();
    f.db.connect_blocks(f.p, &blocks[20..]).unwrap();
    build(&f);
    assert_eq!(address_tables(&f.db), want, "logged then live");

    // Off, on part way (backfill), logged after, then built.
    let f = fixture();
    f.db.set_addresses_off(c).unwrap();
    f.db.connect_blocks(f.p, &blocks[..15]).unwrap();
    f.db.set_addresses_on(c).unwrap();
    f.db.connect_blocks_with(f.p, &blocks[15..30], true, true).unwrap();
    f.db.connect_blocks(f.p, &blocks[30..]).unwrap();
    build(&f);
    assert_eq!(address_tables(&f.db), want, "off, backfilled, logged, live");

    // Turning it off and clearing leaves no address rows.
    f.db.set_addresses_off(c).unwrap();
    while f.db.clear_address_rows_batch(c, 1000).unwrap() > 0 {}
    let t = address_tables(&f.db);
    assert!(t[0].is_empty() && t[1].is_empty() && t[2].is_empty() && t[4].is_empty());
    assert_eq!(t[3], want[3], "coins stay");
}

/// A busy chain plus two blocks with the cases a join can get wrong: an OP_RETURN output, a
/// spend of an output made earlier in the same block, one tx spending two outputs of one tx,
/// and a coin never spent.
fn join_chain(g: &Block) -> Vec<Block> {
    let mut blocks = busy_chain(g, 40);
    let cb = tx(&[], &[(7000, p2pkh(6)), (0, vec![0x6a, 1, 2]), (900, p2pkh(6))], 41);
    let b41 = block(blocks.last().unwrap().hash(), vec![cb.clone()], 141);
    let t1 = tx(&[(cb.txid, 0), (cb.txid, 2)], &[(5000, p2pkh(7)), (2900, p2pkh(8))], 0);
    let t2 = tx(&[(t1.txid, 0)], &[(4999, p2pkh(9))], 1);
    let cb42 = tx(&[], &[(1042, p2pkh(5))], 42);
    let b42 = block(b41.hash(), vec![cb42, t1, t2], 142);
    blocks.push(b41);
    blocks.push(b42);
    blocks
}

/// Blocks on `prev` from height `h0`: a coinbase paying three outputs and three txs, each
/// spending two coins of `pool` (the oldest first when `old`); the pool is kept up. `salt`
/// makes branches differ.
fn spend_blocks(prev: Hash256, h0: u32, n: u32, pool: &mut Vec<(Hash256, u32, u64)>, salt: u32, old: bool) -> Vec<Block> {
    let mut seed = salt.wrapping_mul(2_654_435_761).wrapping_add(h0);
    let mut rnd = || {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        seed >> 8
    };
    let mut prev = prev;
    let mut out = Vec::new();
    for h in h0..h0 + n {
        let cb = tx(&[], &[(3000, p2pkh((h % 5) as u8)), (2000, p2pkh(((h + salt) % 7) as u8)), (1000, p2pkh(3))], h + salt * 100_000);
        let mut fresh: Vec<(Hash256, u32, u64)> = vec![(cb.txid, 0, 3000), (cb.txid, 1, 2000), (cb.txid, 2, 1000)];
        let mut txs = vec![cb];
        for _ in 0..3 {
            if pool.len() < 2 {
                break;
            }
            let a = pool.remove(if old { 0 } else { rnd() as usize % pool.len() });
            let b = pool.remove(rnd() as usize % pool.len());
            let (t1, t2) = ((rnd() % 6) as u8, (rnd() % 6) as u8);
            let half = (a.2 + b.2) / 2;
            let s = tx(&[(a.0, a.1), (b.0, b.1)], &[(half, p2pkh(t1)), (a.2 + b.2 - half - 1, p2pkh(t2))], 0);
            fresh.push((s.txid, 0, half));
            fresh.push((s.txid, 1, a.2 + b.2 - half - 1));
            txs.push(s);
        }
        pool.extend(fresh);
        let blk = block(prev, txs, 10 + h);
        prev = blk.hash();
        out.push(blk);
    }
    out
}

/// The chain for the step-4 shortcut tests (crate::coinwatch; as-of points 3 below the
/// target in tests): stored to 30, 4 more live before the build, 3 more during it, a branch
/// from 32 (a reorg above the as-of point) and one from below it (`cross_from`).
struct CoinFastChain {
    base: Vec<Block>,
    pre: Vec<Block>,
    during: Vec<Block>,
    above: Vec<Block>,
    cross: Vec<Block>,
    cross_from: u32,
}

fn coin_fast_chain(g: &Block, log: bool) -> CoinFastChain {
    let mut pool = Vec::new();
    let mut base = spend_blocks(g.hash(), 1, 26, &mut pool, 0, false);
    let pool26 = pool.clone();
    base.extend(spend_blocks(base.last().unwrap().hash(), 27, 4, &mut pool, 0, false));
    let pool30 = pool.clone();
    let mut pre = spend_blocks(base.last().unwrap().hash(), 31, 2, &mut pool, 1, true);
    let pool32 = pool.clone();
    pre.extend(spend_blocks(pre.last().unwrap().hash(), 33, 2, &mut pool, 1, true));
    let during = spend_blocks(pre.last().unwrap().hash(), 35, 3, &mut pool, 2, true);
    let above = spend_blocks(pre[1].hash(), 33, 4, &mut pool32.clone(), 3, true);
    // The as-of point: built from the blocks (target 30) at 27; from the log (target 34) at 31.
    let (cross_from, cross) = if log {
        (30, spend_blocks(base[29].hash(), 31, 6, &mut pool30.clone(), 4, true))
    } else {
        (26, spend_blocks(base[25].hash(), 27, 10, &mut pool26.clone(), 4, true))
    };
    CoinFastChain { base, pre, during, above, cross, cross_from }
}

/// One address build for the step-4 tests: `producer` J (the join), L (lookups) or G (the log
/// and the coin scan); `event` at the first write of step 4: blocks spending old coins
/// (`spends`), a stop then those blocks then the build again (`stop`), a reorg above the as-of
/// point (`above`) or below it (`cross`). Returns the address tables and the build's notes.
fn coin_fast_run(producer: char, event: &str, fast: bool, no_undo: bool) -> (Vec<Vec<(Vec<u8>, Vec<u8>)>>, Vec<String>) {
    let f = fixture();
    let c = f.p.chain_no;
    let ch = coin_fast_chain(&f.g, producer == 'G');
    if producer == 'G' {
        f.db.connect_blocks_with(f.p, &ch.base, true, true).unwrap();
    } else {
        f.db.set_addresses_off(c).unwrap();
        f.db.connect_blocks(f.p, &ch.base).unwrap();
        f.db.set_addresses_on(c).unwrap();
        f.db.set_addr_join(producer == 'J');
    }
    f.db.connect_blocks(f.p, &ch.pre).unwrap();
    if no_undo {
        // Every block's spends then come from reading it and the tx index.
        f.db.wstore(c).unwrap().write(|w| {
            for h in 1..=34u32 {
                let b = arcade_store::key::be_u32(&w.get(HEIGHT, &k_height(c, h))?.unwrap(), 32);
                w.del(UNDO, &k_block(c, b))?;
            }
            Ok(())
        }).unwrap();
    }
    f.db.set_addr_coin_fast(Some(fast));
    let ev = |db: &ChainDb| match event {
        "spends" | "stop" => {
            db.connect_blocks(f.p, &ch.during).unwrap();
        }
        "above" => {
            db.disconnect_tip(c).unwrap();
            db.disconnect_tip(c).unwrap();
            db.connect_blocks(f.p, &ch.above).unwrap();
        }
        "cross" => {
            while db.tip(c).unwrap().unwrap().height > ch.cross_from {
                db.disconnect_tip(c).unwrap();
            }
            db.connect_blocks(f.p, &ch.cross).unwrap();
        }
        _ => unreachable!(),
    };
    let tmp = f._dir.path().join("tmp");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut notes = Vec::new();
    let mut fired = false;
    let r = f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
        if !fired && s.contains("address coins ") && s.contains('%') {
            fired = true;
            if event == "stop" {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            } else {
                ev(&f.db);
            }
        }
        notes.push(s);
    });
    assert!(fired, "{producer} {event}: the event came in step 4");
    if event == "stop" {
        assert!(!r.unwrap(), "stopped");
        ev(&f.db);
        stop.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |s| notes.push(s)).unwrap());
    } else {
        assert!(r.unwrap());
    }
    assert!(!f.db.addresses_pending(c).unwrap());
    let mut t = address_tables(&f.db);
    t.push(f.db.scan_all(TXS).unwrap());
    (t, notes)
}

/// Step 4 looking up only the rows a spend above the as-of point may have made stale
/// (crate::coinwatch) writes exactly the tables of a lookup per row, for each way address
/// coins are made, with blocks spending old coins while it runs, a stop and restart, a reorg
/// above the as-of point and one below it (every row looked up from then on), and with the
/// spends found from the undo records or from the blocks; and the same as a live sync.
#[test]
fn address_coins_without_a_lookup_each_match() {
    for producer in ['J', 'L', 'G'] {
        for (event, no_undo) in [("spends", false), ("spends", true), ("stop", false), ("above", false), ("cross", false)] {
            let what = format!("{producer} {event} no_undo {no_undo}");
            let (on, notes_on) = coin_fast_run(producer, event, true, no_undo);
            let (off, notes_off) = coin_fast_run(producer, event, false, no_undo);
            assert_eq!(on, off, "{what}: the same tables");
            assert!(on[1].len() > 40, "{what}: address coins over a write ({})", on[1].len());
            let line = notes_on.iter().rev().find(|s| s.contains("address coins written")).unwrap_or_else(|| panic!("{what}: {notes_on:?}"));
            let (looked, of) = {
                let t = line.split("; ").nth(1).unwrap();
                let mut w = t.split(' ');
                (w.next().unwrap().parse::<u64>().unwrap(), w.nth(1).unwrap().parse::<u64>().unwrap())
            };
            assert!(notes_off.iter().any(|s| s.contains("address coins written") && s.contains("every row looked up")), "{what}");
            eprintln!("{what}: {looked} of {of} looked up");
            let found = notes_on.iter().find(|s| s.contains("by their undo records")).unwrap_or_else(|| panic!("{what}: {notes_on:?}"));
            assert_eq!(found.contains(": 0 blocks by their undo records"), no_undo, "{what}: {found}");
            if event != "cross" {
                // (A small chain: the window above the as-of point is a third of it.)
                assert!(looked < of, "{what}: rows not looked up: {line}");
            }
            // And the tables a live sync of the same chain writes. Not after a reorg during the
            // build, with or without the shortcut: a coin spent by a block the reorg takes back
            // gets no address-coin row when step 4 had already passed it (the spend found no row
            // to delete, so its undo puts none back). Today's behaviour, kept (docs/ADDRBUILD.md).
            if event == "spends" || event == "stop" {
                let live = fixture();
                let ch = coin_fast_chain(&live.g, producer == 'G');
                for part in [&ch.base, &ch.pre, &ch.during] {
                    live.db.connect_blocks(live.p, part).unwrap();
                }
                assert_eq!(on[..5], address_tables(&live.db)[..], "{what}: = live");
            }
        }
    }
}

/// A build cut where step 4 begins, its record then made as an older build wrote it (no as-of
/// lines), blocks spending old coins connected, the build run again: tables and notes.
fn old_record_run(producer: char, fast: bool) -> (Vec<Vec<(Vec<u8>, Vec<u8>)>>, Vec<String>) {
    let f = fixture();
    let c = f.p.chain_no;
    let ch = coin_fast_chain(&f.g, producer == 'G');
    if producer == 'G' {
        f.db.connect_blocks_with(f.p, &ch.base, true, true).unwrap();
    } else {
        f.db.set_addresses_off(c).unwrap();
        f.db.connect_blocks(f.p, &ch.base).unwrap();
        f.db.set_addresses_on(c).unwrap();
        f.db.set_addr_join(producer == 'J');
    }
    f.db.connect_blocks(f.p, &ch.pre).unwrap();
    f.db.set_addr_coin_fast(Some(fast));
    let tmp = f._dir.path().join("tmp");
    let stop = std::sync::atomic::AtomicBool::new(false);
    assert!(!f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
        if s.contains("spends written") {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }).unwrap());
    let k = k_state(c, crate::addrbuild::RUNS_STATE);
    let rec = f.db.store(c).read(|r| r.get(STATE, &k)).unwrap().unwrap();
    let rec = String::from_utf8(rec).unwrap();
    assert!(rec.contains("\nasof ") || producer != 'J', "a new record has as-of lines: {rec}");
    let old: String = rec.lines().filter(|l| !l.starts_with("asof ") && !l.starts_with("coinsasof ")).map(|l| format!("{l}\n")).collect();
    f.db.wstore(c).unwrap().write(|w| w.put(STATE, &k, old.as_bytes())).unwrap();
    f.db.connect_blocks(f.p, &ch.during).unwrap();
    stop.store(false, std::sync::atomic::Ordering::Relaxed);
    let mut notes = Vec::new();
    assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |s| notes.push(s)).unwrap());
    let mut t = address_tables(&f.db);
    t.push(f.db.scan_all(TXS).unwrap());
    (t, notes)
}

/// A record written before the as-of points: the join's address coins get theirs from the
/// record's target (the shortcut, the same tables); the coin scans' and the lookups' files don't
/// (every row looked up).
#[test]
fn address_coins_of_an_older_record() {
    for producer in ['J', 'L', 'G'] {
        let (on, notes) = old_record_run(producer, true);
        let (off, _) = old_record_run(producer, false);
        assert_eq!(on, off, "{producer}: the same tables");
        let line = notes.iter().rev().find(|s| s.contains("address coins written")).unwrap();
        eprintln!("{producer} older record: {line}");
        let derived = notes.iter().any(|s| s.contains("of the join from an older build"));
        if producer == 'J' {
            let t = line.split("; ").nth(1).unwrap();
            let mut w = t.split(' ');
            let (looked, of) = (w.next().unwrap().parse::<u64>().unwrap(), w.nth(1).unwrap().parse::<u64>().unwrap());
            assert!(derived && looked < of, "{producer}: {line}");
        } else {
            assert!(!derived && line.contains("every row looked up"), "{producer}: {line}");
        }
    }
}

/// The address build from the stored blocks by sorted joins (crate::ixinit) writes exactly the
/// tables the build that looks each input's coin up writes, and those of a live sync.
#[test]
fn address_join_build_matches_lookup_build() {
    let live = fixture();
    let blocks = join_chain(&live.g);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;
    for join in [true, false] {
        let f = fixture();
        f.db.set_addresses_off(c).unwrap();
        f.db.connect_blocks(f.p, &blocks).unwrap();
        f.db.set_addresses_on(c).unwrap();
        f.db.set_addr_join(join);
        let tmp = f._dir.path().join("tmp");
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut joined = false;
        assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |s| joined |= s.contains("matching spends")).unwrap());
        assert_eq!(joined, join, "the join ran only when on");
        assert_eq!(address_tables(&f.db), want, "join {join}: built from stored blocks = live");
        let left: Vec<_> = std::fs::read_dir(&tmp).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        assert!(left.is_empty(), "join {join}: no scratch left: {left:?}");
    }
}

/// Stopped in any part of the join, the build leaves nothing behind but what its last checkpoint
/// recorded (with the checkpoints off, nothing), and the next start builds the same tables.
#[test]
fn address_join_stopped_then_run_again() {
    let live = fixture();
    let blocks = join_chain(&live.g);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;
    for resume in [false, true] {
        for stop_in in ["reading the stored blocks", "finding each spent coin", "matching spends"] {
            let f = fixture();
            f.db.set_ix_resume(Some(resume));
            f.db.set_addresses_off(c).unwrap();
            f.db.connect_blocks(f.p, &blocks).unwrap();
            f.db.set_addresses_on(c).unwrap();
            let tmp = f._dir.path().join("tmp");
            let stop = std::sync::atomic::AtomicBool::new(false);
            let mut seen = false;
            let r = f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
                if s.contains(stop_in) {
                    seen = true;
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
            assert!(seen, "{stop_in}: reached");
            assert!(!r.unwrap(), "{stop_in}: stopped");
            let mut left: Vec<std::path::PathBuf> = Vec::new();
            for e in std::fs::read_dir(&tmp).map(|d| d.flatten().collect::<Vec<_>>()).unwrap_or_default() {
                match std::fs::read_dir(e.path()) {
                    Ok(d) => left.extend(d.flatten().map(|e| e.path())),
                    Err(_) => left.push(e.path()),
                }
            }
            if resume {
                let kept = f.db.addr_resume_files();
                assert!(left.iter().all(|p| kept.contains(p)), "{stop_in}: only what the record lists is left: {left:?}");
            } else {
                assert!(left.is_empty(), "{stop_in}: nothing left behind: {left:?}");
            }
            assert!(f.db.addresses_pending(c).unwrap(), "{stop_in}: still to build");
            let stop = std::sync::atomic::AtomicBool::new(false);
            assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |_| {}).unwrap());
            assert_eq!(address_tables(&f.db), want, "{stop_in}: built again = live");
            let left: Vec<_> = std::fs::read_dir(&tmp).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
            assert!(left.is_empty(), "{stop_in}: no scratch left after: {left:?}");
        }
    }
}

/// The tx index written by several readers (write_txs_for) is the one a live sync writes.
#[test]
fn tx_index_by_parallel_readers_matches_live() {
    let live = fixture();
    let blocks = join_chain(&live.g);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let c = live.p.chain_no;
    let want = live.db.scan_all(TXS).unwrap();
    let bs: Vec<u32> = (1..=blocks.len() as u32).map(|h| live.db.store(c).read(|r| r.get(HEIGHT, &k_height(c, h))).unwrap().map(|v| arcade_store::key::be_u32(&v, 32)).unwrap()).collect();
    // Empty the tx index of every block but genesis, then write it again from the blocks.
    let g = live.db.store(c).read(|r| r.get(HEIGHT, &k_height(c, 0))).unwrap().map(|v| arcade_store::key::be_u32(&v, 32)).unwrap();
    live.db.store(c).write(|w| {
        for (k, v) in w.scan_prefix(TXS, &k_chain(c))? {
            if arcade_store::key::be_u32(&v, 0) != g {
                w.del_dup(TXS, &k, &v)?;
            }
        }
        Ok(())
    }).unwrap();
    assert!(live.db.scan_all(TXS).unwrap().len() < want.len());
    let tmp = live._dir.path().join("txs");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let n = live.db.write_txs_for(live.p, &bs, &tmp, &stop, &mut |_| {}).unwrap();
    assert_eq!(n as usize, want.len() - 1, "every block's rows but genesis");
    assert_eq!(live.db.scan_all(TXS).unwrap(), want);
    assert!(std::fs::read_dir(&tmp).unwrap().next().is_none(), "run files deleted");
}

/// Every coin-related table.
fn coin_tables(db: &ChainDb) -> Vec<Vec<(Vec<u8>, Vec<u8>)>> {
    [OUTPUTS, TXS, BY_SCRIPT, HEIGHT, STATE]
        .iter()
        .map(|t| {
            let mut v = db.scan_all(t).unwrap();
            if *t == STATE {
                // Undo-related and cache bookkeeping rows differ by design; compare the tip only.
                v.retain(|(k, _)| k.ends_with(b"tip"));
            }
            v
        })
        .collect()
}

#[test]
fn coin_cache_matches_direct_and_survives_a_crash() {
    let direct = fixture();
    let blocks = busy_chain(&direct.g, 40);
    direct.db.connect_blocks(direct.p, &blocks).unwrap();
    let c = direct.p.chain_no;

    // Deferred (cached), in several commits, then flushed: the same coins and tx index.
    let f = fixture();
    f.db.set_coin_cache_mb(1024);
    for part in blocks.chunks(7) {
        f.db.connect_blocks_with(f.p, part, true, true).unwrap();
    }
    assert!(!f.db.coins_settled(c), "the cache holds the stretch");
    assert!(f.db.store(c).read(|r| r.scan_prefix(OUTPUTS, b"")).unwrap().len() < 3, "nothing but genesis's coin written yet");
    f.db.flush_coins(c).unwrap();
    assert!(f.db.store(c).read(|r| r.get(STATE, &k_state(c, crate::addrbuild::TXS_PENDING))).unwrap().is_some(), "spent txs' index rows put off");
    assert_eq!(f.db.backfill(f.p, "none", 1).unwrap_or(0), 0);
    build(&f);
    assert!(f.db.store(c).read(|r| r.get(STATE, &k_state(c, crate::addrbuild::TXS_PENDING))).unwrap().is_none(), "built");
    let mut want = coin_tables(&direct.db);
    let got = coin_tables(&f.db);
    // BY_SCRIPT: the direct run writes address rows live; the deferred one only deletes old ones.
    want[2] = got[2].clone();
    assert_eq!(got, want, "cached then flushed = direct");

    // Cached, then up near the tip again (not deferring): the first live commit flushes.
    let f = fixture();
    f.db.set_coin_cache_mb(1024);
    f.db.connect_blocks_with(f.p, &blocks[..25], true, true).unwrap();
    f.db.connect_blocks(f.p, &blocks[25..]).unwrap();
    assert!(f.db.coins_settled(c));
    build(&f);
    assert_eq!(coin_tables(&f.db)[..2], coin_tables(&direct.db)[..2], "cached then live = direct");

    // A crash before a flush: reopened, the tip is wound back to the last flush, and the
    // stretch connects again to the same coins.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.mdbx");
    {
        let db = ChainDb::open(&path).unwrap();
        db.set_coin_cache_mb(1024);
        db.connect_blocks(direct.p, &[direct.g.clone()]).unwrap();
        db.connect_blocks(direct.p, &blocks[..10]).unwrap();
        db.connect_blocks_with(direct.p, &blocks[10..30], true, true).unwrap();
        assert_eq!(db.tip(c).unwrap().unwrap().height, 30);
        // dropped without a flush
    }
    let db = ChainDb::open(&path).unwrap();
    assert_eq!(db.tip(c).unwrap().unwrap().height, 10, "wound back to the coins' last good point");
    assert_eq!(db.recovered_at_start(c), Some((30, 10)), "the wind-back is readable after the start");
    db.connect_blocks(direct.p, &blocks[10..]).unwrap();
    assert_eq!(coin_tables(&db)[..2], coin_tables(&direct.db)[..2], "crash, recovery, reconnect = direct");
}

#[test]
fn tx_index_runs_many_flushes_then_built() {
    let direct = fixture();
    let blocks = busy_chain(&direct.g, 60);
    direct.db.connect_blocks(direct.p, &blocks).unwrap();
    let c = direct.p.chain_no;

    // A flush after every 3 blocks: 20 runs, so spends find coins made in earlier runs and
    // level 0 merges (8 runs into 1) happen twice.
    let f = fixture();
    f.db.set_coin_cache_mb(1024);
    for part in blocks.chunks(3) {
        f.db.connect_blocks_with(f.p, part, true, true).unwrap();
        f.db.flush_coins(c).unwrap();
    }
    let runs = crate::txruns::of(f.db.store(c).id(), c).expect("runs while catching up");
    let (n, levels): (usize, Vec<u32>) = {
        let r = runs.read().unwrap();
        (r.list.len(), r.list.iter().map(|x| x.level).collect())
    };
    assert!(n < 20 && levels.contains(&1), "level 0 merged: {levels:?}");
    // Every tx with a coin left is found through the runs (TXS holds none of them yet).
    f.db.store(c)
        .read(|r| {
            for (k, _) in r.scan_prefix(OUTPUTS, &k_chain(c))? {
                let (b, p) = (arcade_store::key::be_u32(&k, 2), arcade_store::key::be_u32(&k, 6));
                let raw = r.get(BLOCK_TX, &k_block_tx(c, b, p))?.unwrap();
                let txid = crate::db::row_txid(&raw, f.p)?;
                assert_eq!(crate::db::locate(r, f.p, &txid)?, Some((b, p)), "found through a run");
            }
            Ok(())
        })
        .unwrap();
    // Opened again, the filters are read back as saved: no run row is read, and they are the
    // filters the rows give (ARCADE_TXS_FILTERS=0 reads every row, as before).
    let sid = f.db.store(c).id();
    let live = crate::txruns::filters(sid, c);
    let rows = f.db.store(c).read(|r| r.scan_prefix(TXS_RUNS, b"")).unwrap().len() as u64;
    assert!(rows > 0 && !live.is_empty());
    assert_eq!(f.db.store(c).read(|r| crate::txruns::load_how(r, sid, &[c], true)).unwrap(), 0, "no rows read");
    assert_eq!(crate::txruns::filters(sid, c), live);
    assert_eq!(f.db.store(c).read(|r| crate::txruns::load_how(r, sid, &[c], false)).unwrap(), rows, "every row read");
    assert_eq!(crate::txruns::filters(sid, c), live);
    // No filter is left of a run that was merged away, and none after the build.
    let saved = |db: &ChainDb| db.store(c).read(|r| r.scan_prefix(STATE, &k_chain(c))).unwrap().into_iter().filter(|(k, _)| k[2..].starts_with(b"txs_filter:")).count();
    assert_eq!(saved(&f.db), live.len());
    build(&f);
    assert_eq!(saved(&f.db), 0);
    assert!(crate::txruns::of(f.db.store(c).id(), c).is_none(), "runs dropped after the build");
    assert!(f.db.store(c).read(|r| r.scan_prefix(TXS_RUNS, b"")).unwrap().is_empty());
    let mut want = coin_tables(&direct.db);
    let got = coin_tables(&f.db);
    want[2] = got[2].clone();
    assert_eq!(got, want, "runs, then built = direct");
}

#[test]
fn failed_cached_batch_winds_back_and_reconnects_the_same() {
    let direct = fixture();
    let blocks = busy_chain(&direct.g, 40);
    direct.db.connect_blocks(direct.p, &blocks).unwrap();
    let c = direct.p.chain_no;

    let f = fixture();
    f.db.set_coin_cache_mb(1024);
    // A flushed stretch, then cached batches whose coins live only in the cache.
    f.db.connect_blocks_with(f.p, &blocks[..10], true, true).unwrap();
    f.db.flush_coins(c).unwrap();
    f.db.connect_blocks_with(f.p, &blocks[10..20], true, true).unwrap();
    assert!(!f.db.coins_settled(c));
    // A batch that fails part way (its last block doesn't follow): it rolls back, and the
    // cache, already changed by the good blocks before it, must not be kept.
    let mut bad: Vec<Block> = blocks[20..25].to_vec();
    bad.push(blocks[30].clone());
    assert!(f.db.connect_blocks_with(f.p, &bad, true, true).is_err());
    assert!(f.db.coins_settled(c), "cache dropped");
    assert_eq!(f.db.tip(c).unwrap().unwrap().height, 10, "wound back to the last complete flush");
    // That stretch connects again, to the same coins as a direct sync.
    f.db.connect_blocks_with(f.p, &blocks[10..], true, true).unwrap();
    f.db.flush_coins(c).unwrap();
    build(&f);
    let mut want = coin_tables(&direct.db);
    let got = coin_tables(&f.db);
    want[2] = got[2].clone();
    assert_eq!(got, want, "failed batch, wound back, reconnected = direct");
}

/// docs/ADDRBUILD.md: a build stopped in step 1 or step 3 goes on at the next start (its run
/// files and the record kept), to the same address tables as one that ran straight through;
/// the progress of each step goes from 0 to its total.
#[test]
fn address_build_resumes_and_reports_steps() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;

    for stop_in in ["step 1 of 6", "step 2 of 6", "step 3 of 6"] {
        let f = fixture();
        f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
        let tmp = f._dir.path().join("tmp");
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut seen = 0;
        // Stopped the second time that step reports progress.
        let r = f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
            if s.contains(stop_in) {
                seen += 1;
                if seen == 2 {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });
        assert!(!r.unwrap(), "{stop_in}: stopped part way");
        assert!(f.db.store(c).read(|r| r.get(STATE, &k_state(c, crate::addrbuild::RUNS_STATE))).unwrap().is_some(), "{stop_in}: record kept");
        let files = f.db.addr_resume_files();
        assert!(!files.is_empty() && files.iter().all(|p| p.exists()), "{stop_in}: run files kept");
        // The next start goes on; every step's progress ends at its total.
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut resumed = false;
        let mut mid_merge = false;
        let mut last: Option<[crate::addrbuild::StepProgress; 6]> = None;
        assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
            resumed |= s.contains("going on where the last build stopped");
            mid_merge |= s.contains("going on after the last saved row");
            last = f.db.build_progress(c).or(last.clone());
        }).unwrap());
        assert!(resumed, "{stop_in}: resumed");
        // Stopped inside a merge step: that step goes on after the last key it wrote.
        assert_eq!(mid_merge, stop_in != "step 1 of 6", "{stop_in}: merge resumed mid-kind");
        let steps = last.expect("progress reported");
        assert!(steps[..5].iter().all(|s| s.state == 2 && s.done == s.total), "{stop_in}: steps 1-5 done: {steps:?}");
        assert!(f.db.build_progress(c).is_none(), "progress cleared at the end");
        assert!(f.db.store(c).read(|r| r.get(STATE, &k_state(c, crate::addrbuild::RUNS_STATE))).unwrap().is_none(), "record gone");
        assert!(files.iter().all(|p| !p.exists()), "run files deleted");
        let mut got = address_tables(&f.db);
        // OUTPUTS and the log compare as for an uninterrupted build (see addresses_built_later_match_live).
        got[3] = want[3].clone();
        assert_eq!(got, want, "{stop_in}: resumed build = live");
    }
}

/// One chain's rows in the file that holds it (SPLITDB).
fn dump_chain(db: &ChainDb, c: u16) -> Vec<(String, Vec<(Vec<u8>, Vec<u8>)>)> {
    let s = db.store(c);
    LOGGED.iter().map(|t| (t.to_string(), s.read(|r| r.scan_prefix(t, &k_chain(c))).unwrap())).collect()
}

#[test]
fn chain_files_shared_split_and_removed() {
    // A fresh home: the chain gets its own file.
    let f = fixture();
    let c = f.p.chain_no;
    let b1 = block(f.g.hash(), vec![tx(&[], &[(5000, p2pkh(1))], 1)], 2);
    f.db.connect_blocks(f.p, &[b1.clone()]).unwrap();
    assert!(f.db.has_own_file(c));
    assert!(f.db.own_path(c).is_file());
    let want = dump_chain(&f.db, c);

    // That file as another home's shared chain.mdbx: an arcade from before SPLITDB.
    let home = tempfile::tempdir().unwrap();
    let shared_path = home.path().join("chain.mdbx");
    f.db.store(c).compact_copy(&shared_path).unwrap();
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(2))], 2)], 3);
    let want2 = {
        let db = ChainDb::open(&shared_path).unwrap();
        assert!(!db.has_own_file(c), "a chain with rows in the shared file stays there");
        assert_eq!(dump_chain(&db, c), want);
        db.connect_blocks(f.p, &[b2.clone()]).unwrap();
        assert!(!db.has_own_file(c));
        dump_chain(&db, c)
    };
    assert!(!home.path().join("chains").exists());

    // Moved out: the copy is checked, and the arcade uses it from the next start.
    let own = home.path().join("chains").join(chain_dir_name(c)).join("chain.mdbx");
    {
        let shared = arcade_store::Store::open_readonly(&shared_path, &CHAIN_SCHEMA).unwrap();
        assert_eq!(crate::split::chains_in(&shared).unwrap(), vec![c]);
        let r = crate::split::split_chain(&shared, &own, c, &|_| {}).unwrap();
        assert!(r.rows() > 0 && own.is_file());
        assert!(crate::split::split_chain(&shared, &own, c, &|_| {}).is_err(), "never over a chain's own file");
    }
    let db = ChainDb::open(&shared_path).unwrap();
    assert!(db.has_own_file(c));
    assert_eq!(dump_chain(&db, c), want2);
    assert_eq!(db.tip(c).unwrap().unwrap().height, 2);
    // New blocks go to the own file; the shared file keeps its old rows.
    let b3 = block(b2.hash(), vec![tx(&[], &[(5000, p2pkh(3))], 3)], 4);
    db.connect_blocks(f.p, &[b3]).unwrap();
    assert_eq!(db.tip(c).unwrap().unwrap().height, 3);
    assert_eq!(db.legacy_store().read(|r| r.get(STATE, &k_state(c, "tip"))).unwrap().map(|v| be_u32_at(&v, 32)), Some(2));

    // Removing the chain: its rows in the shared file, then its own file whole.
    while db.remove_chain_batch(c, 7).unwrap() > 0 {}
    assert!(!own.exists() && !own.parent().unwrap().exists());
    assert!(crate::split::chains_in(&db.legacy_store()).unwrap().is_empty());
    assert_eq!(db.tip(c).unwrap(), None);
}

fn be_u32_at(v: &[u8], i: usize) -> u32 {
    u32::from_be_bytes(v[i..i + 4].try_into().unwrap())
}

/// Run one of the child tests below in a new process.
fn child(test: &str, var: &str, path: &std::path::Path) -> String {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads", "1"])
        .env(var, path)
        .output()
        .unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn stop_leaves_files_a_read_only_open_can_use() {
    // arcaded's stop: flush_all_for_stop, then exit without closing the files. Another process
    // opening them read-only afterwards (arcade-split, the probes) must find nothing to recover.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.mdbx");
    let w = child("tests::stop_child", "ARCADE_STOP_CHILD", &path);
    assert!(w.contains("child stopped"), "{w}");
    let r = child("tests::read_only_open_child", "ARCADE_RO_CHILD", &path);
    assert!(r.contains("child read tip 3"), "{r}");
}

#[test]
fn stop_child() {
    let Some(path) = std::env::var_os("ARCADE_STOP_CHILD") else { return };
    let mut prev = Hash256::ZERO;
    let mut blocks = Vec::new();
    for i in 0..4u32 {
        let b = block(prev, vec![tx(&[], &[(50, p2pkh(i as u8))], i)], i + 1);
        prev = b.hash();
        blocks.push(b);
    }
    let p = params_for(&blocks[0]);
    let db = ChainDb::open(&path).unwrap();
    for b in &blocks {
        db.connect_blocks(p, std::slice::from_ref(b)).unwrap();
    }
    assert!(db.flush_all_for_stop().iter().all(|(_, r)| r.is_ok()));
    println!("child stopped");
    std::process::exit(0);
}

#[test]
fn read_only_open_child() {
    let Some(path) = std::env::var_os("ARCADE_RO_CHILD") else { return };
    let ro = ChainDb::open_readonly(&path).unwrap();
    println!("child read tip {}", ro.tip(PEPECOIN_TEST.chain_no).unwrap().unwrap().height);
}

/// A build from the stored blocks (Addresses added to a stored chain) stopped after its step 1
/// goes on at the next start: the blocks' run files and the record are kept, the blocks aren't
/// read again, and the tables come out as live.
#[test]
fn backfill_build_resumes_after_reading_the_blocks() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;
    for stop_in in ["step 2 of 6", "step 3 of 6"] {
        let f = fixture();
        f.db.set_addresses_off(c).unwrap();
        f.db.connect_blocks(f.p, &blocks).unwrap();
        f.db.set_addresses_on(c).unwrap();
        let tmp = f._dir.path().join("tmp");
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut seen = 0;
        let r = f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
            if s.contains(stop_in) {
                seen += 1;
                if seen == 2 {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });
        assert!(!r.unwrap(), "{stop_in}: stopped part way");
        let files = f.db.addr_resume_files();
        assert!(!files.is_empty() && files.iter().all(|p| p.exists()), "{stop_in}: the blocks' run files kept");
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (mut resumed, mut reread) = (false, false);
        assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
            resumed |= s.contains("going on where the last build stopped");
            reread |= s.contains("reading the stored blocks");
        }).unwrap());
        assert!(resumed && !reread, "{stop_in}: went on without reading the blocks again");
        assert!(!f.db.addresses_pending(c).unwrap(), "{stop_in}: built");
        assert!(f.db.store(c).read(|r| r.get(STATE, &k_state(c, crate::addrbuild::RUNS_STATE))).unwrap().is_none(), "record gone");
        assert!(files.iter().all(|p| !p.exists()), "run files deleted");
        let mut got = address_tables(&f.db);
        got[3] = want[3].clone();
        assert_eq!(got, want, "{stop_in}: resumed backfill build = live");
    }
}

/// Stop a logged build the second time `stop_in` reports; the run files it left.
fn build_stopped_in(f: &Fixture, stop_in: &str) -> Vec<std::path::PathBuf> {
    let tmp = f._dir.path().join("tmp");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut seen = 0;
    let r = f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
        if s.contains(stop_in) {
            seen += 1;
            if seen == 2 {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });
    assert!(!r.unwrap(), "{stop_in}: stopped part way");
    f.db.addr_resume_files()
}

/// A build begun by an older version (run files without a footer, address coins cut from the
/// log) goes on with this one: the older files are read, the logged coin runs are dropped (the
/// coin scan makes those rows from the coins still unspent), and the tables come out as live.
#[test]
fn address_build_goes_on_from_an_older_versions_files() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;
    let f = fixture();
    f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
    crate::addrbuild::LEGACY_RUNS.with(|l| l.set(true));
    let files = build_stopped_in(&f, "step 1 of 6");
    crate::addrbuild::LEGACY_RUNS.with(|l| l.set(false));
    assert!(!files.is_empty() && files.iter().all(|p| std::fs::read(p).unwrap()[..4] != *b"ARUN"), "older-format files");
    // A logged coin run as older versions cut it: a real coin's row with a wrong value (were it
    // merged, the table would differ from live).
    let (k, v) = want[1][0].clone();
    let mut bad = v.clone();
    bad[0] ^= 0xff;
    let mut rec = (k.len() as u16).to_be_bytes().to_vec();
    rec.extend_from_slice(&k);
    rec.extend_from_slice(&bad);
    let mut raw = (rec.len() as u32).to_be_bytes().to_vec();
    raw.extend_from_slice(&rec);
    let old = f._dir.path().join("tmp").join(format!("addr-{c}-log-B-9999.run"));
    std::fs::write(&old, raw).unwrap();
    let sk = k_state(c, crate::addrbuild::RUNS_STATE);
    let mut val = f.db.store(c).read(|r| r.get(STATE, &sk)).unwrap().unwrap();
    val.extend_from_slice(format!("file B {}\n", old.display()).as_bytes());
    f.db.wstore(c).unwrap().write(|w| w.put(STATE, &sk, &val)).unwrap();
    // Goes on: the older files are read, the logged coin run is dropped.
    let tmp = f._dir.path().join("tmp");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let (mut resumed, mut dropped) = (false, false);
    assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |s| {
        resumed |= s.contains("going on where the last build stopped");
        dropped |= s.contains("logged address-coin run files dropped");
    }).unwrap());
    assert!(resumed && dropped && !old.exists(), "resumed, logged coin run dropped");
    assert!(files.iter().all(|p| !p.exists()), "run files deleted");
    let mut got = address_tables(&f.db);
    got[3] = want[3].clone();
    assert_eq!(got, want, "older files, then this version = live");
}

/// Each kind's run files go once its table is written (out of the record first): stopped in
/// step 3, the history runs are gone, the rest are kept, and the build goes on to the same tables.
#[test]
fn address_build_deletes_each_kinds_runs_when_written() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;
    let f = fixture();
    f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
    let tmp = f._dir.path().join("tmp");
    let files = build_stopped_in(&f, "step 3 of 6");
    let on_disk: Vec<String> = std::fs::read_dir(&tmp).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!on_disk.iter().any(|n| n.contains("-H-")), "history runs deleted after step 2: {on_disk:?}");
    assert!(!files.iter().any(|p| p.to_string_lossy().contains("-H-")), "and not in the record");
    assert!(files.iter().any(|p| p.to_string_lossy().contains("-S-")) && files.iter().all(|p| p.exists()), "the rest kept");
    assert!(files.iter().all(|p| std::fs::read(p).unwrap()[..4] == *b"ARUN"), "fixed-size run files");
    assert!(on_disk.iter().any(|n| n.contains(&format!("addr-{c}-coins-B-"))), "address coins from the coin scan");
    assert!(!on_disk.iter().any(|n| n.contains(&format!("addr-{c}-log-B-"))), "none cut from the log");
    let stop = std::sync::atomic::AtomicBool::new(false);
    assert!(f.db.build_addresses(f.p, &tmp, &stop, &mut |_| {}).unwrap());
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0, "every run file gone at the end");
    let mut got = address_tables(&f.db);
    got[3] = want[3].clone();
    assert_eq!(got, want, "= live");
}

/// After step 1 and the tx index, the log is cleared (its rows live in the run files) and the
/// tx rows no longer hold index walks. A run file lost after that stops the build with an error,
/// never a start over from the empty log; turning Addresses off and on rebuilds from the blocks.
#[test]
fn address_build_clears_the_log_early_and_never_starts_over_without_it() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;
    let f = fixture();
    f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
    let files = build_stopped_in(&f, "step 2 of 6");
    let marker = k_state(c, crate::addrbuild::LOG_CLEARED);
    assert!(f.db.store(c).read(|r| r.get(STATE, &marker)).unwrap().is_some(), "log cleared, recorded");
    assert!(f.db.store(c).read(|r| r.scan_prefix(ADDR_LOG, b"")).unwrap().is_empty(), "log empty");
    assert!(!f.db.txs_pending(c).unwrap(), "tx rows written first: walks no longer wait");
    assert!(f.db.addresses_pending(c).unwrap());
    // A run file goes missing: an error, nothing deleted, still pending.
    let lost = files.iter().find(|p| p.to_string_lossy().contains("-S-")).unwrap().clone();
    std::fs::remove_file(&lost).unwrap();
    let tmp = f._dir.path().join("tmp");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let e = f.db.build_addresses(f.p, &tmp, &stop, &mut |_| {}).expect_err("no start over").to_string();
    assert!(e.contains("off and on") && e.contains("missing"), "{e}");
    assert!(files.iter().filter(|p| **p != lost).all(|p| p.exists()), "the other run files kept");
    assert!(f.db.addresses_pending(c).unwrap(), "still pending");
    // Off and on: built from the stored blocks, = live.
    f.db.set_addresses_off(c).unwrap();
    while f.db.clear_address_rows_batch(c, 1000).unwrap() > 0 {}
    assert!(f.db.store(c).read(|r| r.get(STATE, &marker)).unwrap().is_none(), "marker gone with the index");
    f.db.set_addresses_on(c).unwrap();
    build(&f);
    let mut got = address_tables(&f.db);
    got[3] = want[3].clone();
    assert_eq!(got, want, "rebuilt from the blocks = live");

    // Straight through: marker gone at the end, tables = live.
    let f = fixture();
    f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
    build(&f);
    assert!(f.db.store(c).read(|r| r.get(STATE, &marker)).unwrap().is_none(), "marker cleared when done");
    let mut got = address_tables(&f.db);
    got[3] = want[3].clone();
    assert_eq!(got, want, "= live");
}

/// The log is kept when the run files don't hold the rows step 1 recorded.
#[test]
fn address_build_keeps_the_log_when_run_counts_differ() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    let c = live.p.chain_no;
    let f = fixture();
    f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
    build_stopped_in(&f, "step 1 of 6");
    let sk = k_state(c, crate::addrbuild::RUNS_STATE);
    let val = String::from_utf8(f.db.store(c).read(|r| r.get(STATE, &sk)).unwrap().unwrap()).unwrap();
    let val: String = val.lines().map(|l| if let Some(n) = l.strip_prefix("counts ") {
        let mut v: Vec<u64> = n.split(' ').map(|x| x.parse().unwrap()).collect();
        v[1] += 1;
        format!("counts {} {} {} {}\n", v[0], v[1], v[2], v[3])
    } else { format!("{l}\n") }).collect();
    f.db.wstore(c).unwrap().write(|w| w.put(STATE, &sk, val.as_bytes())).unwrap();
    let log_rows = f.db.store(c).read(|r| r.scan_prefix(ADDR_LOG, b"")).unwrap().len();
    let tmp = f._dir.path().join("tmp");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let e = f.db.build_addresses(f.p, &tmp, &stop, &mut |_| {}).expect_err("counts differ").to_string();
    assert!(e.contains("log is kept"), "{e}");
    assert_eq!(f.db.store(c).read(|r| r.scan_prefix(ADDR_LOG, b"")).unwrap().len(), log_rows, "log untouched");
    assert!(f.db.store(c).read(|r| r.get(STATE, &k_state(c, crate::addrbuild::LOG_CLEARED))).unwrap().is_none());
}

/// A damaged or cut-short run file stops the build with an error (never a shorter index).
#[test]
fn address_build_refuses_a_damaged_run_file() {
    let live = fixture();
    let blocks = busy_chain(&live.g, 40);
    let c = live.p.chain_no;
    for how in ["flip", "cut"] {
        let f = fixture();
        f.db.connect_blocks_with(f.p, &blocks, true, true).unwrap();
        let files = build_stopped_in(&f, "step 1 of 6");
        let p = files.iter().find(|p| p.to_string_lossy().contains("-H-")).expect("a history run").clone();
        let mut raw = std::fs::read(&p).unwrap();
        match how {
            "flip" => {
                let i = 12 + (raw.len() - 28) / 2;
                raw[i] ^= 0x01;
            }
            _ => {
                raw.remove(20);
            }
        }
        std::fs::write(&p, raw).unwrap();
        let tmp = f._dir.path().join("tmp");
        let stop = std::sync::atomic::AtomicBool::new(false);
        let e = f.db.build_addresses(f.p, &tmp, &stop, &mut |_| {}).expect_err(how).to_string();
        assert!(e.contains("run file") && (e.contains("damaged") || e.contains("cut short")), "{how}: {e}");
        assert!(f.db.addresses_pending(c).unwrap(), "{how}: still pending");
    }
}

/// TXS_PENDING (tx index rows still in the log) holds every protocol index walk. Removing the
/// Addresses index mid-way moves those rows to the tx index; the flag goes with the last of
/// them, and a stale flag is cleared by repair_txs_pending, never a real one.
#[test]
fn txs_pending_cleared_when_addresses_removed() {
    let f = fixture();
    let c = f.p.chain_no;
    let blocks = busy_chain(&f.g, 40);
    f.db.set_coin_cache_mb(1024);
    for part in blocks.chunks(7) {
        f.db.connect_blocks_with(f.p, part, true, true).unwrap();
    }
    f.db.flush_coins(c).unwrap();
    assert!(f.db.txs_pending(c).unwrap(), "rows put off");
    assert!(!f.db.repair_txs_pending(c).unwrap(), "a real flag (a build pending) is left alone");
    assert!(f.db.txs_pending(c).unwrap());
    // Removed before it was built.
    f.db.set_addresses_off(c).unwrap();
    while f.db.clear_address_rows_batch(c, 50).unwrap() > 0 {}
    assert!(!f.db.txs_pending(c).unwrap(), "cleared with the log");
    // A stale flag (left by an older version): cleared by the repair.
    f.db.wstore(c).unwrap().write(|w| w.put(STATE, &k_state(c, crate::addrbuild::TXS_PENDING), b"1")).unwrap();
    assert!(f.db.repair_txs_pending(c).unwrap(), "stale flag cleared");
    assert!(!f.db.txs_pending(c).unwrap());
}

/// On a chain nobody can stake on, only a block's first transaction waits to mature: one with an empty first output, as a
/// coinstake has, is spent in the next block like any other. The coinbase itself still waits.
#[test]
fn an_empty_first_output_is_spent_at_once_where_nothing_is_staked() {
    let f = fixture();
    let mut p = f.p.clone();
    p.value_rules = Some(arcade_chain::params::ValueRules { max_money: 1_000_000, subsidy: |_, _| 50, maturity: |_| 2, pegout_maturity: 0, coinbase_rule: None, stake_reward: None, enforced: true });
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let cb = tx(&[], &[(50, p2pkh(1))], 1);
    let b1 = block(f.g.hash(), vec![cb.clone()], 1);
    let b2 = block(b1.hash(), vec![tx(&[], &[(50, p2pkh(2))], 2)], 2);
    let shaped = tx(&[(cb.txid, 0)], &[(0, vec![]), (50, p2pkh(3))], 3);
    assert!(shaped.is_coinstake());
    let b3 = block(b2.hash(), vec![tx(&[], &[(50, p2pkh(4))], 4), shaped.clone()], 3);
    f.db.connect_blocks(p, &[b1, b2, b3.clone()]).unwrap();
    let b4 = block(b3.hash(), vec![tx(&[], &[(50, p2pkh(5))], 5), tx(&[(shaped.txid, 1)], &[(50, p2pkh(6))], 6)], 4);
    f.db.connect_blocks(p, &[b4.clone()]).unwrap();
    // The same when one transaction is looked at alone: neither coin waits, while a coinbase's does.
    let waits = |t: &Tx| {
        let (b, _) = f.db.tx_location(p, &t.txid).unwrap().unwrap();
        f.db.spent_coins(p, t, b).unwrap()[0].as_ref().unwrap().coinbase
    };
    assert!(!waits(&b4.txs[1]) && waits(&shaped));
    let early = tx(&[(b4.txs[0].txid, 0)], &[(50, p2pkh(7))], 7);
    match f.db.connect_blocks(p, &[block(b4.hash(), vec![tx(&[], &[(50, p2pkh(8))], 8), early], 5)]) {
        Err(arcade_store::StoreError::InvalidBlock { why, .. }) => assert!(why.contains("premature-spend"), "{why}"),
        other => panic!("{other:?}"),
    }
}

/// The coin rules, where a chain has them: maturity, a transaction paying out no more than it
/// spends, and the coinbase paying at most the subsidy plus the fees. A block breaking one is
/// an InvalidBlock (never connected), and nothing of it is kept.
#[test]
fn coin_rules_refuse_what_core_refuses() {
    let f = fixture();
    let mut p = f.p.clone();
    p.value_rules = Some(arcade_chain::params::ValueRules { max_money: 1_000_000, subsidy: |_, _| 50, maturity: |_| 2, pegout_maturity: 0, coinbase_rule: None, stake_reward: None, enforced: true });
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let invalid = |r: arcade_store::Result<Tip>, want: &str| match r {
        Err(arcade_store::StoreError::InvalidBlock { why, .. }) => assert!(why.contains(want), "{why}"),
        other => panic!("expected InvalidBlock ({want}), got {other:?}"),
    };
    let cb1 = tx(&[], &[(50, p2pkh(1))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    f.db.connect_blocks(p, &[b1.clone()]).unwrap();

    // Height 2: one block after it was made, the coinbase hasn't matured.
    let early = tx(&[(cb1.txid, 0)], &[(49, p2pkh(2))], 0);
    invalid(f.db.connect_blocks(p, &[block(b1.hash(), vec![tx(&[], &[(50, p2pkh(3))], 2), early.clone()], 3)]), "premature-spend");
    let b2 = block(b1.hash(), vec![tx(&[], &[(50, p2pkh(3))], 2)], 3);
    f.db.connect_blocks(p, &[b2.clone()]).unwrap();

    // Height 3: matured. Paying out more than it holds, or a coinbase over subsidy + fee, is refused.
    let over = tx(&[(cb1.txid, 0)], &[(51, p2pkh(2))], 0);
    invalid(f.db.connect_blocks(p, &[block(b2.hash(), vec![tx(&[], &[(50, p2pkh(3))], 3), over], 4)]), "in-belowout");
    invalid(f.db.connect_blocks(p, &[block(b2.hash(), vec![tx(&[], &[(52, p2pkh(3))], 3), early.clone()], 4)]), "bad-cb-amount");
    invalid(f.db.connect_blocks(p, &[block(b2.hash(), vec![tx(&[], &[(2_000_000, p2pkh(3))], 3)], 4)]), "out of range");
    // Subsidy 50 + fee 1 exactly: fine.
    let tip = f.db.connect_blocks(p, &[block(b2.hash(), vec![tx(&[], &[(51, p2pkh(3))], 3), early], 4)]).unwrap();
    assert_eq!(tip.height, 3);
}

/// Rules not switched on are watched: a block breaking them is still connected, and the chain's
/// rule watch report counts it (and takes it back out when the block is disconnected).
#[test]
fn rules_not_switched_on_are_watched_not_enforced() {
    let f = fixture();
    let mut p = f.p.clone();
    p.value_rules = Some(arcade_chain::params::ValueRules { max_money: 1_000_000, subsidy: |_, _| 50, maturity: |_| 2, pegout_maturity: 0, coinbase_rule: None, stake_reward: None, enforced: false });
    let p: &'static ChainParams = Box::leak(Box::new(p));
    let c = p.chain_no;
    let b1 = block(f.g.hash(), vec![tx(&[], &[(50, p2pkh(1))], 1)], 2);
    let b2 = block(b1.hash(), vec![tx(&[], &[(49, p2pkh(2))], 2)], 3);
    f.db.connect_blocks(p, &[b1.clone(), b2.clone()]).unwrap();
    let w = f.db.rule_watch(c).unwrap().unwrap();
    assert_eq!((w.ranges.clone(), w.checked, w.full_reward, w.broken), (vec![(1, 2)], 2, 1, 0));
    // Over the subsidy: kept (the rule isn't on), written down.
    let b3 = block(b2.hash(), vec![tx(&[], &[(60, p2pkh(3))], 3)], 4);
    assert_eq!(f.db.connect_blocks(p, &[b3.clone()]).unwrap().height, 3);
    let w = f.db.rule_watch(c).unwrap().unwrap();
    assert_eq!((w.checked, w.broken), (3, 1));
    assert_eq!(w.first[0].0, 3);
    assert_eq!(w.first[0].1, b3.hash());
    assert!(w.first[0].2.contains("bad-cb-amount"), "{:?}", w.first);
    // Disconnecting it takes the count back out.
    f.db.disconnect_tip(c).unwrap();
    let w = f.db.rule_watch(c).unwrap().unwrap();
    assert_eq!((w.checked, w.broken), (2, 0));
}

/// Only Core's unspendable outputs are left out of the coins (OP_RETURN, or a script over
/// MAX_SCRIPT_SIZE). 0 coins to an empty script is a coin anyone can spend, and a block spending
/// it is valid (Bitcoin block 310272 spends one from block 301450).
#[test]
fn an_empty_script_with_no_coins_is_still_a_coin() {
    use crate::db::{is_unspendable, MAX_SCRIPT_SIZE};
    assert!(!is_unspendable(0, &[]));
    assert!(!is_unspendable(5, &[]));
    assert!(is_unspendable(0, &[0x6a, 0x01, 0x00]));
    assert!(!is_unspendable(0, &vec![0x51; MAX_SCRIPT_SIZE]));
    assert!(is_unspendable(0, &vec![0x51; MAX_SCRIPT_SIZE + 1]));

    let f = fixture();
    let cb1 = tx(&[], &[(50, p2pkh(1)), (0, Vec::new()), (0, vec![0x6a, 0x01, 0x07])], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    f.db.connect_blocks(f.p, &[b1.clone()]).unwrap();
    let op = |vout| arcade_chain::OutPoint { txid: cb1.txid, vout };
    assert!(f.db.coin(f.p, &op(1)).unwrap().is_some_and(|c| c.value == 0 && c.script.is_empty()), "the empty output is a coin");
    assert!(f.db.coin(f.p, &op(2)).unwrap().is_none(), "OP_RETURN is no coin");

    let spend = tx(&[(cb1.txid, 1)], &[(0, p2pkh(2))], 0);
    let b2 = block(b1.hash(), vec![tx(&[], &[(50, p2pkh(3))], 2), spend], 3);
    assert_eq!(f.db.connect_blocks(f.p, &[b2]).unwrap().height, 2);
    assert!(f.db.coin(f.p, &op(1)).unwrap().is_none(), "spent");
}

/// A chain's file moved to another drive (docs/CHAINDRIVES.md) while the database stays open:
/// every row comes along, the chain goes on syncing there, a fresh open finds it through its
/// place file, and it moves back home; removing the chain deletes it where it is.
#[test]
fn a_chain_moves_to_another_drive_and_back() {
    let f = fixture();
    let c = f.p.chain_no;
    let blocks = busy_chain(&f.g, 30);
    f.db.connect_blocks(f.p, &blocks[..20]).unwrap();
    let before = dump_chain(&f.db, c);
    let home = f.db.own_dir(c);
    assert!(home.join("chain.mdbx").is_file() && !f.db.placed_elsewhere(c));

    let drive = tempfile::tempdir().unwrap();
    let to = drive.path().join("arcade-chains").join("x");
    let mut copied = None;
    assert_eq!(f.db.relocate(c, Some(&to), |p| copied = Some(p.to_path_buf())).unwrap(), to);
    assert_eq!(copied.unwrap(), to.join("chain.mdbx.part"));
    assert!(f.db.placed_elsewhere(c) && f.db.own_dir(c) == to && to.join("chain.mdbx").is_file());
    assert!(!home.exists(), "the old copy is deleted");
    assert_eq!(dump_chain(&f.db, c), before, "every row came along");
    assert!(f.db.relocate(c, Some(&to), |_| {}).is_err(), "already there");

    // It syncs on in its new place, and a fresh open finds it there.
    f.db.connect_blocks(f.p, &blocks[20..]).unwrap();
    let after = dump_chain(&f.db, c);
    let path = f._dir.path().join("chain.mdbx");
    drop(f.db);
    let db = ChainDb::open(&path).unwrap();
    assert_eq!(db.tip(c).unwrap().unwrap().height, 30);
    assert_eq!(dump_chain(&db, c), after);

    // Back home.
    assert_eq!(db.relocate(c, None, |_| {}).unwrap(), home);
    assert!(!db.placed_elsewhere(c) && home.join("chain.mdbx").is_file() && !to.exists());
    assert_eq!(dump_chain(&db, c), after);
    let spend = blocks[29].txs[1].inputs[0].prevout;
    assert!(db.coin(f.p, &spend).unwrap().is_none(), "spent coins stay spent");

    // A place chosen before the first write: the file starts there; removal deletes it there.
    db.relocate(c, Some(&to), |_| {}).unwrap();
    while db.remove_chain_batch(c, 10_000).unwrap() > 0 {}
    assert!(!to.exists() && !db.placed_elsewhere(c));
    db.set_place(c, Some(&to)).unwrap();
    std::fs::remove_dir(&to).unwrap();
    assert!(db.connect_blocks(f.p, &[f.g.clone()]).is_err(), "drive gone: refused, not started over");
    db.set_place(c, Some(&to)).unwrap();
    db.connect_blocks(f.p, &[f.g.clone()]).unwrap();
    assert!(to.join("chain.mdbx").is_file(), "its first write is on the chosen drive");
}

/// Windows (PR #160): a chain's old folder can outlive a move away while a reader still holds
/// its file. Nothing uses it (the place file names the chain's folder), and a move home clears
/// it instead of failing on it.
#[test]
fn a_home_folder_left_by_a_move_away_does_not_stop_the_move_home() {
    let f = fixture();
    let c = f.p.chain_no;
    let blocks = busy_chain(&f.g, 10);
    f.db.connect_blocks(f.p, &blocks).unwrap();
    let before = dump_chain(&f.db, c);
    let home = f.db.own_dir(c);
    let drive = tempfile::tempdir().unwrap();
    let to = drive.path().join("arcade-chains").join("x");
    f.db.relocate(c, Some(&to), |_| {}).unwrap();
    // As left on Windows when the old file was still open: the folder and a stale file in it.
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("chain.mdbx"), b"stale").unwrap();
    assert_eq!(f.db.own_dir(c), to, "the place file wins over a folder left at home");
    assert_eq!(dump_chain(&f.db, c), before);
    assert_eq!(f.db.relocate(c, None, |_| {}).unwrap(), home);
    assert!(!f.db.placed_elsewhere(c) && !to.exists());
    assert_eq!(dump_chain(&f.db, c), before, "the moved copy came home, not the stale file");
}

/// One chain's damaged own file doesn't stop the databases opening (ARCADE issue #18): it is set aside as
/// chain.mdbx.corrupt-<time>, the chain reads as empty, and it can be written again.
#[test]
fn a_damaged_chain_file_is_set_aside_not_fatal() {
    let Fixture { _dir: dir, db, p, g } = fixture();
    let c = p.chain_no;
    let own = db.own_path(c);
    assert!(db.has_own_file(c));
    drop(db);
    std::fs::write(&own, vec![0xA5u8; 1 << 16]).unwrap();
    let db = ChainDb::open(dir.path().join("chain.mdbx")).expect("opens with the damaged file set aside");
    assert!(!db.has_own_file(c) && !own.exists(), "the damaged file is out of the way");
    let aside: Vec<_> = std::fs::read_dir(own.parent().unwrap()).unwrap().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("chain.mdbx.corrupt-")).collect();
    assert_eq!(aside.len(), 1, "kept, not deleted");
    assert_eq!(std::fs::read(aside[0].path()).unwrap(), vec![0xA5u8; 1 << 16]);
    assert!(dump_chain(&db, c).iter().all(|(_, rows)| rows.is_empty()), "the chain starts over empty");
    db.connect_blocks(p, &[g]).unwrap();
    assert!(db.has_own_file(c), "and syncs again into a new file");
}

#[test]
fn a_stop_doesnt_wait_forever_on_a_stuck_batch() {
    // The JB20B (2026-11-17): a chain thread stuck inside one long step held its batch for hours, and the stop waited
    // on it with every other chain's sync already halted. Now that chain is left for the next start to wind back.
    let dir = tempfile::tempdir().unwrap();
    let mut prev = Hash256::ZERO;
    let mut blocks = Vec::new();
    for i in 0..3u32 {
        let b = block(prev, vec![tx(&[], &[(50, p2pkh(i as u8))], i)], i + 1);
        prev = b.hash();
        blocks.push(b);
    }
    let p = params_for(&blocks[0]);
    let db = std::sync::Arc::new(ChainDb::open(&dir.path().join("chain.mdbx")).unwrap());
    // Catching up (deferred, coin cache on): the coins wait in the cache for a flush.
    db.set_coin_cache_mb(16);
    for b in &blocks {
        db.connect_blocks_checked(p, std::slice::from_ref(b), true).unwrap();
    }
    assert!(!db.coins_settled(p.chain_no), "a cache to write");
    let lock = db.batch_of(&db.store(p.chain_no));
    let (held, release) = (std::sync::mpsc::channel::<()>(), std::sync::mpsc::channel::<()>());
    let stuck = std::thread::spawn(move || {
        let _g = lock.lock().unwrap();
        held.0.send(()).unwrap();
        let _ = release.1.recv();
    });
    held.1.recv().unwrap();
    let t = std::time::Instant::now();
    let out = db.flush_all_for_stop_within(std::time::Duration::from_millis(300));
    assert!(t.elapsed() < std::time::Duration::from_secs(5), "didn't wait on the stuck batch");
    let r = out.iter().find(|(c, _)| *c == p.chain_no).expect("the chain is reported");
    assert!(r.1.as_ref().is_err_and(|e| e.to_string().contains("still busy")), "{:?}", r.1);
    assert!(!db.coins_settled(p.chain_no), "left unwritten");
    release.0.send(()).unwrap();
    stuck.join().unwrap();
    // Free again: it is written.
    assert!(db.flush_all_for_stop().iter().all(|(_, r)| r.is_ok()));
    assert!(db.coins_settled(p.chain_no));
}

#[test]
fn one_chain_busy_doesnt_stop_another() {
    // The JB20B (2026-11-17): one lock held every chain's coin cache, taken for a whole batch, so Litecoin's batches of
    // minutes stopped every other chain. Each chain's cache has its own lock now.
    let dir = tempfile::tempdir().unwrap();
    let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(1))], 0)], 1);
    let pa = params_for(&g);
    let pb: &'static ChainParams = {
        let mut p = pa.clone();
        p.chain_no = pa.chain_no + 1;
        p.key = "otherchain";
        Box::leak(Box::new(p))
    };
    let db = std::sync::Arc::new(ChainDb::open(&dir.path().join("chain.mdbx")).unwrap());
    db.set_coin_cache_mb(16);
    db.connect_blocks_checked(pa, std::slice::from_ref(&g), true).unwrap();
    // Chain A's cache held, as by a batch that takes long.
    let a = db.cache_of(pa.chain_no);
    let _busy = a.lock().unwrap();
    // Chain B connects meanwhile, and the stop's check on A doesn't wait for it.
    let db2 = db.clone();
    let gb = g.clone();
    let t = std::time::Instant::now();
    let h = std::thread::spawn(move || db2.connect_blocks_checked(pb, std::slice::from_ref(&gb), true).map(|t| t.height));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !h.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(h.is_finished(), "chain B waited on chain A's cache");
    assert_eq!(h.join().unwrap().unwrap(), 0);
    assert!(t.elapsed() < std::time::Duration::from_secs(10));
    assert!(!db.coins_settled(pa.chain_no), "busy counts as not settled, without waiting");
}

/// Every row the init build's one pass gives for a stored chain: its tx index rows and coin set.
type PassRows = (Vec<(Vec<u8>, Vec<u8>)>, Vec<(Vec<u8>, Vec<u8>)>);
fn pass_rows(db: &ChainDb, p: &ChainParams, tmp: &std::path::Path, note: &mut dyn FnMut(String)) -> PassRows {
    let to = db.tip(p.chain_no).unwrap().unwrap().height;
    let plan = crate::initpass::Plan { from: 1, to, txs_from: Some(1), rules_from: None, coins: true, budget: usize::MAX, threads: 2, all_scripts: false, join: None, feed: None };
    let r = db.init_pass(p, &plan, tmp, &std::sync::atomic::AtomicBool::new(false), note).unwrap();
    let mut txs = Vec::new();
    let mut s = r.txs.unwrap();
    while let Some(kv) = s.next_kv().unwrap() {
        txs.push(kv);
    }
    let crate::initpass::Coins::Mem(coins) = r.coins else { panic!("the coin set in memory") };
    (txs, coins.collect())
}

/// Passes over the stored blocks read ahead on a file libmdbx reads at random (one bigger than
/// memory), set it back after, and give the same rows either way (arcade_store::Streaming).
#[test]
fn block_passes_read_ahead_and_give_the_same_rows() {
    let live = fixture();
    let blocks = join_chain(&live.g);
    live.db.connect_blocks(live.p, &blocks).unwrap();
    let want = address_tables(&live.db);
    let c = live.p.chain_no;
    let linux = cfg!(target_os = "linux");
    let mut first: Option<PassRows> = None;
    for stream in [false, true] {
        let f = fixture();
        f.db.set_addresses_off(c).unwrap();
        f.db.connect_blocks(f.p, &blocks).unwrap();
        f.db.set_addresses_on(c).unwrap();
        let s = f.db.store(c);
        s.read_at_random_as_if_big();
        assert_eq!(s.reads_at_random(), linux, "as on a big file");
        f.db.set_stream_reads(stream);
        let mut during = None;
        let rows = pass_rows(&f.db, f.p, &f._dir.path().join("pass"), &mut |_| {
            during.get_or_insert(s.reads_at_random());
        });
        assert_eq!(during, Some(linux && !stream), "stream {stream}: random reads during the pass only when off");
        assert_eq!(s.reads_at_random(), linux, "stream {stream}: random reads again after the pass");
        assert!(!rows.0.is_empty() && !rows.1.is_empty());
        match &first {
            None => first = Some(rows),
            Some(r) => assert_eq!(&rows, r, "the pass's rows with and without reading ahead"),
        }
        build(&f);
        assert_eq!(address_tables(&f.db), want, "stream {stream}: the address build's tables");
        assert_eq!(s.reads_at_random(), linux, "stream {stream}: random reads again after the build");
        // Passes at once: the last to end sets it back.
        let (a, b) = (s.streaming(), s.streaming());
        drop(a);
        assert!(!s.reads_at_random(), "one pass still running");
        drop(b);
        assert_eq!(s.reads_at_random(), linux);
    }
}

/// A chain of `n` blocks of `per` transactions of about 3 KB each (for timing reads).
fn big_chain(g: &Block, n: u32, per: u32) -> Vec<Block> {
    let mut prev = g.hash();
    let mut out = Vec::new();
    for h in 1..=n {
        let cb = tx(&[], &[(1_000_000, p2pkh((h % 5) as u8))], h);
        let mut src = (cb.txid, 1_000_000u64);
        let mut txs = vec![cb];
        for k in 0..per {
            let mut pad = vec![0x6a, 0x4d, 0xb8, 0x0b];
            pad.extend(std::iter::repeat_n((k as u8) ^ (h as u8), 3000));
            let t = tx(&[(src.0, 0)], &[(src.1 - 1, p2pkh((k % 5) as u8)), (0, pad)], 0);
            src = (t.txid, src.1 - 1);
            txs.push(t);
        }
        let b = block(prev, txs, 100 + h);
        prev = b.hash();
        out.push(b);
    }
    out
}

/// Timing of the init build's one pass with the address build's extract in it (then step 1 goes
/// on with its merges only) against the pass alone and step 1's own read (ARCADE_IX_ONE_PASS=0),
/// on a file read at random, each from a cold page cache. Run by hand:
/// `cargo test -p arcade-chaindb --release ix_one_pass_timing -- --ignored --nocapture`
// Drops the page cache with posix_fadvise: Linux only (Windows and macOS have none).
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn ix_one_pass_timing() {
    let n: u32 = std::env::var("ARCADE_BENCH_BLOCKS").ok().and_then(|v| v.parse().ok()).unwrap_or(990);
    let per: u32 = std::env::var("ARCADE_BENCH_TXS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let base = std::env::var("ARCADE_BENCH_DIR").unwrap_or_else(|_| ".".into());
    let _ = std::fs::create_dir_all(&base);
    let dir = tempfile::tempdir_in(base).unwrap();
    let path = dir.path().join("chain.mdbx");
    let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
    let p = params_for(&g);
    let c = p.chain_no;
    {
        let db = ChainDb::open(&path).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        db.set_addresses_off(c).unwrap();
        for part in big_chain(&g, n, per).chunks(100) {
            db.connect_blocks(p, part).unwrap();
        }
        db.set_addresses_on(c).unwrap();
    }
    crate::ixinit::TEST_SPAN.store(16, std::sync::atomic::Ordering::Relaxed);
    crate::ixinit::TEST_RUN_BYTES.store(1 << 20, std::sync::atomic::Ordering::Relaxed);
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let mut dirs = vec![dir.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "mdbx") {
                files.push(p);
            }
        }
    }
    let cold = || {
        use std::os::unix::io::AsRawFd;
        for path in &files {
            let f = std::fs::File::open(path).unwrap();
            f.sync_all().unwrap();
            assert_eq!(unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) }, 0);
        }
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut times: std::collections::BTreeMap<(bool, &str), Vec<f64>> = Default::default();
    for rep in 0..5 {
        for on in if rep % 2 == 0 { [false, true] } else { [true, false] } {
            cold();
            let db = ChainDb::open(&path).unwrap();
            db.store(c).read_at_random_as_if_big();
            db.set_addr_join(true);
            db.set_ix_checkpoint(n);
            let tmp = dir.path().join("tmp");
            std::fs::create_dir_all(&tmp).unwrap();
            if on {
                db.set_ix_one_pass(c, Some(tmp.clone()));
            }
            let t = std::time::Instant::now();
            let (_, recorded) = db.ix_one_pass_read(p, &dir.path().join("pass")).unwrap();
            assert_eq!(recorded, on);
            let pass = t.elapsed().as_secs_f64();
            // On a real chain the file is far bigger than memory: step 1's read starts cold.
            cold();
            let t = std::time::Instant::now();
            let (runs, _) = db.address_runs_by_join(p, n, &tmp, &stop, &mut |_| {}).unwrap().unwrap();
            let step1 = t.elapsed().as_secs_f64();
            assert!(!runs.is_empty());
            db.x_clear(c).unwrap();
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::remove_dir_all(dir.path().join("pass"));
            eprintln!("rep {rep} one pass {on}: pass {pass:.2} s + step 1 {step1:.2} s = {:.2} s", pass + step1);
            for (what, v) in [("pass", pass), ("step 1", step1), ("both", pass + step1)] {
                times.entry((on, what)).or_default().push(v);
            }
        }
    }
    for ((on, what), v) in &times {
        let mut v = v.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        eprintln!("one pass {on} {what}: median {:.2} s (runs {v:?})", v[v.len() / 2]);
    }
}

/// Timing of the address build's step 1 by the join with its checkpoints (docs/INDEXINIT.md §5)
/// and without (ARCADE_IX_RESUME=0), on a file read at random (as libmdbx reads one bigger than
/// memory), each from a cold page cache. Spans of 16 heights and a checkpoint every quarter of
/// the chain: each reader has ~2 whole spans a round (a Dogecoin round ~60), so the wait at
/// each round's end weighs far more here than on a real chain. Run by hand:
/// `cargo test -p arcade-chaindb --release ix_resume_timing -- --ignored --nocapture`
// Drops the page cache with posix_fadvise: Linux only (Windows and macOS have none).
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn ix_resume_timing() {
    let n: u32 = std::env::var("ARCADE_BENCH_BLOCKS").ok().and_then(|v| v.parse().ok()).unwrap_or(990);
    let per: u32 = std::env::var("ARCADE_BENCH_TXS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let rounds: u32 = std::env::var("ARCADE_BENCH_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let base = std::env::var("ARCADE_BENCH_DIR").unwrap_or_else(|_| ".".into());
    let _ = std::fs::create_dir_all(&base);
    let dir = tempfile::tempdir_in(base).unwrap();
    let path = dir.path().join("chain.mdbx");
    let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
    let p = params_for(&g);
    let c = p.chain_no;
    {
        let db = ChainDb::open(&path).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        db.set_addresses_off(c).unwrap();
        for part in big_chain(&g, n, per).chunks(100) {
            db.connect_blocks(p, part).unwrap();
        }
        db.set_addresses_on(c).unwrap();
    }
    crate::ixinit::TEST_SPAN.store(std::env::var("ARCADE_BENCH_SPAN").ok().and_then(|v| v.parse().ok()).unwrap_or(16), std::sync::atomic::Ordering::Relaxed);
    crate::ixinit::TEST_RUN_BYTES.store(std::env::var("ARCADE_BENCH_RUN_KB").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(1024) << 10, std::sync::atomic::Ordering::Relaxed);
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let mut dirs = vec![dir.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "mdbx") {
                files.push(p);
            }
        }
    }
    let cold = || {
        use std::os::unix::io::AsRawFd;
        for path in &files {
            let f = std::fs::File::open(path).unwrap();
            f.sync_all().unwrap();
            assert_eq!(unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) }, 0);
        }
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut times: std::collections::BTreeMap<bool, Vec<f64>> = Default::default();
    for rep in 0..5 {
        for on in if rep % 2 == 0 { [false, true] } else { [true, false] } {
            cold();
            let db = ChainDb::open(&path).unwrap();
            db.store(c).read_at_random_as_if_big();
            db.set_addr_join(true);
            db.set_ix_resume(Some(on));
            db.set_ix_checkpoint(n.div_ceil(rounds));
            let tmp = dir.path().join("tmp");
            std::fs::create_dir_all(&tmp).unwrap();
            let t = std::time::Instant::now();
            let (runs, _) = db.address_runs_by_join(p, n, &tmp, &stop, &mut |_| {}).unwrap().unwrap();
            let s = t.elapsed().as_secs_f64();
            assert!(!runs.is_empty());
            db.x_clear(c).unwrap();
            let _ = std::fs::remove_dir_all(&tmp);
            eprintln!("rep {rep} checkpoints {on}: {s:.2} s");
            times.entry(on).or_default().push(s);
        }
    }
    for (on, v) in &times {
        let mut v = v.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        eprintln!("checkpoints {on}: median {:.2} s (runs {v:?})", v[v.len() / 2]);
    }
}

/// Timing of the block passes (the init build's pass, the extracts' read) on a file read at random (as libmdbx reads one bigger than
/// memory), with and without reading ahead, each from a cold page cache. Run by hand:
/// `cargo test -p arcade-chaindb --release stream_reads_timing -- --ignored --nocapture`
/// (ARCADE_BENCH_BLOCKS, under 1000 as the test blocks are version 1, and ARCADE_BENCH_TXS
/// for the chain's size).
// Drops the page cache with posix_fadvise: Linux only (Windows and macOS have none).
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn stream_reads_timing() {
    let n: u32 = std::env::var("ARCADE_BENCH_BLOCKS").ok().and_then(|v| v.parse().ok()).unwrap_or(990);
    let per: u32 = std::env::var("ARCADE_BENCH_TXS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let dir = tempfile::tempdir_in(std::env::var("ARCADE_BENCH_DIR").unwrap_or_else(|_| ".".into())).unwrap();
    let path = dir.path().join("chain.mdbx");
    let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
    let p = params_for(&g);
    let c = p.chain_no;
    {
        let db = ChainDb::open(&path).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        db.set_addresses_off(c).unwrap();
        for part in big_chain(&g, n, per).chunks(100) {
            db.connect_blocks(p, part).unwrap();
        }
        db.set_addresses_on(c).unwrap();
    }
    // The chain's own file and the shared one.
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let mut dirs = vec![dir.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "mdbx") {
                files.push(p);
            }
        }
    }
    let size: u64 = files.iter().map(|f| std::fs::metadata(f).unwrap().len()).sum();
    eprintln!("bench chain: {n} blocks x {per} txs, {} files {} MB", files.len(), size >> 20);
    let cold = || {
        use std::os::unix::io::AsRawFd;
        for path in &files {
            let f = std::fs::File::open(path).unwrap();
            f.sync_all().unwrap();
            let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
            assert_eq!(rc, 0);
        }
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut times: std::collections::BTreeMap<(&str, bool), Vec<f64>> = Default::default();
    for rep in 0..3 {
        let order = if rep % 2 == 0 { [false, true] } else { [true, false] };
        for stream in order {
            for what in ["init pass", "extract read"] {
                cold();
                let db = ChainDb::open(&path).unwrap();
                db.store(c).read_at_random_as_if_big();
                db.set_stream_reads(stream);
                let tmp = dir.path().join("tmp");
                let t = std::time::Instant::now();
                if what == "init pass" {
                    pass_rows(&db, p, &tmp, &mut |_| {});
                } else {
                    // The extract's read (its run files are cut small in a test build).
                    let each = |n: &mut u64, _h: u32, _b: u32, txs: &[(u32, Vec<u8>)]| -> arcade_store::Result<()> {
                        for (_, raw) in txs {
                            *n += Tx::parse_with(raw, &p.format).unwrap().outputs.len() as u64;
                        }
                        Ok(())
                    };
                    assert!(crate::ixinit::read_blocks(&db, p, 1, n, &stop, &|_, _| {}, || 0u64, &each, &|_| Ok(())).unwrap());
                }
                let s = t.elapsed().as_secs_f64();
                let _ = std::fs::remove_dir_all(&tmp);
                eprintln!("rep {rep} {what} stream {stream}: {s:.2} s");
                times.entry((what, stream)).or_default().push(s);
            }
        }
    }
    for ((what, stream), v) in &times {
        let mut v = v.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        eprintln!("{what} stream {stream}: median {:.2} s (runs {v:?})", v[v.len() / 2]);
    }
}

mod ix;

/// Timing of step 4 (address coins) with the shortcut (crate::coinwatch) and with a lookup per
/// row (ARCADE_ADDR_COIN_FAST=0), on a file read at random (as libmdbx reads one bigger than
/// memory), each from a cold page cache. The chain: ARCADE_BENCH_BLOCKS blocks of
/// ARCADE_BENCH_TXS txs, each paying ARCADE_BENCH_OUTS - 1 coins to scripts of their own (so
/// address order is random in coin order) that stay unspent; then ARCADE_BENCH_ABOVE blocks
/// spending the oldest coins, connected after the target. Run by hand:
/// `cargo test -p arcade-chaindb --release addr_coins_timing -- --ignored --nocapture`
// Drops the page cache with posix_fadvise: Linux only (Windows and macOS have none).
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn addr_coins_timing() {
    let env = |k: &str, d: u32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (n, per, outs, above) = (env("ARCADE_BENCH_BLOCKS", 400), env("ARCADE_BENCH_TXS", 50), env("ARCADE_BENCH_OUTS", 31), env("ARCADE_BENCH_ABOVE", 20));
    let base = std::path::PathBuf::from(std::env::var("ARCADE_BENCH_DIR").unwrap_or_else(|_| ".".into()));
    let root = tempfile::tempdir_in(&base).unwrap();
    // The build's state just before step 4 is kept in `snap` and copied to `work` for each run
    // (the record names its run files by path, so `work` is the same path every time).
    let (work, snap) = (root.path().join("work"), root.path().join("snap"));
    let (db_path, tmp) = (work.join("db").join("chain.mdbx"), work.join("tmp"));
    std::fs::create_dir_all(work.join("db")).unwrap();
    let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(0))], 0)], 1);
    let p = params_for(&g);
    let c = p.chain_no;
    let script = |i: u32| {
        let mut s = vec![0x76, 0xa9, 0x14];
        s.extend_from_slice(&i.to_le_bytes());
        s.extend_from_slice(&[7u8; 16]);
        s.extend_from_slice(&[0x88, 0xac]);
        s
    };
    let t = std::time::Instant::now();
    let mut coins = 0u64;
    {
        let db = ChainDb::open(&db_path).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        db.set_addresses_off(c).unwrap();
        let mut prev = g.hash();
        let mut ctr = 0u32;
        let mut old: std::collections::VecDeque<(Hash256, u32, u64)> = Default::default();
        let mut chunk = Vec::new();
        for h in 1..=n + above {
            if h == n + 1 {
                db.connect_blocks(p, &chunk).unwrap();
                chunk.clear();
                db.set_addresses_on(c).unwrap();
            }
            let cb = tx(&[], &[(1_000_000_000, p2pkh((h % 5) as u8))], h);
            let mut src = (cb.txid, 0u32, 1_000_000_000u64);
            let mut txs = vec![cb];
            for _ in 0..per {
                let mut ins = vec![(src.0, src.1)];
                // Above the target: also spend the oldest coins (rows step 4 must drop).
                if h > n {
                    for _ in 0..outs {
                        if let Some(o) = old.pop_front() {
                            ins.push((o.0, o.1));
                        }
                    }
                }
                let mut o = vec![(src.2 - 1000, p2pkh(1))];
                for _ in 1..outs {
                    ctr += 1;
                    o.push((1, script(ctr)));
                }
                let t = tx(&ins, &o, 0);
                for v in 1..outs {
                    old.push_back((t.txid, v, 1));
                }
                coins += outs as u64 - 1;
                src = (t.txid, 0, src.2 - 1000);
                txs.push(t);
            }
            let b = block(prev, txs, 100 + h);
            prev = b.hash();
            chunk.push(b);
            if chunk.len() >= 50 {
                db.connect_blocks(p, &chunk).unwrap();
                chunk.clear();
            }
        }
        db.connect_blocks(p, &chunk).unwrap();
        // Steps 1-3, stopped where step 4 begins (run files of a size as in a real build).
        crate::ixinit::TEST_SPAN.store(16, std::sync::atomic::Ordering::Relaxed);
        crate::ixinit::TEST_RUN_BYTES.store(64 << 20, std::sync::atomic::Ordering::Relaxed);
        let stop = std::sync::atomic::AtomicBool::new(false);
        assert!(!db.build_addresses(p, &tmp, &stop, &mut |s| {
            if s.contains("spends written") {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }).unwrap());
    }
    let cp = |from: &std::path::Path, to: &std::path::Path| {
        let _ = std::fs::remove_dir_all(to);
        assert!(std::process::Command::new("cp").arg("-a").arg(from).arg(to).status().unwrap().success());
    };
    cp(&work, &snap);
    let du = std::process::Command::new("du").arg("-sm").arg(work.join("db")).output().unwrap();
    let size: u64 = String::from_utf8_lossy(&du.stdout).split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0) << 20;
    eprintln!("bench chain: {n} + {above} blocks x {per} txs x {outs} outputs, {coins} coins made, db {} MB, made in {:.0} s", size >> 20, t.elapsed().as_secs_f64());
    crate::addrbuild::TEST_WRITE_ROWS.store(20_000, std::sync::atomic::Ordering::Relaxed);
    let cold = |dir: &std::path::Path| {
        use std::os::unix::io::AsRawFd;
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else {
                    let f = std::fs::File::open(&p).unwrap();
                    f.sync_all().unwrap();
                    assert_eq!(unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) }, 0);
                }
            }
        }
    };
    let mut times: std::collections::BTreeMap<bool, Vec<(f64, f64, u64, String)>> = Default::default();
    let mut tables: std::collections::BTreeMap<bool, (u64, u64)> = Default::default();
    // The address coins as (rows, digest), read a page at a time.
    let digest = |db: &ChainDb| {
        let (mut n, mut h, mut after) = (0u64, 0xcbf2_9ce4_8422_2325u64, None::<Vec<u8>>);
        loop {
            let page = db.store(c).read(|r| r.scan_after(BY_SCRIPT, &k_chain(c), after.as_deref(), 50_000)).unwrap();
            let Some((last, _)) = page.last() else { break };
            after = Some(last.clone());
            for (k, v) in &page {
                n += 1;
                for b in k.iter().chain(v.iter()) {
                    h = (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3);
                }
            }
        }
        (n, h)
    };
    for rep in 0..env("ARCADE_BENCH_REPS", 5) {
        for fast in if rep % 2 == 0 { [false, true] } else { [true, false] } {
            cp(&snap, &work);
            cold(&work);
            let db = ChainDb::open(&db_path).unwrap();
            db.store(c).read_at_random_as_if_big();
            db.set_addr_coin_fast(Some(fast));
            let stop = std::sync::atomic::AtomicBool::new(false);
            let (mut step4, mut watch, mut rows, mut line) = (0f64, 0f64, 0u64, String::new());
            let t = std::time::Instant::now();
            assert!(db.build_addresses(p, &tmp, &stop, &mut |s| {
                if s.contains("coins spent above block") {
                    watch = s.rsplit_once(" s)").and_then(|(a, _)| a.rsplit_once('(')).and_then(|(_, x)| x.parse().ok()).unwrap_or(0.0);
                }
                if s.contains("address coins written") {
                    let w: Vec<&str> = s.split(' ').collect();
                    let i = w.iter().position(|x| *x == "rows").unwrap();
                    rows = w[i - 1].parse().unwrap();
                    step4 = w[i + 2].parse().unwrap();
                    line = s.clone();
                }
            }).unwrap());
            let all = t.elapsed().as_secs_f64();
            eprintln!("rep {rep} fast {fast}: step 4 {step4:.2} s + watch {watch:.2} s, whole call {all:.2} s, {rows} rows | {line}");
            times.entry(fast).or_default().push((step4 + watch, all, rows, line));
            let got = digest(&db);
            if let Some(t) = tables.get(&fast) {
                assert_eq!(t, &got);
            }
            tables.insert(fast, got);
        }
    }
    assert!(tables[&true] == tables[&false], "the same address coins either way");
    for (fast, v) in &times {
        let mut s: Vec<f64> = v.iter().map(|x| x.0).collect();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let med = s[s.len() / 2];
        eprintln!("fast {fast}: step 4 median {med:.2} s, {:.0} rows/s (runs {s:?}); {} address coins kept", v[0].2 as f64 / med, tables[fast].0);
    }
}

/// Bitcoin Cash (CTOR): a block's transactions are in txid order, so one may spend a coin made further down the
/// same block. Its outputs all go in before any input is spent; on other chains the same block is refused.
#[test]
fn a_bitcoin_cash_block_may_spend_a_coin_made_after_it() {
    let f = fixture();
    let cash: &'static ChainParams = {
        let mut p = f.p.clone();
        p.format = arcade_chain::Format::BITCOIN_CASH;
        Box::leak(Box::new(p))
    };
    let cb1 = tx(&[], &[(5000, p2pkh(1))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    let parent = tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0);
    let child = tx(&[(parent.txid, 0)], &[(3000, p2pkh(3))], 0);
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(4))], 2), child.clone(), parent.clone()], 3);
    // Not on a chain that keeps the spending order.
    assert!(f.db.connect_blocks(f.p, &[b1.clone(), b2.clone()]).is_err());
    let tip = f.db.connect_blocks(cash, &[b1.clone(), b2.clone()]).unwrap();
    assert_eq!(tip.height, 2);
    assert!(f.db.coin(cash, &OutPoint { txid: parent.txid, vout: 0 }).unwrap().is_none(), "the child spent it");
    assert!(f.db.coin(cash, &OutPoint { txid: child.txid, vout: 0 }).unwrap().is_some());
    assert_eq!(f.db.balance_for_script(cash.chain_no, &p2pkh(3)).unwrap(), 3000);
    assert_eq!(f.db.balance_for_script(cash.chain_no, &p2pkh(2)).unwrap(), 0);
    let (_, p, _) = f.db.spender(cash, &OutPoint { txid: parent.txid, vout: 0 }).unwrap().unwrap();
    assert_eq!(p, 1, "spent by the block's second transaction, which comes before it");
    // A coin spent twice in one block is still refused, whichever comes first.
    let cb3 = tx(&[], &[(5000, p2pkh(5))], 3);
    let a = tx(&[(child.txid, 0)], &[(1000, p2pkh(6))], 0);
    let b = tx(&[(child.txid, 0)], &[(2000, p2pkh(6))], 0);
    let b3 = block(b2.hash(), vec![cb3, a, b], 4);
    assert!(f.db.connect_blocks(cash, &[b3]).is_err());
    // Disconnecting puts everything back.
    let before = dump(&f.db);
    let cb4 = tx(&[], &[(5000, p2pkh(7))], 4);
    let late = tx(&[(cb4.txid, 0)], &[(100, p2pkh(8))], 0);
    let b4 = block(b2.hash(), vec![cb4, late], 5);
    f.db.connect_blocks(cash, &[b4]).unwrap();
    f.db.disconnect_tip(cash.chain_no).unwrap();
    // (The block-number counter isn't wound back: a disconnected block's body is kept.)
    let no_counter = |d: Vec<(String, Vec<(Vec<u8>, Vec<u8>)>)>| -> Vec<_> {
        d.into_iter().map(|(t, rows)| (t, rows.into_iter().filter(|(k, _)| !k.ends_with(b"next_b")).collect::<Vec<_>>())).collect()
    };
    assert_eq!(no_counter(dump(&f.db)), no_counter(before));
}

/// A token coin is its address's coin: the address index reads the locking script after the token prefix.
#[test]
fn a_bitcoin_cash_token_coin_counts_for_its_address() {
    let f = fixture();
    let cash: &'static ChainParams = {
        let mut p = f.p.clone();
        p.format = arcade_chain::Format::BITCOIN_CASH;
        Box::leak(Box::new(p))
    };
    let t = arcade_chain::cashtoken::Token { category: [9; 32], bitfield: 0x10, commitment: vec![], amount: 77 };
    let cb1 = tx(&[], &[(5000, arcade_chain::cashtoken::wrap(&t, &p2pkh(1))), (0, arcade_chain::cashtoken::wrap(&t, &[0x6a]))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    f.db.connect_blocks(cash, &[b1]).unwrap();
    assert_eq!(f.db.balance_for_script(cash.chain_no, &p2pkh(1)).unwrap(), 5000);
    // Its OP_RETURN locking script makes the second unspendable (no coin), token prefix or not.
    assert!(f.db.coin(cash, &OutPoint { txid: cb1.txid, vout: 1 }).unwrap().is_none());
    let coin = f.db.coin(cash, &OutPoint { txid: cb1.txid, vout: 0 }).unwrap().unwrap();
    assert_eq!(arcade_chain::cashtoken::token(&coin.script), Some(t));
    // Not listed among the address's coins to spend.
    assert!(f.db.coins_for_script(cash, &p2pkh(1)).unwrap().is_empty());
}

/// Spending a token coin takes it off its address (the row made under the locking script is the one removed) and
/// puts the spend in that address's history.
#[test]
fn spending_a_bitcoin_cash_token_coin_takes_it_off_its_address() {
    let f = fixture();
    let cash: &'static ChainParams = {
        let mut p = f.p.clone();
        p.format = arcade_chain::Format::BITCOIN_CASH;
        Box::leak(Box::new(p))
    };
    let t = arcade_chain::cashtoken::Token { category: [9; 32], bitfield: 0x10, commitment: vec![], amount: 77 };
    let cb1 = tx(&[], &[(5000, arcade_chain::cashtoken::wrap(&t, &p2pkh(1)))], 1);
    let b1 = block(f.g.hash(), vec![cb1.clone()], 2);
    let send = tx(&[(cb1.txid, 0)], &[(4000, p2pkh(2))], 0);
    let b2 = block(b1.hash(), vec![tx(&[], &[(5000, p2pkh(3))], 2), send], 3);
    f.db.connect_blocks(cash, &[b1, b2]).unwrap();
    let c = cash.chain_no;
    assert_eq!(f.db.balance_for_script(c, &p2pkh(1)).unwrap(), 0);
    let sid = crate::schema::script_id(&p2pkh(1));
    assert!(!f.db.scan_all(BY_SCRIPT).unwrap().iter().any(|(k, _)| k[2..2 + sid.len()] == sid[..]), "no address coin left");
    let hist = f.db.history_for_script(c, &p2pkh(1)).unwrap();
    let mut moves: Vec<(u64, u64)> = hist.iter().map(|x| (x.2, x.3)).collect();
    moves.sort();
    assert_eq!(moves, vec![(0, 5000), (5000, 0)], "made and spent: {hist:?}");
    assert_eq!(f.db.balance_for_script(c, &p2pkh(2)).unwrap(), 4000);
}
