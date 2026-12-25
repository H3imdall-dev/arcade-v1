//! .arcade names, deploys, launches and mints over Arcade inscriptions (arcade_ledger::inscnames) through a real chain
//! store with the ledger beside it: every transaction here is a real INSC transaction the ledger reads, and the index
//! reads only what the ledger wrote for the block.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::{ChainDb, Indexer};
use arcade_ledger::engine::LedgerIndexer;
use arcade_ledger::inscnames::{self as ins, InscNamesIndexer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn p2pkh(owner: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], vec![owner; 20], vec![0x88, 0xac]].concat()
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

/// An arcade transaction's data output: OP_RETURN "arcd", version 0, type 200 (any data), `data`.
fn arcd(data: &[u8]) -> Vec<u8> {
    let d = [&b"arcd"[..], &[0, 0, 0, 200], data].concat();
    let mut s = vec![0x6a, 0x4d];
    s.extend_from_slice(&(d.len() as u16).to_le_bytes());
    s.extend_from_slice(&d);
    s
}

/// A whole inscription's manifest stream (docs/compat/INSC.md): total, sha256, content type, JSON, content.
fn stream(ct: &[u8], content: &[u8]) -> Vec<u8> {
    let mut s = (content.len() as u32).to_be_bytes().to_vec();
    s.extend_from_slice(&Sha256::digest(content));
    s.push(ct.len() as u8);
    s.extend_from_slice(ct);
    s.extend_from_slice(&0u16.to_be_bytes());
    s.extend_from_slice(content);
    s
}

/// One piece of an inscription: "INSC" 1 1, id8, countdown, length, body.
fn piece(id8: u8, countdown: u16, body: &[u8]) -> Vec<u8> {
    let mut d = b"INSC".to_vec();
    d.extend_from_slice(&[1, 1]);
    d.extend_from_slice(&[id8; 8]);
    d.extend_from_slice(&countdown.to_be_bytes());
    d.extend_from_slice(&(body.len() as u16).to_be_bytes());
    d.extend_from_slice(body);
    d
}

struct Chain {
    db: ChainDb,
    p: &'static ChainParams,
    tip: Hash256,
    n: u32,
    blocks: Vec<Block>,
    /// Counts inscriptions, so each has its own id8.
    seq: u8,
}

