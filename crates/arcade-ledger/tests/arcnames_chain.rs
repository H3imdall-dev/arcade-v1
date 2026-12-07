//! .arcade names through a real chain store (arcade_ledger::arcnames): items in transactions, held by the coin they
//! sit on; the first claim wins; a site record counts when its maker holds the name; sending the coin sends the name
//! and its site; mainnet reads nothing.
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
    /// Every block connected, in order (the ones wound back too: `undo` takes them off).
    blocks: Vec<Block>,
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
        Chain { db, p, tip: g.hash(), n: 1, blocks: vec![g] }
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
        self.blocks.push(b);
        cb.txid
    }
    /// Wind the tip block back (a reorg's first half).
    fn undo(&mut self) {
        self.tip = self.db.disconnect_tip(self.p.chain_no).unwrap().hash;
        self.blocks.pop();
    }
    /// What an arcade that adds the index to blocks it already stored reads (the walk behind an upgrade: the index
    /// is "arcnames.v2" since the maker rule, "arcnames.v3" since launches, "arcnames.v4" since a launch's maker is its first input, so every arcade walks the chain again): the same.
    fn walked_later(&self, dir: &std::path::Path, names: &[&str]) {
        let db = ChainDb::open(dir.join("later.mdbx")).unwrap();
        db.connect_blocks(self.p, &self.blocks).unwrap();
        db.add_indexer(self.p.chain_no, Arc::new(arcnames::ArcNamesIndexer)).unwrap();
        while db.backfill(self.p, "arcnames.v4", 3).unwrap() > 0 {}
        for name in names {
            assert_eq!(arcnames::site(&db, self.p, name), arcnames::site(&self.db, self.p, name), "{name}");
        }
        assert_eq!(arcnames::directory(&db, self.p), arcnames::directory(&self.db, self.p));
    }
    fn page(&self, name: &str) -> serde_json::Value {
        arcnames::site(&self.db, self.p, name)["page"]["id"].clone()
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
    assert_eq!(s["page"]["maker"], c.addr(ann));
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

fn record(name: &str, text: &str) -> String {
    format!(r##"{{"p":"mesh","name":"{name}","pages":{{"/":"# {text}"}}}}"##)
}

/// Review of PR 98 (2026-12-06): a record paid to the holder's address by someone else replaced their site.
#[test]
fn a_gifted_record_doesnt_count_and_the_holders_own_does() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path(), "arctest");
    let (ann, bob) = (1u8, 2u8);
    let ann_coin = c.mine(ann, &[]);
    let ann_coin2 = c.mine(ann, &[]);
    let bob_coin = c.mine(bob, &[]);
    let a = tx(&[(ann_coin, 0)], &[(1000, p2pkh(ann)), (0, item("application/json", CLAIM))], 0);
    c.mine(200, &[a.clone()]);

    // Bob pays Ann's address dust with a record for her name on it: it sits at the holder's address, and counts for
    // nothing; no row is kept for it.
    let gift = tx(&[(bob_coin, 0)], &[(1000, p2pkh(ann)), (0, item("application/json", &record("frog.arcade", "Bob's")))], 0);
    c.mine(200, &[gift.clone()]);
    let gift_id = format!("{}i0", gift.txid.to_hex());
    let it = arcnames::item(&c.db, c.p.chain_no, &gift_id).unwrap();
    assert_eq!((it["owner"].as_str(), it["m"].as_str()), (Some(c.addr(ann).as_str()), Some(c.addr(bob).as_str())), "at Ann's address, made by Bob");
    assert!(c.page("frog.arcade").is_null(), "a gifted record is no site");
    assert!(arcnames::directory(&c.db, c.p).is_empty());
    let rows = c.db.store(c.p.chain_no).read(|r| r.scan_prefix(arcnames::SITE, &[])).unwrap();
    assert!(rows.is_empty(), "a record that doesn't count leaves nothing for a lookup to walk");

    // Ann's own record (from a coin of hers, not the name's): her site. Wound back it is gone; read again it is back.
    let own = tx(&[(ann_coin2, 0)], &[(1000, p2pkh(ann)), (0, item("application/json", &record("frog.arcade", "Ann's")))], 0);
    c.mine(200, &[own.clone()]);
    let own_id = format!("{}i0", own.txid.to_hex());
    assert_eq!(c.page("frog.arcade"), own_id);
    assert_eq!(arcnames::directory(&c.db, c.p)[0]["title"], "Ann's");
    c.undo();
    assert!(c.page("frog.arcade").is_null());
    assert!(arcnames::item(&c.db, c.p.chain_no, &own_id).is_none());
    c.mine(200, &[own.clone()]);
    assert_eq!(c.page("frog.arcade"), own_id);

    // Bob's gift after her record changes nothing either; and with the gift wound back and read again, still nothing.
    let bob_coin2 = c.mine(bob, &[]);
    let gift2 = tx(&[(bob_coin2, 0)], &[(1000, p2pkh(ann)), (0, item("application/json", &record("frog.arcade", "Bob's again")))], 0);
    c.mine(200, &[gift2.clone()]);
    assert_eq!(c.page("frog.arcade"), own_id);
    c.undo();
    assert_eq!(c.page("frog.arcade"), own_id);
    c.mine(200, &[gift2]);
    assert_eq!(c.page("frog.arcade"), own_id);
    // A record in a coinbase has no maker.
    c.n += 1;
    let cb = tx(&[], &[(5000, p2pkh(ann)), (0, item("application/json", &record("frog.arcade", "minted")))], c.n);
    let b = block(c.tip, vec![cb], c.n + 1);
    c.db.connect_blocks(c.p, &[b.clone()]).unwrap();
    c.tip = b.hash();
    c.blocks.push(b);
    assert_eq!(c.page("frog.arcade"), own_id);
    c.walked_later(dir.path(), &["frog.arcade"]);
}

