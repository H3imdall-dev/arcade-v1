//! maps.v1.iid and `maps::held`: the map claims an address holds, by its coins now. A claim's row comes with its
//! block and goes with a reorg; a map that moves leaves the old holder's list and joins the new one's; claims from
//! before the table are filled in by `maps::fill`; the table is never in the maps journal.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::maps;
use std::sync::Arc;

fn push(v: &[u8]) -> Vec<u8> {
    let mut s = vec![v.len() as u8];
    s.extend_from_slice(v);
    s
}

fn script(owner: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], vec![owner; 20], vec![0x88, 0xac]].concat()
}

/// One input (none: a coinbase) and one output to `owner`.
fn tx(input: Option<(Hash256, Vec<u8>)>, value: u64, owner: u8, nonce: u32) -> Tx {
    let mut o = 1i32.to_le_bytes().to_vec();
    write_varint(&mut o, 1);
    match input {
        None => {
            o.extend_from_slice(&[0; 32]);
            o.extend_from_slice(&u32::MAX.to_le_bytes());
            write_varint(&mut o, 4);
            o.extend_from_slice(&nonce.to_le_bytes());
        }
        Some((prev, sig)) => {
            o.extend_from_slice(&prev.0);
            o.extend_from_slice(&0u32.to_le_bytes());
            write_varint(&mut o, sig.len() as u64);
            o.extend_from_slice(&sig);
        }
    }
    o.extend_from_slice(&u32::MAX.to_le_bytes());
    write_varint(&mut o, 1);
    o.extend_from_slice(&value.to_le_bytes());
    let s = script(owner);
    write_varint(&mut o, s.len() as u64);
    o.extend_from_slice(&s);
    o.extend_from_slice(&nonce.to_le_bytes());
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
    db: ChainDb,
    p: &'static ChainParams,
    tip: Hash256,
    nonce: u32,
    _dir: tempfile::TempDir,
}