impl Chain {
    fn params(g: &Block) -> &'static ChainParams {
        let mut p: ChainParams = DIGIBYTE_MAIN.clone();
        p.key = "arctest";
        p.net = "arcreg";
        p.index_start = 0;
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
        Box::leak(Box::new(p))
    }
    fn new(dir: &std::path::Path) -> Chain {
        let db = ChainDb::open(dir.join("chain.mdbx")).unwrap();
        let g = block(Hash256::ZERO, vec![tx(&[], &[(50, p2pkh(200))], 0)], 1);
        let p = Chain::params(&g);
        // The ledger first: a live block reaches the names index second, as in arcaded.
        db.add_indexer(p.chain_no, Arc::new(LedgerIndexer)).unwrap();
        db.add_indexer(p.chain_no, Arc::new(InscNamesIndexer)).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        Chain { db, p, tip: g.hash(), n: 1, blocks: vec![g], seq: 0 }
    }
    /// A block of a coinbase and then `txs`.
    fn mine(&mut self, txs: &[Tx]) -> Hash256 {
        self.n += 1;
        let cb = tx(&[], &[(5000, p2pkh(250))], self.n);
        let mut all = vec![cb];
        all.extend_from_slice(txs);
        let b = block(self.tip, all, self.n + 1);
        self.db.connect_blocks(self.p, &[b.clone()]).unwrap();
        self.tip = b.hash();
        self.blocks.push(b);
        self.tip
    }
    fn undo(&mut self) {
        self.tip = self.db.disconnect_tip(self.p.chain_no).unwrap().hash;
        self.blocks.pop();
    }
    fn height(&self) -> u32 {
        self.db.tip(self.p.chain_no).unwrap().unwrap().height
    }
    /// Wind back to height `h` (a reorg's first half).
    fn undo_to(&mut self, h: u32) {
        while self.height() > h {
            self.undo();
        }
    }
    /// A coin of `owner`'s to spend, in a block of its own.
    fn coin(&mut self, owner: u8) -> (Hash256, u32) {
        self.n += 1;
        let cb = tx(&[], &[(1_000_000, p2pkh(owner))], self.n);
        let b = block(self.tip, vec![cb.clone()], self.n + 1);
        self.db.connect_blocks(self.p, &[b.clone()]).unwrap();
        self.tip = b.hash();
        self.blocks.push(b);
        (cb.txid, 0)
    }
    /// `owner` inscribes `content` of type `ct` in one piece (not mined yet), `extra` outputs after the data.
    fn insc_paying(&mut self, owner: u8, ct: &[u8], content: &[u8], extra: &[(u64, Vec<u8>)]) -> Tx {
        let coin = self.coin(owner);
        self.seq += 1;
        let mut outs = vec![(0, arcd(&piece(self.seq, 0, &stream(ct, content)))), (1000, p2pkh(owner))];
        outs.extend_from_slice(extra);
        tx(&[coin], &outs, 0)
    }
    fn insc(&mut self, owner: u8, ct: &str, content: &str) -> Tx {
        self.insc_paying(owner, ct.as_bytes(), content.as_bytes(), &[])
    }
    fn json(&mut self, owner: u8, v: Value) -> Tx {
        self.insc(owner, "application/json", &v.to_string())
    }
    /// `owner` sends inscription `id` to `to` (an INSC transfer: kind 2, the inscription's txid; the recipient is the
    /// reference output).
    fn send(&mut self, owner: u8, id: &Hash256, to: u8) -> Tx {
        let coin = self.coin(owner);
        let mut d = b"INSC".to_vec();
        d.extend_from_slice(&[1, 2]);
        d.extend_from_slice(&hex::decode(id.to_hex()).unwrap());
        tx(&[coin], &[(0, arcd(&d)), (1000, p2pkh(to))], 0)
    }
    fn addr(&self, owner: u8) -> String {
        arcade_ledger::address::address_of(&p2pkh(owner), self.p).unwrap()
    }
    fn holder(&self, name: &str) -> Option<String> {
        ins::claim(&self.db, self.p.chain_no, name).and_then(|x| x.1)
    }
    fn site(&self, name: &str) -> Option<String> {
        ins::site(&self.db, self.p.chain_no, name).and_then(|s| s["id"].as_str().map(String::from))
    }
    /// Everything the index answers, for comparing two arcades.
    fn view(db: &ChainDb, c: u16, names: &[&str], ids: &[String]) -> Value {
        json!({
            "names": ins::names(db, c),
            "claims": names.iter().map(|n| json!(ins::claim(db, c, n))).collect::<Vec<_>>(),
            "sites": names.iter().map(|n| json!(ins::history(db, c, n))).collect::<Vec<_>>(),
            "launches": ids.iter().map(|i| json!(ins::launch_info(db, c, i))).collect::<Vec<_>>(),
            "mints": ids.iter().map(|i| json!(ins::mint_of(db, c, i))).collect::<Vec<_>>(),
            "born": ids.iter().map(|i| json!(ins::born_of(db, c, i))).collect::<Vec<_>>(),
            "hole": ins::hole(db, c),
        })
    }
    /// An arcade that stored the blocks first and walks both indexes over them later answers the same.
    fn walked_later(&self, dir: &std::path::Path, names: &[&str], ids: &[String]) {
        let db = ChainDb::open(dir.join("later.mdbx")).unwrap();
        db.connect_blocks(self.p, &self.blocks).unwrap();
        db.add_indexer(self.p.chain_no, Arc::new(LedgerIndexer)).unwrap();
        db.add_indexer(self.p.chain_no, Arc::new(InscNamesIndexer)).unwrap();
        while db.backfill(self.p, LedgerIndexer.name(), 3).unwrap() > 0 {}
        while db.backfill(self.p, InscNamesIndexer.name(), 3).unwrap() > 0 {}
        let c = self.p.chain_no;
        assert_eq!(Chain::view(&db, c, names, ids), Chain::view(&self.db, c, names, ids));
    }
}

const FROG: &str = r#"{"p":"dns","op":"reg","name":"frog.arcade"}"#;

