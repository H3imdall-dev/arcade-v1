//! .arcade names through a real chain store (arcade_ledger::arcnames): items in transactions, held by the coin they
//! sit on; the first claim wins; a site record counts at the name's holder; sending the coin sends both; mainnet reads
//! nothing.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::arcnames;
use std::sync::Arc;

fn p2pkh(owner: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], vec![owner; 20], vec![0x88, 0xac]].concat()
}

/// An inline item's output script.
fn item(ct: &str, body: &str) -> Vec<u8> {
    let d = arcnames::payload(ct, body.as_bytes()).unwrap();
    let mut s = vec![0x6a];
    if d.len() <= 75 {
        s.push(d.len() as u8);
    } else if d.len() <= 255 {
        s.extend_from_slice(&[0x4c, d.len() as u8]);
    } else {
        s.push(0x4d);
        s.extend_from_slice(&(d.len() as u16).to_le_bytes());
    }
    s.extend_from_slice(&d);
    s
}

/// A transaction spending `inputs` (a coinbase's when empty, `nonce` making it unique) to `outs`.
fn tx(inputs: &[(Hash256, u32)], outs: &[(u64, Vec<u8>)], nonce: u32) -> Tx {
    let mut o = 1i32.to_le_bytes().to_vec();
    if inputs.is_empty() {
        write_varint(&mut o, 1);
        o.extend_from_slice(&[0; 32]);
        o.extend_from_slice(&u32::MAX.to_le_bytes());
        write_varint(&mut o, 4);
        o.extend_from_slice(&nonce.to_le_bytes());
        o.extend_from_slice(&u32::MAX.to_le_bytes());
    } else {
        write_varint(&mut o, inputs.len() as u64);
        for (prev, vout) in inputs {
            o.extend_from_slice(&prev.0);
            o.extend_from_slice(&vout.to_le_bytes());
            write_varint(&mut o, 1);
            o.push(0x51);
            o.extend_from_slice(&u32::MAX.to_le_bytes());
        }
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

struct Chain {
    db: ChainDb,
    p: &'static ChainParams,
    tip: Hash256,
    n: u32,
}

impl Chain {
    fn new(dir: &std::path::Path, key: &'static str) -> Chain {
        let db = ChainDb::open(dir.join("chain.mdbx")).unwrap();
        let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(200))], 0)], 1);
        let mut p: ChainParams = DIGIBYTE_MAIN.clone();
        p.key = key;
        p.net = "arcreg";
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
        let p: &'static ChainParams = Box::leak(Box::new(p));
        db.add_indexer(p.chain_no, Arc::new(arcnames::ArcNamesIndexer)).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        Chain { db, p, tip: g.hash(), n: 1 }
    }
    /// A block of a new coinbase paying `owner` 5000 and then `txs`; the coinbase's txid.
    fn mine(&mut self, owner: u8, txs: &[Tx]) -> Hash256 {
        self.n += 1;
        let cb = tx(&[], &[(5000, p2pkh(owner))], self.n);
        let mut all = vec![cb.clone()];
        all.extend_from_slice(txs);
        let b = block(self.tip, all, self.n + 1);
        self.db.connect_blocks(self.p, &[b.clone()]).unwrap();
        self.tip = b.hash();
        cb.txid
    }
    fn addr(&self, owner: u8) -> String {
        arcade_ledger::address::address_of(&p2pkh(owner), self.p).unwrap()
    }
}

const CLAIM: &str = r#"{"p":"dns","op":"reg","name":"frog.arcade"}"#;