#[test]
fn after_a_send_the_new_holders_record_counts_and_the_old_holders_later_one_doesnt() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path(), "arctest");
    let (ann, cat) = (1u8, 3u8);
    let ann_coins: Vec<Hash256> = (0..4).map(|_| c.mine(ann, &[])).collect();
    let cat_coin = c.mine(cat, &[]);
    let a = tx(&[(ann_coins[0], 0)], &[(1000, p2pkh(ann)), (0, item("application/json", CLAIM))], 0);
    let r1 = tx(&[(ann_coins[1], 0)], &[(1000, p2pkh(ann)), (0, item("application/json", &record("frog.arcade", "Ann's")))], 0);
    c.mine(200, &[a.clone()]);
    c.mine(200, &[r1.clone()]);
    let r1_id = format!("{}i0", r1.txid.to_hex());
    assert_eq!(c.page("frog.arcade"), r1_id);

    // The send, with a last record of Ann's in the same transaction: she no longer holds the name once its coin has
    // moved, so that record doesn't count. The site she made before goes with the name.
    let send = tx(&[(a.txid, 0), (ann_coins[2], 0)], &[(1000, p2pkh(cat)), (0, item("application/json", &record("frog.arcade", "Ann's last word"))), (4000, p2pkh(ann))], 0);
    c.mine(200, &[send.clone()]);
    let s = arcnames::site(&c.db, c.p, "frog.arcade");
    assert_eq!(s["holder"], c.addr(cat));
    assert_eq!(s["page"]["id"], r1_id);
    // The send wound back: Ann's again; read again: Cat's.
    c.undo();
    assert_eq!(arcnames::site(&c.db, c.p, "frog.arcade")["holder"], c.addr(ann));
    c.mine(200, &[send.clone()]);
    assert_eq!(arcnames::site(&c.db, c.p, "frog.arcade")["holder"], c.addr(cat));

    // Ann's later record: nothing. Cat's: the site. Then Ann's again: still Cat's.
    let late = tx(&[(ann_coins[3], 0)], &[(1000, p2pkh(ann)), (0, item("application/json", &record("frog.arcade", "Ann's, too late")))], 0);
    c.mine(200, &[late.clone()]);
    assert_eq!(c.page("frog.arcade"), r1_id);
    let r2 = tx(&[(cat_coin, 0)], &[(1000, p2pkh(cat)), (0, item("application/json", &record("frog.arcade", "Cat's")))], 0);
    c.mine(200, &[r2.clone()]);
    let r2_id = format!("{}i0", r2.txid.to_hex());
    assert_eq!(c.page("frog.arcade"), r2_id);
    let later = tx(&[(send.txid, 2)], &[(1000, p2pkh(ann)), (0, item("application/json", &record("frog.arcade", "Ann's, later still")))], 0);
    c.mine(200, &[later.clone()]);
    assert_eq!(c.page("frog.arcade"), r2_id);
    // Wound back past Cat's record: the site is what it was; read again: Cat's.
    c.undo();
    c.undo();
    assert_eq!(c.page("frog.arcade"), r1_id);
    c.mine(200, &[r2]);
    c.mine(200, &[later]);
    assert_eq!(c.page("frog.arcade"), r2_id);
    c.walked_later(dir.path(), &["frog.arcade"]);
}