#[test]
fn the_first_claim_wins_and_a_send_moves_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob, cat) = (1u8, 2u8, 3u8);
    // Two claims of one name in one block: the earlier transaction's wins. A text/plain claim is one too.
    let (a, b, t) = (c.insc(ann, "application/json", FROG), c.insc(bob, "application/json", FROG), c.insc(cat, "text/plain;charset=utf-8", "toad.arcade"));
    c.mine(&[a.clone(), b.clone(), t.clone()]);
    assert_eq!(ins::claim(&c.db, c.p.chain_no, "frog.arcade"), Some((a.txid.to_hex(), Some(c.addr(ann)))));
    assert_eq!(c.holder("toad.arcade"), Some(c.addr(cat)));
    // A later claim of a taken name means nothing.
    let late = c.insc(cat, "application/json", FROG);
    c.mine(&[late]);
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(ann)));
    assert_eq!(ins::names_of(&c.db, c.p.chain_no, &c.addr(ann)), vec!["frog.arcade".to_string()]);
    // Sending the losing claim moves nothing; sending the winning one moves the name.
    let lost = c.send(bob, &b.txid, cat);
    c.mine(&[lost]);
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(ann)));
    let won = c.send(ann, &a.txid, bob);
    c.mine(&[won]);
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(bob)));
    // A reorg takes the send back.
    c.undo();
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(ann)));
    c.walked_later(dir.path(), &["frog.arcade", "toad.arcade"], &[a.txid.to_hex(), b.txid.to_hex()]);
}

/// Review of PR 116 (2026-12-07): the index split the ledger's rows into lines and believed each one, and an
/// inscription's content type (the inscriber's to choose, 255 raw bytes) is inside one of them. A content type holding
/// a newline and an `inscription_move|…` line read as a move of anybody's claim to the attacker.
#[test]
fn a_content_type_holding_rows_takes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, eve) = (1u8, 9u8);
    let claim = c.insc(ann, "application/json", FROG);
    c.mine(&[claim.clone()]);
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(ann)));
    // A move of ann's claim to eve, written inside a content type.
    let ct = format!("x\ninscription_move|{}|{}|{}|{}|1|transfer", "0".repeat(64), claim.txid.to_hex(), c.addr(ann), c.addr(eve));
    assert!(ct.len() <= 255);
    let bad = c.insc_paying(eve, ct.as_bytes(), b"hello", &[]);
    c.mine(&[bad.clone()]);
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(ann)), "a content type is never read as a row");
    assert!(!ins::may_deploy(&c.db, c.p.chain_no, "frog.arcade", &c.addr(eve)));
    // The ledger took the inscription as it is, content type and all, and the index still reads the block.
    let born = ins::born_of(&c.db, c.p.chain_no, &bad.txid.to_hex()).expect("the inscription is known");
    assert_eq!((born["creator"].as_str(), born["ct"].as_str()), (Some(c.addr(eve).as_str()), Some(ct.as_str())));
    assert_eq!(ins::hole(&c.db, c.p.chain_no), None);

    // A birth written inside a content type: "ann made this deploy", so eve's deploy would count for ann's name.
    // (The row names an inscription the ledger doesn't keep as born there by ann: it is part of eve's content type.)
    let deploy = json!({"p": "deploy", "v": 2, "name": "frog.arcade", "entry": "/", "map": {}}).to_string();
    let fake = format!("x\ninscription|{}|7|{}|1|application/json|{}|{}|1", "ab".repeat(32), c.addr(ann), deploy.len(), "0".repeat(64));
    let bad2 = c.insc_paying(eve, fake.as_bytes(), deploy.as_bytes(), &[]);
    c.mine(&[bad2.clone()]);
    assert_eq!(c.site("frog.arcade"), None, "nobody is made the creator of anything by a content type");
    assert_eq!(ins::born_of(&c.db, c.p.chain_no, &"ab".repeat(32)), None);
    assert_eq!(ins::hole(&c.db, c.p.chain_no), None);
    // The holder's own deploy still counts after all that.
    let good = c.json(ann, json!({"p": "deploy", "v": 2, "name": "frog.arcade", "entry": "/", "map": {}}));
    c.mine(&[good.clone()]);
    assert_eq!(c.site("frog.arcade"), Some(good.txid.to_hex()));
    c.walked_later(dir.path(), &["frog.arcade"], &[claim.txid.to_hex(), bad.txid.to_hex(), bad2.txid.to_hex()]);
}