#[test]
fn names_sites_and_sends() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path(), "arctest");
    let (ann, bob, cat) = (1u8, 2u8, 3u8);
    let ann_coin = c.mine(ann, &[]);
    let bob_coin = c.mine(bob, &[]);

    // Ann claims frog.arcade: the name sits on her new coin (output 0).
    let a = tx(&[(ann_coin, 0)], &[(1000, p2pkh(ann)), (0, item("application/json", CLAIM)), (3900, p2pkh(ann))], 0);
    c.mine(200, &[a.clone()]);
    let claim = format!("{}i0", a.txid.to_hex());
    assert_eq!(arcnames::claim_of(&c.db, c.p.chain_no, "frog.arcade").as_deref(), Some(claim.as_str()));
    assert_eq!(arcnames::item(&c.db, c.p.chain_no, &claim).unwrap()["owner"], c.addr(ann));
    assert_eq!(arcnames::on_coin(&c.db, c.p.chain_no, &a.txid.to_hex(), 0), vec![claim.clone()]);
    assert!(arcnames::on_coin(&c.db, c.p.chain_no, &a.txid.to_hex(), 2).is_empty(), "the change carries nothing");

    // Bob's later claim of it wins nothing; his record of it doesn't count (he doesn't hold it).
    let rec_bob = r##"{"p":"mesh","name":"frog.arcade","pages":{"/":"# Bob's"}}"##;
    let b = tx(&[(bob_coin, 0)], &[(1000, p2pkh(bob)), (0, item("text/plain", "frog.arcade")), (0, item("application/json", rec_bob)), (3900, p2pkh(bob))], 0);
    c.mine(200, &[b.clone()]);
    assert_eq!(arcnames::claim_of(&c.db, c.p.chain_no, "frog.arcade").as_deref(), Some(claim.as_str()));
    assert_eq!(arcnames::item(&c.db, c.p.chain_no, &format!("{}i1", b.txid.to_hex())).unwrap()["k"], "in");
    let s = arcnames::site(&c.db, c.p, "frog.arcade");
    assert_eq!(s["holder"], c.addr(ann));
    assert!(s["page"].is_null());

    // Ann's record, with a page in a blob item and the chains it loads from: her site.
    let data = [b"ablb".to_vec(), vec![7; 32], 100u64.to_le_bytes().to_vec(), vec![0, 0], b"text/html".to_vec()].concat();
    let blob = [vec![0x6a, data.len() as u8], data].concat();
    let page = format!("{}i0", "cd".repeat(32));
    let rec = format!(r#"{{"p":"mesh","name":"frog.arcade","chains":["arctest","PepTest","bad key!"],"pages":{{"/":{{"id":"{page}"}},"/live":{{"mirror":{{"url":"https://example.org/"}},"id":"{page}"}}}}}}"#);
    let d = tx(&[(a.txid, 0)], &[(900, p2pkh(ann)), (0, item("application/json", &rec)), (0, blob)], 0);
    c.mine(200, &[d.clone()]);
    let rec_id = format!("{}i0", d.txid.to_hex());
    let blob_item = arcnames::item(&c.db, c.p.chain_no, &format!("{}i1", d.txid.to_hex())).unwrap();
    assert_eq!((blob_item["k"].as_str(), blob_item["ct"].as_str(), blob_item["owner"].is_null()), (Some("blob"), Some("text/html"), true));
    let s = arcnames::site(&c.db, c.p, "Frog.Arcade");
    assert_eq!(s["page"]["id"], rec_id);
    assert_eq!(s["page"]["chains"], serde_json::json!(["arctest", "peptest"]));
    assert_eq!(s["page"]["pages"]["/live"], serde_json::json!({"mirror": {"url": "https://example.org/"}, "id": page}));
    let mut held = arcnames::on_coin(&c.db, c.p.chain_no, &d.txid.to_hex(), 0);
    held.sort();
    let mut want = vec![claim.clone(), rec_id.clone()];
    want.sort();
    assert_eq!(held, want, "the name moved onto the record's coin, with the record");
    assert_eq!(arcnames::names_of(&c.db, c.p.chain_no, &c.addr(ann)), vec!["frog.arcade".to_string()]);
    assert_eq!(arcnames::directory(&c.db, c.p)[0]["name"], "frog.arcade");

    // Ann sends the coin to Cat: the name and the record go with it; the site stays, now Cat's.
    let e = tx(&[(d.txid, 0)], &[(800, p2pkh(cat))], 0);
    c.mine(200, &[e.clone()]);
    let s = arcnames::site(&c.db, c.p, "frog.arcade");
    assert_eq!(s["holder"], c.addr(cat));
    assert_eq!(s["page"]["id"], rec_id);
    assert!(arcnames::names_of(&c.db, c.p.chain_no, &c.addr(ann)).is_empty());
    assert_eq!(arcnames::names_of(&c.db, c.p.chain_no, &c.addr(cat)), vec!["frog.arcade".to_string()]);

    // A transaction with no coin to put them on leaves them held by nobody.
    let f = tx(&[(e.txid, 0)], &[(0, vec![0x6a])], 0);
    c.mine(200, &[f]);
    assert!(arcnames::site(&c.db, c.p, "frog.arcade")["holder"].is_null());
}

#[test]
fn mainnet_reads_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path(), "arc");
    let coin = c.mine(1, &[]);
    let a = tx(&[(coin, 0)], &[(1000, p2pkh(1)), (0, item("application/json", CLAIM))], 0);
    c.mine(200, &[a]);
    assert!(arcnames::claim_of(&c.db, c.p.chain_no, "frog.arcade").is_none());
}