#[test]
fn of_two_claims_in_a_block_or_a_transaction_the_first_wins() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path(), "arctest");
    let (ann, bob) = (1u8, 2u8);
    let ann_coin = c.mine(ann, &[]);
    let bob_coin = c.mine(bob, &[]);
    let bob_coin2 = c.mine(bob, &[]);
    // One block: Bob's transaction before Ann's. Whatever order they are built or sent in, the block's order decides.
    let a = tx(&[(ann_coin, 0)], &[(1000, p2pkh(ann)), (0, item("application/json", CLAIM))], 0);
    let b = tx(&[(bob_coin, 0)], &[(1000, p2pkh(bob)), (0, item("text/plain", "frog.arcade"))], 0);
    c.mine(200, &[b.clone(), a.clone()]);
    let winner = format!("{}i0", b.txid.to_hex());
    assert_eq!(arcnames::claim_of(&c.db, c.p.chain_no, "frog.arcade").as_deref(), Some(winner.as_str()));
    assert_eq!(arcnames::site(&c.db, c.p, "frog.arcade")["holder"], c.addr(bob));
    // Wound back and read the other way round: the other one wins, the same on every arcade reading that block.
    c.undo();
    assert!(arcnames::claim_of(&c.db, c.p.chain_no, "frog.arcade").is_none());
    c.mine(200, &[a.clone(), b]);
    assert_eq!(arcnames::claim_of(&c.db, c.p.chain_no, "frog.arcade"), Some(format!("{}i0", a.txid.to_hex())));

    // One transaction claiming a name twice (in two spellings): the earlier output's item is the claim.
    let twice = tx(&[(bob_coin2, 0)], &[(0, item("text/plain", "Toad.Arcade")), (1000, p2pkh(bob)), (0, item("application/json", r#"{"p":"dns","op":"reg","name":"toad.arcade"}"#))], 0);
    c.mine(200, &[twice.clone()]);
    assert_eq!(arcnames::claim_of(&c.db, c.p.chain_no, "toad.arcade"), Some(format!("{}i0", twice.txid.to_hex())));
    assert_eq!(arcnames::names_of(&c.db, c.p.chain_no, &c.addr(bob)), vec!["toad.arcade".to_string()]);
    c.walked_later(dir.path(), &["frog.arcade", "toad.arcade"]);
}

/// The index is ARCADE testnet's only: on any other chain it starts nowhere and reads nothing.
#[test]
fn the_index_runs_on_arcade_testnet_only() {
    use arcade_chaindb::Indexer;
    for p in arcade_chain::params::ALL_CHAINS {
        assert!(!arcnames::runs_on(p), "{}", p.key);
        assert_eq!(arcnames::ArcNamesIndexer.start_height(p), u32::MAX, "{}", p.key);
    }
    let mut main: ChainParams = DIGIBYTE_MAIN.clone();
    for (key, runs) in [("arc", false), ("arctest", true), ("arcreg", false), ("ARCTEST", false), ("arctest2", false)] {
        main.key = key;
        assert_eq!(arcnames::runs_on(&main), runs, "{key}");
        assert_eq!(arcnames::ArcNamesIndexer.start_height(&main), if runs { 0 } else { u32::MAX }, "{key}");
    }
}

/// A blob record output (docs/ARCADECHAIN.md §15), its content `ct`.
fn blob(ct: &str, root: u8) -> Vec<u8> {
    let data = [b"ablb".to_vec(), vec![root; 32], 100u64.to_le_bytes().to_vec(), vec![0, 0], ct.as_bytes().to_vec()].concat();
    [vec![0x6a, data.len() as u8], data].concat()
}

#[test]
fn launches_and_mints() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path(), "arctest");
    let (ann, bob, cat, dan) = (1u8, 2u8, 3u8, 4u8);
    let coins: Vec<Hash256> = [ann, bob, cat, dan, cat, bob, cat, dan, ann, cat].iter().map(|o| c.mine(*o, &[])).collect();
    let n = c.p.chain_no;

    // Ann publishes a collection: a manifest and an items table as blobs, the change (who made them) to her.
    let m = tx(&[(coins[0], 0)], &[(0, blob("application/json", 1)), (0, blob("application/json", 2)), (4900, p2pkh(ann))], 0);
    c.mine(200, &[m.clone()]);
    let (man, table) = (format!("{}i0", m.txid.to_hex()), format!("{}i1", m.txid.to_hex()));
    assert_eq!(arcnames::item(&c.db, n, &man).unwrap()["by"], c.addr(ann));

    // Bob can't launch Ann's collection; Ann can: 3 items, 1000 each to her, at most 2 an address.
    let terms = |pay: &str| format!(r#"{{"p":"launch","v":1,"c":"{man}","items":"{table}","supply":3,"price":1000,"pay":"{pay}","per":2}}"#);
    let b = tx(&[(coins[1], 0)], &[(546, p2pkh(bob)), (0, item("application/json", &terms(&c.addr(bob)))), (4000, p2pkh(bob))], 0);
    c.mine(200, &[b.clone()]);
    assert!(arcnames::launch_of(&c.db, n, &man).is_none(), "only the maker launches");
    // Nor by pointing his launch's first output at Ann (the maker is who spends, not where it goes).
    let spoof = tx(&[(b.txid, 2)], &[(546, p2pkh(ann)), (0, item("application/json", &terms(&c.addr(bob)))), (3000, p2pkh(bob))], 0);
    c.mine(200, &[spoof]);
    assert!(arcnames::launch_of(&c.db, n, &man).is_none(), "a launch sent to the maker isn't the maker's");
    let l = tx(&[(m.txid, 2)], &[(546, p2pkh(ann)), (0, item("application/json", &terms(&c.addr(ann)))), (4000, p2pkh(ann))], 0);
    c.mine(200, &[l.clone()]);
    let launch = format!("{}i0", l.txid.to_hex());
    assert_eq!(arcnames::launch_of(&c.db, n, &man).as_deref(), Some(launch.as_str()));
    let mint = format!(r#"{{"p":"mint","l":"{launch}"}}"#);
    let minting = |coin: Hash256, who: u8, paid: u64| tx(&[(coin, 0)], &[(546, p2pkh(who)), (paid, p2pkh(ann)), (0, item("application/json", &mint))], 0);

    // Cat mints, underpays (nothing), mints again, and a third time (over `per`: nothing). Each mint that counts gets
    // an item the block picks from those left: sha256(block hash ‖ txid).
    let m0 = minting(coins[2], cat, 1000);
    let under = minting(coins[4], cat, 999);
    c.mine(200, &[m0.clone(), under.clone()]);
    let first = arcade_ledger::launchpad::position(&arcade_ledger::launchpad::seed(&c.tip.0, &m0.txid.0), 0, 3);
    let m1 = minting(coins[6], cat, 1000);
    c.mine(200, &[m1.clone()]);
    let over = minting(coins[9], cat, 1000);
    c.mine(200, &[over.clone()]);
    let id = |t: &Tx| format!("{}i0", t.txid.to_hex());
    let n_of = |c: &Chain, t: &Tx| arcnames::mint_of(&c.db, n, &id(t)).map(|(l, n)| (l == launch).then_some(n)).flatten();
    assert_eq!(n_of(&c, &m0), Some(first), "the first mint's item is the block's pick");
    assert!(n_of(&c, &m1).is_some_and(|x| x != first && x < 3));
    assert!(arcnames::mint_of(&c.db, n, &id(&under)).is_none(), "paid too little");
    assert!(arcnames::mint_of(&c.db, n, &id(&over)).is_none(), "over the per-address limit");
    assert_eq!(arcnames::not_minted(&c.db, n, &launch, 10).len(), 1);

    // A mint whose "payment" is its own coin pays nothing.
    let own = tx(&[(coins[5], 0)], &[(1000, p2pkh(ann)), (0, item("application/json", &mint))], 0);
    // Bob mints the last; Dan comes after the last: nothing.
    let m2 = minting(coins[3], bob, 1500);
    c.mine(200, &[own.clone(), m2.clone()]);
    assert!(arcnames::mint_of(&c.db, n, &id(&own)).is_none(), "the mint's own coin isn't a payment");
    let mut got = vec![n_of(&c, &m0).unwrap(), n_of(&c, &m1).unwrap(), n_of(&c, &m2).unwrap()];
    got.sort();
    assert_eq!(got, vec![0, 1, 2], "every item once");
    assert!(arcnames::not_minted(&c.db, n, &launch, 10).is_empty());
    let late = minting(coins[7], dan, 1000);
    c.mine(200, &[late.clone()]);
    assert!(arcnames::mint_of(&c.db, n, &id(&late)).is_none(), "all minted");
    let t = arcnames::launch_info(&c.db, n, &launch).unwrap();
    assert_eq!((t["minted"].as_u64(), t["supply"].as_u64(), t["by"].as_str()), (Some(3), Some(3), Some(c.addr(ann).as_str())));

    // Winding the last mint's block back puts its item back; mining it again takes it again (the only one left).
    let before = n_of(&c, &m2);
    c.undo();
    c.undo();
    assert!(n_of(&c, &m2).is_none());
    assert_eq!(arcnames::not_minted(&c.db, n, &launch, 10), vec![before.unwrap()]);
    c.mine(200, &[own.clone(), m2.clone()]);
    assert_eq!(n_of(&c, &m2), before);

    // A mint is held like a name: Cat sends m0 to Dan.
    let send = tx(&[(m0.txid, 0)], &[(546, p2pkh(dan))], 0);
    c.mine(200, &[send]);
    let all = arcnames::mints(&c.db, n, &launch, 0, 10);
    let owner_of = |t: &Tx| all.iter().find(|v| v["id"] == id(t).as_str()).and_then(|v| v["owner"].as_str().map(String::from));
    assert_eq!((owner_of(&m0), owner_of(&m1), owner_of(&m2)), (Some(c.addr(dan)), Some(c.addr(cat)), Some(c.addr(bob))));
    assert_eq!(arcnames::mints(&c.db, n, &launch, 2, 10).len(), 1);

    // A second launch of the same collection means nothing.
    let again = tx(&[(coins[8], 0)], &[(546, p2pkh(ann)), (0, item("application/json", &terms(&c.addr(ann))))], 0);
    c.mine(200, &[again]);
    assert_eq!(arcnames::launch_of(&c.db, n, &man).as_deref(), Some(launch.as_str()));
}

#[test]
fn a_launch_with_slots_counts_only_mints_that_spend_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path(), "arctest");
    let (ann, cat) = (1u8, 3u8);
    let coins: Vec<Hash256> = [ann, ann, cat, cat, cat].iter().map(|o| c.mine(*o, &[])).collect();
    let n = c.p.chain_no;
    let m = tx(&[(coins[0], 0)], &[(0, blob("application/json", 1)), (0, blob("application/json", 2)), (4900, p2pkh(ann))], 0);
    // Ann's slot coins: 2 (a third output past the supply is no slot).
    let slots = tx(&[(coins[1], 0)], &[(546, p2pkh(ann)), (546, p2pkh(ann)), (546, p2pkh(ann))], 0);
    c.mine(200, &[m.clone(), slots.clone()]);
    let (man, table) = (format!("{}i0", m.txid.to_hex()), format!("{}i1", m.txid.to_hex()));
    let sigs = format!("{}i0", "ab".repeat(32));
    let terms = format!(r#"{{"p":"launch","v":1,"c":"{man}","items":"{table}","supply":2,"price":1000,"pay":"{}","slots":"{}","sigs":"{sigs}"}}"#, c.addr(ann), slots.txid.to_hex());
    let l = tx(&[(m.txid, 2)], &[(546, p2pkh(ann)), (0, item("application/json", &terms)), (4000, p2pkh(ann))], 0);
    c.mine(200, &[l.clone()]);
    let launch = format!("{}i0", l.txid.to_hex());
    assert_eq!(arcnames::launch_info(&c.db, n, &launch).unwrap()["slots"], slots.txid.to_hex());
    let mint = format!(r#"{{"p":"mint","l":"{launch}"}}"#);
    let id = |t: &Tx| format!("{}i0", t.txid.to_hex());
    // Paid but no slot: nothing. The slot past the supply: nothing. Slot 1: counts.
    let bare = tx(&[(coins[2], 0)], &[(546, p2pkh(cat)), (1546, p2pkh(ann)), (0, item("application/json", &mint))], 0);
    let past = tx(&[(coins[3], 0), (slots.txid, 2)], &[(546, p2pkh(cat)), (1546, p2pkh(ann)), (0, item("application/json", &mint))], 0);
    let good = tx(&[(coins[4], 0), (slots.txid, 1)], &[(546, p2pkh(cat)), (1546, p2pkh(ann)), (0, item("application/json", &mint))], 0);
    c.mine(200, &[bare.clone(), past.clone(), good.clone()]);
    assert!(arcnames::mint_of(&c.db, n, &id(&bare)).is_none(), "no slot spent");
    assert!(arcnames::mint_of(&c.db, n, &id(&past)).is_none(), "an output past the supply is no slot");
    assert!(arcnames::mint_of(&c.db, n, &id(&good)).is_some());
    assert_eq!(arcnames::launch_info(&c.db, n, &launch).unwrap()["minted"], 1);
}