#[test]
fn a_deploy_counts_from_the_holder_or_a_deploy_key_and_keys_go_for_good_when_the_name_moves() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob, key, eve) = (1u8, 2u8, 5u8, 9u8);
    let ch = c.p.chain_no;
    let deploy = |n: u32| json!({"p": "deploy", "v": 2, "name": "frog.arcade", "entry": "/", "map": {"/": n}});
    let claim = c.insc(ann, "application/json", FROG);
    c.mine(&[claim.clone()]);
    // Somebody else's deploy and v1 record don't count; the holder's do, the newest being the site.
    let (e1, e2) = (c.json(eve, deploy(1)), c.json(eve, json!({"p": "mesh", "name": "frog.arcade", "pages": {}})));
    c.mine(&[e1, e2]);
    assert_eq!(c.site("frog.arcade"), None);
    let (rec, d1) = (c.json(ann, json!({"p": "mesh", "name": "frog.arcade", "pages": {}})), c.json(ann, deploy(2)));
    c.mine(&[rec.clone()]);
    assert_eq!(ins::site(&c.db, ch, "frog.arcade").unwrap()["kind"], "record");
    c.mine(&[d1.clone()]);
    assert_eq!(c.site("frog.arcade"), Some(d1.txid.to_hex()));
    // A deploy that isn't version 2 is no deploy.
    let old = c.json(ann, json!({"p": "deploy", "v": 1, "name": "frog.arcade"}));
    c.mine(&[old]);
    assert_eq!(c.site("frog.arcade"), Some(d1.txid.to_hex()));
    // A deploy key: only the holder adds one; with it `key` deploys; removed, it doesn't.
    let not_holder = c.json(eve, json!({"p": "deploy-key", "name": "frog.arcade", "key": c.addr(eve), "op": "add"}));
    let add = c.json(ann, json!({"p": "deploy-key", "name": "frog.arcade", "key": c.addr(key), "op": "add"}));
    // A "key" far longer than any address adds nothing, and its block is kept like any other.
    let long = c.json(ann, json!({"p": "deploy-key", "name": "frog.arcade", "key": "k".repeat(5000), "op": "add"}));
    let long_rm = c.json(ann, json!({"p": "deploy-key", "name": "frog.arcade", "key": "k".repeat(5000), "op": "remove"}));
    let at = c.height();
    c.mine(&[not_holder, long, long_rm, add]);
    assert_eq!(c.height(), at + 1);
    assert!(ins::may_deploy(&c.db, ch, "frog.arcade", &c.addr(key)) && !ins::may_deploy(&c.db, ch, "frog.arcade", &c.addr(eve)));
    let d2 = c.json(key, deploy(3));
    c.mine(&[d2.clone()]);
    assert_eq!(c.site("frog.arcade"), Some(d2.txid.to_hex()));
    // The name goes to bob: the key is dropped, and the site goes dark until bob deploys (2026-12-07: a name sold has
    // no site until its new holder deploys). ann's and the key's deploys don't count; bob's does.
    let before_the_send = c.height();
    let to_bob = c.send(ann, &claim.txid, bob);
    c.mine(&[to_bob]);
    assert!(!ins::may_deploy(&c.db, ch, "frog.arcade", &c.addr(key)));
    assert_eq!(c.site("frog.arcade"), None, "a sold name has no site until its new holder deploys");
    assert_eq!(ins::history(&c.db, ch, "frog.arcade")[0]["kind"], "moved");
    let (d3, d4) = (c.json(key, deploy(4)), c.json(ann, deploy(5)));
    c.mine(&[d3, d4]);
    assert_eq!(c.site("frog.arcade"), None, "old hands add nothing");
    let b1 = c.json(bob, deploy(7));
    c.mine(&[b1.clone()]);
    assert_eq!(c.site("frog.arcade"), Some(b1.txid.to_hex()));
    // And back to ann: the key she added before does not come back (review of PR 116: it revived).
    let back = c.send(bob, &claim.txid, ann);
    c.mine(&[back]);
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(ann)));
    assert!(!ins::may_deploy(&c.db, ch, "frog.arcade", &c.addr(key)), "a dropped deploy key stays dropped");
    assert_eq!(c.site("frog.arcade"), None, "back with ann: dark again until she deploys");
    let d5 = c.json(key, deploy(6));
    c.mine(&[d5]);
    assert_eq!(c.site("frog.arcade"), None);
    // A reorg of the send back and of the send away brings the key and the site back as they were.
    c.undo_to(before_the_send);
    assert_eq!(c.holder("frog.arcade"), Some(c.addr(ann)));
    assert!(ins::may_deploy(&c.db, ch, "frog.arcade", &c.addr(key)));
    assert_eq!(c.site("frog.arcade"), Some(d2.txid.to_hex()));
    // Removed by the holder: gone.
    let rm = c.json(ann, json!({"p": "deploy-key", "name": "frog.arcade", "key": c.addr(key), "op": "remove"}));
    c.mine(&[rm]);
    assert!(!ins::may_deploy(&c.db, ch, "frog.arcade", &c.addr(key)));
    c.walked_later(dir.path(), &["frog.arcade"], &[claim.txid.to_hex(), d2.txid.to_hex()]);
}