impl Chain {
    fn new() -> Chain {
        let dir = tempfile::tempdir().unwrap();
        let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        let g = block(Hash256::ZERO, vec![tx(None, 50, 0, 0)], 1);
        let mut p: ChainParams = DIGIBYTE_MAIN.clone();
        p.net = "dgbreg";
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
        let p: &'static ChainParams = Box::leak(Box::new(p));
        db.add_indexer(p.chain_no, Arc::new(arcade_ledger::ord::OrdIndexer::new(&["maps"]))).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        let mut ch = Chain { db, p, tip: g.hash(), nonce: 1, _dir: dir };
        // Blocks enough that small claims are allowed (a claim's number is at most its block's height).
        for _ in 0..8 {
            ch.mine(vec![]);
        }
        ch
    }
    fn mine(&mut self, mut txs: Vec<Tx>) -> Hash256 {
        self.nonce += 1;
        txs.insert(0, tx(None, 5000, 0, self.nonce));
        let b = block(self.tip, txs, self.nonce);
        // Made-up transactions (null inputs): connected without Block::check, which would refuse them.
        self.db.connect_blocks_checked(self.p, &[b.clone()], false).unwrap();
        self.tip = b.hash();
        b.hash()
    }
    /// Texts inscribed to their owners (one block of coins, then one of the inscriptions): the inscription txids.
    fn inscribe(&mut self, items: &[(&str, u8)]) -> Vec<Hash256> {
        let coins: Vec<Tx> = items.iter().map(|_| { self.nonce += 1; tx(None, 5000, 0, self.nonce) }).collect();
        self.nonce += 1;
        let b = block(self.tip, coins.clone(), self.nonce);
        self.db.connect_blocks_checked(self.p, &[b.clone()], false).unwrap();
        self.tip = b.hash();
        let mut txs = Vec::new();
        for (cb, (body, owner)) in coins.iter().zip(items) {
            self.nonce += 1;
            let s = [push(b"ord"), vec![0x51], push(b"text/plain;charset=utf-8"), vec![0], push(body.as_bytes()), push(&[0x30; 71])].concat();
            txs.push(tx(Some((cb.txid, s)), 4000, *owner, self.nonce));
        }
        let ids = txs.iter().map(|t| t.txid).collect();
        self.mine(txs);
        ids
    }
    /// The inscription on `coin`'s output 0, moved to `owner`.
    fn send(&mut self, coin: Hash256, owner: u8) -> Hash256 {
        self.nonce += 1;
        let t = tx(Some((coin, push(&[0x30; 71]))), 3000, owner, self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        id
    }
    fn undo(&mut self, blocks: usize) {
        for _ in 0..blocks {
            self.tip = self.db.disconnect_tip(self.p.chain_no).unwrap().hash;
        }
    }
    fn held(&self, owner: u8) -> Vec<String> {
        maps::held(&self.db, self.p, &script(owner)).unwrap().iter().map(|m| format!("{}.{}", m.n, m.ns)).collect()
    }
}

#[test]
fn an_address_holds_the_claims_its_coins_carry_now() {
    let mut ch = Chain::new();
    let ids = ch.inscribe(&[("1.dogemap", 7), ("2.dogemap", 7), ("hello", 7), ("3.pepemap", 8)]);
    // A second claim of 2.dogemap: the first one wins, so this one is never a map.
    ch.inscribe(&[("2.dogemap", 9)]);
    assert_eq!(ch.held(7), ["1.dogemap", "2.dogemap"]);
    assert_eq!(ch.held(8), ["3.pepemap"]);
    assert!(ch.held(9).is_empty());
    let m = maps::held(&ch.db, ch.p, &script(7)).unwrap();
    assert_eq!(m[0].iid, format!("{}i0", ids[0].to_hex()));
    assert_eq!(maps::lookup(&ch.db, ch.p.chain_no, "1.dogemap").map(|x| x.0), Some(m[0].number));

    // Sent away: gone from the old holder's list, in the new holder's, from that block.
    let moved = ch.send(ids[0], 9);
    assert_eq!(ch.held(7), ["2.dogemap"]);
    assert_eq!(ch.held(9), ["1.dogemap"]);
    // And on again.
    ch.send(moved, 8);
    assert_eq!(ch.held(9), Vec::<String>::new());
    assert_eq!(ch.held(8), ["1.dogemap", "3.pepemap"]);

    // A reorg of both moves: back where it was.
    ch.undo(2);
    assert_eq!(ch.held(7), ["1.dogemap", "2.dogemap"]);
    assert!(ch.held(8) == ["3.pepemap"] && ch.held(9).is_empty());

    // A reorg of the claims' own blocks takes their rows with them (the losing claim's block, then the claims').
    ch.undo(4);
    assert!(ch.held(7).is_empty() && ch.held(8).is_empty());
}

#[test]
fn claims_from_before_the_table_are_filled_in() {
    let mut ch = Chain::new();
    let c = ch.p.chain_no;
    ch.inscribe(&[("1.dogemap", 7), ("2.dogemap", 7), ("3.dogemap", 8), ("4.dogemap", 7), ("5.dogemap", 7)]);
    // As an arcade from before this change: the claims are in maps.v1.map, maps.v1.iid is empty.
    let pre = arcade_store::KeyBuf::new().u16(c).done();
    ch.db.wstore(c).unwrap().write(|w| {
        for (k, _) in w.scan_prefix(maps::BY_IID, &pre)? {
            w.del(maps::BY_IID, &k)?;
        }
        Ok(())
    }).unwrap();
    assert!(ch.held(7).is_empty());
    assert!(!maps::filled(&ch.db, c));
    // Two at a time, until done; then nothing more to do.
    let mut rounds = 0;
    while !maps::fill(&ch.db, c, 2).unwrap() {
        rounds += 1;
        assert!(rounds < 10);
    }
    assert_eq!(rounds, 2);
    assert!(maps::filled(&ch.db, c));
    assert!(maps::fill(&ch.db, c, 2).unwrap());
    assert_eq!(ch.held(7), ["1.dogemap", "2.dogemap", "4.dogemap", "5.dogemap"]);
    assert_eq!(ch.held(8), ["3.dogemap"]);
}

#[test]
fn a_row_left_by_an_old_reorg_is_not_counted() {
    let mut ch = Chain::new();
    let c = ch.p.chain_no;
    let ids = ch.inscribe(&[("1.dogemap", 7), ("hello", 7)]);
    // A row naming "hello" as 1.dogemap (as a fill could leave after a reorg of an old block): checked, not counted.
    let hello = arcade_ledger::ord::parse_iid(&format!("{}i0", ids[1].to_hex())).unwrap();
    let k = arcade_store::KeyBuf::new().u16(c).bytes(&hello).done();
    let v = arcade_store::KeyBuf::new().var(b"dogemap").u64(1).done();
    ch.db.wstore(c).unwrap().write(|w| w.put(maps::BY_IID, &k, &v)).unwrap();
    assert_eq!(ch.held(7), ["1.dogemap"]);
}

#[test]
fn the_table_is_each_arcades_own() {
    use arcade_chaindb::indexer::Indexer;
    let ix = arcade_ledger::ord::OrdIndexer::new(&["maps"]);
    assert!(ix.journals().iter().all(|(_, t)| !t.contains(&maps::BY_IID)), "never in a journal");
    assert!(ix.journals().iter().any(|(_, t)| t.contains(&maps::MAP)));
    assert!(arcade_ledger::ord::DERIVED.contains(&maps::BY_IID), "index copies leave it out");
    assert!(ix.tables().iter().any(|t| t.name == maps::BY_IID));
}