/// The user's rules (2026-12-13): a subdomain is valid only while its wallet holds the main domain, and a sale of the
/// domain transfers the rights to everything assembled under the name: a subname is its parent's (no claim of its
/// own), goes dark with it when it changes hands, and the new holder keeps the whole site with one adopt.
#[test]
fn a_subname_is_its_parents_and_a_new_holder_adopts_the_whole_site_with_one_inscription() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob, eve, kblog, kall) = (1u8, 2u8, 9u8, 5u8, 6u8);
    let ch = c.p.chain_no;
    let deploy = |name: &str, n: u32| json!({"p": "deploy", "v": 2, "name": name, "entry": "/", "map": {"/": n}});
    let site = |c: &Chain, n: &str| ins::site(&c.db, ch, n);
    // Before frog.arcade is claimed, a deploy of a subname is nobody's.
    let early = c.json(bob, deploy("docs.frog.arcade", 9));
    c.mine(&[early]);
    let frog = c.insc(ann, "application/json", FROG);
    c.mine(&[frog.clone()]);
    assert_eq!(c.site("docs.frog.arcade"), None);
    // A subname claim inscription is nothing, from anybody: a subname has no claim of its own.
    let (cl1, cl2) = (c.insc(ann, "text/plain", "docs.frog.arcade"), c.insc(bob, "application/json", r#"{"p":"dns","op":"reg","name":"docs.frog.arcade"}"#));
    c.mine(&[cl1, cl2]);
    assert_eq!(ins::claim(&c.db, ch, "docs.frog.arcade"), None);
    assert_eq!(ins::holder(&c.db, ch, "docs.frog.arcade"), Some(c.addr(ann)));
    // ann deploys frog and three subnames; a key for blog only, a key for all of frog. Somebody else's deploy, the
    // blog key's deploy of anything but blog, and a name of four labels count for nothing.
    let (f1, d1, s1) = (c.json(ann, deploy("frog.arcade", 1)), c.json(ann, deploy("docs.frog.arcade", 2)), c.json(ann, deploy("shop.frog.arcade", 3)));
    let (k1, k2) = (
        c.json(ann, json!({"p": "deploy-key", "name": "blog.frog.arcade", "key": c.addr(kblog), "op": "add"})),
        c.json(ann, json!({"p": "deploy-key", "name": "frog.arcade", "key": c.addr(kall), "op": "add"})),
    );
    let (deep, ed) = (c.json(ann, deploy("a.b.frog.arcade", 4)), c.json(eve, deploy("docs.frog.arcade", 5)));
    c.mine(&[f1.clone(), d1, s1.clone(), k1, k2, deep, ed]);
    let (b1, kf, kd) = (c.json(kblog, deploy("blog.frog.arcade", 6)), c.json(kblog, deploy("frog.arcade", 7)), c.json(kblog, deploy("docs.frog.arcade", 8)));
    let d2 = c.json(kall, deploy("docs.frog.arcade", 10));
    c.mine(&[b1.clone(), kf, kd, d2.clone()]);
    assert_eq!(c.site("frog.arcade"), Some(f1.txid.to_hex()));
    assert_eq!(c.site("docs.frog.arcade"), Some(d2.txid.to_hex()), "the parent's key deploys its subnames too");
    assert_eq!(c.site("blog.frog.arcade"), Some(b1.txid.to_hex()));
    assert_eq!(c.site("a.b.frog.arcade"), None);
    assert_eq!(ins::subnames(&c.db, ch, "frog.arcade"), vec!["blog.frog.arcade", "docs.frog.arcade", "shop.frog.arcade"]);
    assert!(ins::may_deploy(&c.db, ch, "blog.frog.arcade", &c.addr(kblog)) && !ins::may_deploy(&c.db, ch, "frog.arcade", &c.addr(kblog)));
    assert!(ins::may_deploy(&c.db, ch, "docs.frog.arcade", &c.addr(kall)) && ins::may_deploy(&c.db, ch, "docs.frog.arcade", &c.addr(ann)));
    // frog.arcade is sold to bob: the name, its site and every subname go dark together, and every key is dropped.
    let before = c.height();
    let to_bob = c.send(ann, &frog.txid, bob);
    c.mine(&[to_bob]);
    for n in ["frog.arcade", "docs.frog.arcade", "blog.frog.arcade", "shop.frog.arcade"] {
        assert_eq!(c.site(n), None, "{n} is dark until bob deploys or adopts");
    }
    assert_eq!(ins::holder(&c.db, ch, "docs.frog.arcade"), Some(c.addr(bob)));
    assert!(!ins::may_deploy(&c.db, ch, "blog.frog.arcade", &c.addr(kblog)) && !ins::may_deploy(&c.db, ch, "docs.frog.arcade", &c.addr(kall)));
    // Old hands add nothing; an adopt naming anything but the site frog had, or from anybody but bob, is nothing.
    let (ad, kb) = (c.json(ann, deploy("docs.frog.arcade", 11)), c.json(kblog, deploy("blog.frog.arcade", 12)));
    let (wrong, not_bob) = (
        c.json(bob, json!({"p": "deploy", "v": 2, "name": "frog.arcade", "adopt": d2.txid.to_hex()})),
        c.json(ann, json!({"p": "deploy", "v": 2, "name": "frog.arcade", "adopt": f1.txid.to_hex()})),
    );
    c.mine(&[ad, kb, wrong, not_bob]);
    assert_eq!(c.site("frog.arcade"), None);
    // bob deploys docs of his own, then adopts the rest in one inscription, dropping blog: frog and shop are back as
    // they were (rows of his adopt), docs keeps his own deploy, blog stays dark.
    let bd = c.json(bob, deploy("docs.frog.arcade", 13));
    c.mine(&[bd.clone()]);
    let adopt = c.json(bob, json!({"p": "deploy", "v": 2, "name": "frog.arcade", "adopt": format!("{}i0", f1.txid.to_hex()), "drop": ["Blog"]}));
    c.mine(&[adopt.clone()]);
    assert_eq!(c.site("frog.arcade"), Some(f1.txid.to_hex()));
    assert_eq!(site(&c, "frog.arcade").unwrap()["adopted"], adopt.txid.to_hex());
    assert_eq!(c.site("shop.frog.arcade"), Some(s1.txid.to_hex()));
    assert_eq!(site(&c, "shop.frog.arcade").unwrap()["adopted"], adopt.txid.to_hex());
    assert_eq!(c.site("docs.frog.arcade"), Some(bd.txid.to_hex()));
    assert_eq!(c.site("blog.frog.arcade"), None);
    // Adopting again while the site is live is nothing.
    let again = c.json(bob, json!({"p": "deploy", "v": 2, "name": "frog.arcade", "adopt": f1.txid.to_hex()}));
    c.mine(&[again]);
    assert_eq!(site(&c, "frog.arcade").unwrap()["adopted"], adopt.txid.to_hex());
    // frog.arcade on to eve: she adopts the site as bob left it. blog, dropped by bob, stays dropped; the blog key
    // ann added stays dropped.
    let to_eve = c.send(bob, &frog.txid, eve);
    c.mine(&[to_eve]);
    let eve_adopt = c.json(eve, json!({"p": "deploy", "v": 2, "name": "frog.arcade", "adopt": f1.txid.to_hex()}));
    c.mine(&[eve_adopt.clone()]);
    assert_eq!(c.site("frog.arcade"), Some(f1.txid.to_hex()));
    assert_eq!(c.site("docs.frog.arcade"), Some(bd.txid.to_hex()));
    assert_eq!(c.site("shop.frog.arcade"), Some(s1.txid.to_hex()));
    assert_eq!(site(&c, "docs.frog.arcade").unwrap()["adopted"], eve_adopt.txid.to_hex());
    assert_eq!(c.site("blog.frog.arcade"), None);
    assert!(!ins::may_deploy(&c.db, ch, "blog.frog.arcade", &c.addr(kblog)));
    // A reorg back to before the sale brings everything back as it was, keys too.
    c.undo_to(before);
    assert_eq!(ins::holder(&c.db, ch, "docs.frog.arcade"), Some(c.addr(ann)));
    assert_eq!(c.site("docs.frog.arcade"), Some(d2.txid.to_hex()));
    assert_eq!(c.site("blog.frog.arcade"), Some(b1.txid.to_hex()));
    assert!(ins::may_deploy(&c.db, ch, "blog.frog.arcade", &c.addr(kblog)));
    c.walked_later(dir.path(), &["frog.arcade", "docs.frog.arcade", "blog.frog.arcade", "shop.frog.arcade", "a.b.frog.arcade"], &[frog.txid.to_hex(), f1.txid.to_hex(), b1.txid.to_hex()]);
}

#[test]
fn launches_and_mints_follow_the_launch_rules() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (maker, eve, cat, dan) = (1u8, 9u8, 3u8, 4u8);
    let ch = c.p.chain_no;
    let (man, items) = (c.json(maker, json!({"p": "matrix", "title": "Frogs"})), c.insc(maker, "text/plain", "0,1"));
    c.mine(&[man.clone(), items.clone()]);
    let terms = |pay: String| json!({"p": "launch", "v": 1, "c": format!("{}i0", man.txid.to_hex()), "items": format!("{}i0", items.txid.to_hex()), "supply": 2, "price": 500, "pay": pay, "per": 1});
    // Somebody else's launch of the maker's manifest doesn't count; the maker's first does, a second doesn't.
    let (thief, l, l2) = (c.json(eve, terms(c.addr(eve))), c.json(maker, terms(c.addr(maker))), c.json(maker, terms(c.addr(maker))));
    c.mine(&[thief.clone(), l.clone(), l2.clone()]);
    assert!(ins::launch_info(&c.db, ch, &thief.txid.to_hex()).is_none() && ins::launch_info(&c.db, ch, &l2.txid.to_hex()).is_none());
    let lid = l.txid.to_hex();
    assert_eq!(ins::launch_info(&c.db, ch, &format!("{lid}i0")).unwrap()["by"], json!(c.addr(maker)));
    let mint = |c: &mut Chain, who: u8, paid: u64| {
        let body = json!({"p": "mint", "l": format!("{lid}i0")}).to_string();
        c.insc_paying(who, b"application/json", body.as_bytes(), &[(paid, p2pkh(maker))])
    };
    // Underpaid: nothing. Paid: an item. A second by the same address: over `per`. Then sold out.
    let (m0, m1) = (mint(&mut c, cat, 499), mint(&mut c, cat, 500));
    c.mine(&[m0.clone(), m1.clone()]);
    assert!(ins::mint_of(&c.db, ch, &m0.txid.to_hex()).is_none());
    let first = ins::mint_of(&c.db, ch, &m1.txid.to_hex()).expect("a paid mint counts").1;
    let (m2, m3) = (mint(&mut c, cat, 500), mint(&mut c, dan, 500));
    let before_dan = c.height();
    c.mine(&[m2.clone(), m3.clone()]);
    assert!(ins::mint_of(&c.db, ch, &m2.txid.to_hex()).is_none(), "over per");
    let second = ins::mint_of(&c.db, ch, &m3.txid.to_hex()).unwrap().1;
    assert_eq!({ let mut v = vec![first, second]; v.sort(); v }, vec![0, 1], "each item once");
    assert_eq!(ins::launch_info(&c.db, ch, &lid).unwrap()["minted"], 2);
    assert_eq!(ins::mints_by(&c.db, ch, &lid, &c.addr(cat)), 1);
    let m4 = mint(&mut c, eve, 500);
    c.mine(&[m4.clone()]);
    assert!(ins::mint_of(&c.db, ch, &m4.txid.to_hex()).is_none(), "sold out");
    // A reorg takes dan's mint back; mined again in another block he gets the item that is left.
    c.undo_to(before_dan);
    assert_eq!(ins::launch_info(&c.db, ch, &lid).unwrap()["minted"], 1);
    assert!(ins::mint_of(&c.db, ch, &m3.txid.to_hex()).is_none());
    c.mine(&[m3.clone()]);
    assert_eq!(ins::mint_of(&c.db, ch, &m3.txid.to_hex()).unwrap().1, second);
    let ids: Vec<String> = [&man, &l, &thief, &m0, &m1, &m2, &m3].iter().map(|t| t.txid.to_hex()).collect();
    c.walked_later(dir.path(), &[], &ids);
}

/// Review of PR 116: the index walked ahead of a ledger that hadn't read a block (its rows not written yet), found no
/// rows, and moved on, so those blocks were never read. It now stops where the ledger is, says so, and reads right
/// once it is made again.
#[test]
fn a_block_the_ledger_hasnt_read_stops_the_index_instead_of_being_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let claim = c.insc(1, "application/json", FROG);
    c.mine(&[claim.clone()]);
    let h = c.db.tip(c.p.chain_no).unwrap().unwrap().height;
    // An arcade that stored the blocks and walks the names index before its ledger.
    let db = ChainDb::open(dir.path().join("later.mdbx")).unwrap();
    db.connect_blocks(c.p, &c.blocks).unwrap();
    let ch = c.p.chain_no;
    db.add_indexer(ch, Arc::new(LedgerIndexer)).unwrap();
    db.add_indexer(ch, Arc::new(InscNamesIndexer)).unwrap();
    while db.backfill(c.p, InscNamesIndexer.name(), 3).unwrap() > 0 {}
    assert_eq!(ins::hole(&db, ch), Some(0), "it says where it stopped");
    assert_eq!(ins::claim(&db, ch, "frog.arcade"), None);
    // The ledger catches up; the stopped index stays stopped (nothing is read after a block that wasn't).
    while db.backfill(c.p, LedgerIndexer.name(), 3).unwrap() > 0 {}
    assert_eq!(ins::hole(&db, ch), Some(0));
    // Made again (what arcaded does at a start that finds it stopped): it reads every block.
    let tables: Vec<String> = InscNamesIndexer.tables().iter().map(|t| t.name.to_string()).collect();
    while db.remove_index_batch(ch, InscNamesIndexer.name(), &tables, 1000).unwrap() > 0 {}
    db.add_indexer(ch, Arc::new(InscNamesIndexer)).unwrap();
    while db.backfill(c.p, InscNamesIndexer.name(), 3).unwrap() > 0 {}
    assert_eq!(db.indexed_to(ch, InscNamesIndexer.name()).unwrap(), Some(h));
    assert_eq!(ins::hole(&db, ch), None);
    assert_eq!(ins::claim(&db, ch, "frog.arcade").map(|x| x.0), Some(claim.txid.to_hex()));
}

/// Bytes after the first `total` are not the inscription (the ledger hashes and keeps `total` bytes): a claim is read
/// from those alone. And an inscription in more than one piece is never read as a name or a deploy.
#[test]
fn a_body_is_its_first_total_bytes_and_one_piece() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    // total says 11 ("frog.arcade"), the piece carries more after it.
    let coin = c.coin(1);
    let mut s = stream(b"text/plain", b"frog.arcade");
    s.extend_from_slice(b"xyz");
    let t = tx(&[coin], &[(0, arcd(&piece(77, 0, &s))), (1000, p2pkh(1))], 0);
    c.mine(&[t.clone()]);
    assert_eq!(ins::claim(&c.db, c.p.chain_no, "frog.arcade").map(|x| x.0), Some(t.txid.to_hex()));
    assert_eq!(ins::claim(&c.db, c.p.chain_no, "frog.arcadexyz"), None);
    // Two pieces: born (the ledger assembles it), but no claim.
    let s = stream(b"text/plain", b"toad.arcade");
    let (c1, c2) = (c.coin(2), c.coin(2));
    let (a, b) = (tx(&[c1], &[(0, arcd(&piece(78, 1, &s[..40]))), (1000, p2pkh(2))], 0), tx(&[c2], &[(0, arcd(&piece(78, 0, &s[40..]))), (1000, p2pkh(2))], 0));
    c.mine(&[a.clone(), b]);
    assert!(ins::born_of(&c.db, c.p.chain_no, &a.txid.to_hex()).is_some());
    assert_eq!(ins::claim(&c.db, c.p.chain_no, "toad.arcade"), None);
    assert_eq!(ins::hole(&c.db, c.p.chain_no), None);
}
