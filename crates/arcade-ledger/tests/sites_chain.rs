//! Sites on names through a real chain store: a name's site is the newest record held by the
//! address holding the name's winning claim now, and follows the claim when it moves.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::{ord, sites};
use std::sync::Arc;

fn push(v: &[u8]) -> Vec<u8> {
    let mut s = if v.len() <= 75 { vec![v.len() as u8] } else { vec![0x4c, v.len() as u8] };
    s.extend_from_slice(v);
    s
}

/// `owner`'s key (compressed-key shaped; nothing here checks a signature, the chain store doesn't run scripts).
fn key(owner: u8) -> Vec<u8> {
    [vec![0x02], vec![owner; 32]].concat()
}

/// The P2PKH script of `owner`'s key.
fn p2pkh(owner: u8) -> Vec<u8> {
    [vec![0x76, 0xa9, 0x14], arcade_ledger::address::hash160(&key(owner)).to_vec(), vec![0x88, 0xac]].concat()
}

/// A Doginal lock's redeem script for `owner`'s key: `<key> OP_CHECKSIGVERIFY`, drops, `OP_TRUE`.
fn redeem(owner: u8) -> Vec<u8> {
    [vec![33], key(owner), vec![0xad, 0x75, 0x75, 0x75, 0x75, 0x75, 0x51]].concat()
}

/// One input (a coinbase's when `input` is None), one output paying the address of `owner`.
fn tx(input: Option<(Hash256, Vec<u8>)>, value: u64, owner: u8, nonce: u32) -> Tx {
    tx_to(input, value, &p2pkh(owner), nonce)
}

/// One input (a coinbase's when `input` is None), one output paying `script`.
fn tx_to(input: Option<(Hash256, Vec<u8>)>, value: u64, script: &[u8], nonce: u32) -> Tx {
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
    write_varint(&mut o, script.len() as u64);
    o.extend_from_slice(script);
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
    /// The newest coinbase, spent by the next inscription.
    coin: Hash256,
    n: u32,
}

impl Chain {
    fn new(dir: &std::path::Path) -> Chain {
        let db = ChainDb::open(dir.join("chain.mdbx")).unwrap();
        let g = block(Hash256::ZERO, vec![tx(None, 50, 200, 0)], 1);
        let mut p: ChainParams = DIGIBYTE_MAIN.clone();
        // A DigiByte-shaped test chain whose ord index starts at its genesis (DigiByte itself starts at its first inscription).
        p.net = "dgbreg";
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
        let p: &'static ChainParams = Box::leak(Box::new(p));
        db.add_indexer(p.chain_no, Arc::new(ord::OrdIndexer::new(&["names"]))).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        let cb = tx(None, 5000, 200, 1);
        let b = block(g.hash(), vec![cb.clone()], 2);
        db.connect_blocks(p, &[b.clone()]).unwrap();
        Chain { db, p, tip: b.hash(), coin: cb.txid, n: 1 }
    }
    /// A block with a new coinbase and `t`.
    fn mine(&mut self, t: &Tx) {
        self.n += 1;
        let cb = tx(None, 5000, 200, self.n);
        let b = block(self.tip, vec![cb.clone(), t.clone()], self.n + 1);
        self.db.connect_blocks(self.p, &[b.clone()]).unwrap();
        self.tip = b.hash();
        self.coin = cb.txid;
    }
    /// `owner` inscribes `body` to its own address: the inscription id.
    fn inscribe(&mut self, body: &str, owner: u8) -> String {
        self.inscribe_to(body, owner, owner)
    }
    /// `maker` inscribes `body` to `to`'s address, as a Doginal is made: a commit paying the P2SH of `maker`'s lock,
    /// then the reveal spending it by the envelope, the signature and the lock (its maker: ordlaunch::maker_of).
    fn inscribe_to(&mut self, body: &str, maker: u8, to: u8) -> String {
        self.inscribe_locked(body, &redeem(maker), to, 0)
    }
    /// The same with any lock, and `wait` empty blocks between the commit and the reveal.
    fn inscribe_locked(&mut self, body: &str, redeem: &[u8], to: u8, wait: u32) -> String {
        let lock = arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(redeem));
        let commit = tx_to(Some((self.coin, push(&[0x30; 71]))), 4500, &lock, 0);
        self.mine(&commit);
        for _ in 0..wait {
            let coin = self.coin;
            self.mine(&tx(Some((coin, push(&[0x30; 71]))), 4500, 200, 0));
        }
        let sig = [vec![0x30; 70], vec![0x01]].concat();
        let script = [push(b"ord"), vec![0x51], push(b"application/json"), vec![0], push(body.as_bytes()), push(&sig), push(redeem)].concat();
        let t = tx(Some((commit.txid, script)), 4000, to, 0);
        self.mine(&t);
        format!("{}i0", t.txid.to_hex())
    }
    /// Move the inscription sitting on `txid`'s output to `owner`'s address: the new txid.
    fn send(&mut self, txid: &str, owner: u8) -> String {
        let t = tx(Some((Hash256::from_hex(txid).unwrap(), push(&[0x30; 71]))), 3000, owner, 0);
        self.mine(&t);
        t.txid.to_hex()
    }
    fn addr(&self, owner: u8) -> String {
        arcade_ledger::address::address_of(&p2pkh(owner), self.p).unwrap()
    }
    fn newest(&self) -> Vec<(u64, String)> {
        let mut r = sites::records(&self.db, self.p, 0, ord::count(&self.db, self.p.chain_no));
        r.reverse();
        r
    }
    fn owner(&self, id: &str) -> String {
        ord::inscription(&self.db, self.p, id).unwrap()["owner"].as_str().unwrap().to_string()
    }
}

#[test]
fn a_site_follows_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob) = (7u8, 9u8);
    let claim = c.inscribe(r#"{"p":"dns","op":"reg","name":"yours.mesh"}"#, ann);
    let first = c.inscribe(r##"{"p":"mesh","name":"yours.mesh","pages":{"/":"# First"}}"##, ann);
    let bobs = c.inscribe(r##"{"p":"mesh","name":"Yours.mesh","pages":{"/":"# Bob's","/x":"more"}}"##, bob);
    let other_claim = c.inscribe(r#"{"p":"dns","op":"reg","name":"other.pepe"}"#, bob);
    let pic = format!("{}i0", "ab".repeat(32));
    let other = c.inscribe(&format!(r#"{{"p":"mesh","name":"other.pepe","pages":{{"/":{{"html":"<title>Other</title>"}},"/pic":{{"id":"{pic}"}}}}}}"#), bob);
    // A later claim of a name already claimed wins nothing; a record with no claim is nobody's.
    c.inscribe(r#"{"p":"dns","op":"reg","name":"yours.mesh"}"#, bob);
    c.inscribe(r##"{"p":"mesh","name":"nobodys.mesh","pages":{"/":"# Nobody"}}"##, bob);
    let second_body = r##"{"p":"mesh","name":"yours.mesh","pages":{"/":"# Second\nhello","/about":"About"}}"##;
    let second = c.inscribe(second_body, ann);
    let (ann_at, bob_at) = (c.owner(&claim), c.owner(&other_claim));
    assert_ne!(ann_at, bob_at);

    let newest = c.newest();
    assert_eq!(newest.iter().map(|r| r.1.as_str()).collect::<Vec<_>>()[..2], [second.as_str(), newest[1].1.as_str()]);
    assert_eq!(newest.len(), 5);
    assert!(newest.windows(2).all(|w| w[0].0 > w[1].0));

    // The newest record at the holder's address is the site.
    let s = sites::site(&c.db, c.p, " Yours.MESH ", &newest);
    assert_eq!(s["name"], "yours.mesh");
    assert_eq!(s["claim"], claim.as_str());
    assert_eq!(s["holder"], ann_at.as_str());
    assert_eq!(s["page"]["id"], second.as_str());
    assert_eq!(s["page"]["pages"]["/about"], "About");
    assert_eq!(s["page"]["size"], second_body.len());
    assert_eq!(s["page"]["sha256"], hex::encode(<sha2::Sha256 as sha2::Digest>::digest(second_body.as_bytes())));
    // Another name's site may hold HTML and inscription pages.
    let o = sites::site(&c.db, c.p, "other.pepe", &newest);
    assert_eq!(o["page"]["id"], other.as_str());
    assert_eq!(o["page"]["pages"]["/pic"]["id"], pic.as_str());
    // Claimed by nobody; claimed with no record that counts.
    let n = sites::site(&c.db, c.p, "nobodys.mesh", &newest);
    assert!(n["claim"].is_null() && n["holder"].is_null() && n["page"].is_null());
    assert!(sites::site(&c.db, c.p, "not a name", &newest)["name"].is_null());

    let dir_all = sites::directory(&c.db, c.p, &newest, false);
    let names: Vec<(&str, &str, &str)> = dir_all.iter().map(|n| (n["name"].as_str().unwrap(), n["page"].as_str().unwrap(), n["title"].as_str().unwrap())).collect();
    assert_eq!(names, vec![("yours.mesh", second.as_str(), "Second"), ("other.pepe", other.as_str(), "Other")]);
    assert!(dir_all[0]["height"].as_u64() > dir_all[1]["height"].as_u64());
    let mesh_only = sites::directory(&c.db, c.p, &newest, true);
    assert_eq!(mesh_only.len(), 1);
    assert_eq!(mesh_only[0]["name"], "yours.mesh");

    // The claim moves to Bob: his record is the site now, Ann's are not.
    c.send(&claim[..64], bob);
    let newest = c.newest();
    let s = sites::site(&c.db, c.p, "yours.mesh", &newest);
    assert_eq!(s["holder"], bob_at.as_str());
    assert_eq!(s["page"]["id"], bobs.as_str());
    assert_eq!(s["page"]["pages"], serde_json::json!({"/": "# Bob's", "/x": "more"}));
    let dir_all = sites::directory(&c.db, c.p, &newest, false);
    assert_eq!(dir_all.iter().map(|n| n["page"].as_str().unwrap()).collect::<Vec<_>>(), vec![other.as_str(), bobs.as_str()]);
    // A record Ann still holds no longer counts, however new.
    assert_eq!(c.owner(&first), ann_at);
    // Part of the range only.
    let all = c.newest();
    let cut = all[2].0;
    assert_eq!(sites::records(&c.db, c.p, cut, cut + 1), vec![all[2].clone()]);
    assert!(sites::records(&c.db, c.p, cut + 1, cut + 1).is_empty());
}

/// The rules against the existing arcades' own answers (tests/data/sites_vectors.json).
#[test]
fn rules_match_the_existing_arcades() {
    use serde_json::{json, Value};
    let v: Value = serde_json::from_str(include_str!("data/sites_vectors.json")).unwrap();
    let list = |k: &str| v[k].as_array().unwrap().clone();
    let mut wrong = Vec::new();
    for row in list("parse") {
        let got = match sites::parse(row[0].as_str().unwrap().as_bytes()) {
            Some(r) => json!({"name": r.name, "pages": r.pages_json()}),
            None => Value::Null,
        };
        // (Object members compare without their order; the order is checked in the unit tests.)
        if got != row[1] {
            wrong.push(format!("parse {}: {} not {}", row[0], got, row[1]));
        }
    }
    for (key, f) in [("site_name", sites::site_name as fn(&str) -> Option<String>), ("name_of", sites::name_of)] {
        for row in list(key) {
            if json!(f(row[0].as_str().unwrap())) != row[1] {
                wrong.push(format!("{key} {}: not {}", row[0], row[1]));
            }
        }
    }
    for row in list("title_text") {
        let got = sites::title_of(Some(&sites::Page::Text(row[0].as_str().unwrap().to_string())));
        if json!(got) != row[1] {
            wrong.push(format!("title {}: {got:?} not {}", row[0], row[1]));
        }
    }
    for row in list("title_html") {
        let got = sites::title_of(Some(&sites::Page::Html(row[0].as_str().unwrap().to_string())));
        if json!(got) != row[1] {
            wrong.push(format!("html title {}: {got:?} not {}", row[0], row[1]));
        }
    }
    for row in list("pictures") {
        let got = sites::pictures_of(row[0].as_str().unwrap());
        if json!(got) != row[1] {
            wrong.push(format!("pictures {}: {got:?} not {}", row[0], row[1]));
        }
    }
    for row in list("split") {
        for (any, want) in [(false, &row[1]), (true, &row[2])] {
            let (name, path) = sites::split_address(row[0].as_str().unwrap(), any);
            if json!([name, path]) != *want {
                wrong.push(format!("split {} (any name: {any}): {name:?} {path:?} not {want}", row[0]));
            }
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// Deploys on a coin chain (2026-12-07): a deploy v2 counts while its holder holds the name (or is a deploy key the
/// name's holder holds a key inscription for); the newest of records and deploys that count is the site; a name that
/// changes hands has no site until its new holder holds a deploy of it.
#[test]
fn a_deploy_counts_from_the_names_holder_or_its_keys() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob, key, eve) = (7u8, 9u8, 11u8, 13u8);
    let dep = |n: u32| format!(r#"{{"p":"deploy","v":2,"name":"frog.dgb","entry":"/index.html","map":{{"/index.html":"{}i0"}}}}"#, format!("{n:02x}").repeat(32));
    let claim = c.inscribe(r#"{"p":"dns","op":"reg","name":"frog.dgb"}"#, ann);
    let rec = c.inscribe(r##"{"p":"mesh","name":"frog.dgb","pages":{"/":"# Hi"}}"##, ann);
    let eves = c.inscribe(&dep(1), eve);
    let site = |c: &Chain| sites::site(&c.db, c.p, "frog.dgb", &c.newest());
    // eve's deploy doesn't count; ann's record is the site.
    assert_eq!(site(&c)["page"]["id"], rec.as_str());
    assert!(site(&c)["site"].is_null(), "{}", site(&c));
    assert_eq!(c.newest().iter().filter(|r| r.1 == eves).count(), 1, "deploys are listed with the records");
    // ann deploys: the newest that counts is her deploy.
    let d1 = c.inscribe(&dep(2), ann);
    let s = site(&c);
    assert_eq!((s["site"]["kind"].as_str(), s["site"]["id"].as_str()), (Some("deploy"), Some(d1.as_str())));
    assert!(s["page"].is_null());
    // A version 1 deploy is no deploy.
    c.inscribe(r#"{"p":"deploy","v":1,"name":"frog.dgb"}"#, ann);
    assert_eq!(site(&c)["site"]["id"], d1.as_str());
    // A key: ann (the holder) holds the key inscription; with it, the key's deploy counts. eve's key inscription doesn't.
    c.inscribe(&format!(r#"{{"p":"deploy-key","name":"frog.dgb","key":"{}","op":"add"}}"#, c.owner(&eves)), eve);
    let key_at = {
        let probe = c.inscribe(r#"{"p":"x"}"#, key);
        c.owner(&probe)
    };
    c.inscribe(&format!(r#"{{"p":"deploy-key","name":"frog.dgb","key":"{key_at}","op":"add"}}"#), ann);
    let since = sites::held_since(&c.db, c.p, &claim);
    assert_eq!(sites::deploy_keys(&c.db, c.p, "frog.dgb", &c.owner(&claim), since, &c.newest()).unwrap(), vec![key_at.clone()]);
    let d2 = c.inscribe(&dep(3), key);
    assert_eq!(site(&c)["site"]["id"], d2.as_str());
    // Removed (the newest op wins): the key's deploy stops counting, ann's is the site again.
    c.inscribe(&format!(r#"{{"p":"deploy-key","name":"frog.dgb","key":"{key_at}","op":"remove"}}"#), ann);
    assert_eq!(site(&c)["site"]["id"], d1.as_str());
    // The name goes to bob: ann's deploys and keys stop counting; no site until bob holds a deploy of it.
    c.send(&claim[..64], bob);
    let s = site(&c);
    assert!(s["site"].is_null() && s["page"].is_null(), "{s}");
    let d3 = c.inscribe(&dep(4), bob);
    assert_eq!(site(&c)["site"]["id"], d3.as_str());
    let dir_all = sites::directory(&c.db, c.p, &c.newest(), false);
    assert_eq!(dir_all.iter().find(|n| n["name"] == "frog.dgb").unwrap()["page"], d3.as_str());
}

/// Holding is not making (review of PR 120, 2026-12-08): a deploy or a deploy key inscribed by eve *to* the holder's
/// address doesn't count; the holder's own do. A key is dropped for good when the name moves, even when it comes back.
#[test]
fn a_gifted_deploy_or_key_never_counts() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob, eve) = (7u8, 9u8, 13u8);
    let dep = |n: u32| format!(r#"{{"p":"deploy","v":2,"name":"frog.dgb","entry":"/index.html","map":{{"/index.html":"{}i0"}}}}"#, format!("{n:02x}").repeat(32));
    let key_op = |k: &str, op: &str| format!(r#"{{"p":"deploy-key","name":"frog.dgb","key":"{k}","op":"{op}"}}"#);
    let site = |c: &Chain| sites::site(&c.db, c.p, "frog.dgb", &c.newest());
    let claim = c.inscribe(r#"{"p":"dns","op":"reg","name":"frog.dgb"}"#, ann);
    let ann_at = c.owner(&claim);
    assert_eq!(ann_at, c.addr(ann));
    let mine = c.inscribe(&dep(1), ann);
    assert_eq!(site(&c)["site"]["id"], mine.as_str(), "{}", site(&c));
    assert_eq!(arcade_ledger::ordlaunch::maker_of(&c.db, c.p, &mine).unwrap(), Some(ann_at.clone()));

    // Scenario A: eve inscribes a deploy to ann's address. It sits there, and it is the newest, but ann didn't make it.
    let gift = c.inscribe_to(&dep(2), eve, ann);
    assert_eq!(c.owner(&gift), ann_at);
    let s = site(&c);
    assert_eq!(s["site"]["id"], mine.as_str(), "{s}");
    assert!(s["error"].is_null(), "{s}");
    let dir_all = sites::directory(&c.db, c.p, &c.newest(), false);
    assert_eq!(dir_all.iter().find(|n| n["name"] == "frog.dgb").unwrap()["page"], mine.as_str());

    // Scenario B: eve inscribes a deploy key naming herself to ann's address: no key, and eve's own deploy doesn't count.
    c.inscribe_to(&key_op(&c.addr(eve), "add"), eve, ann);
    assert!(sites::deploy_keys(&c.db, c.p, "frog.dgb", &ann_at, sites::held_since(&c.db, c.p, &claim), &c.newest()).unwrap().is_empty());
    let eves = c.inscribe(&dep(3), eve);
    assert_eq!(site(&c)["site"]["id"], mine.as_str(), "{}", site(&c));
    // ann's own key for bob does count, and so does bob's deploy (made by bob, held by bob).
    c.inscribe(&key_op(&c.addr(bob), "add"), ann);
    let bobs = c.inscribe(&dep(4), bob);
    assert_eq!(site(&c)["site"]["id"], bobs.as_str());
    // A deploy eve inscribes to bob's address (a key) doesn't count either.
    c.inscribe_to(&dep(5), eve, bob);
    assert_eq!(site(&c)["site"]["id"], bobs.as_str());
    // eve gifting a newer "remove" of bob's key to ann changes nothing (only ann's own ops count).
    c.inscribe_to(&key_op(&c.addr(bob), "remove"), eve, ann);
    assert_eq!(site(&c)["site"]["id"], bobs.as_str());
    // ann's own newest deploy is the site again.
    let mine2 = c.inscribe(&dep(6), ann);
    assert_eq!(site(&c)["site"]["id"], mine2.as_str());

    // The name goes to eve (her own deploy, made and held by her, is its site) and comes back to ann: bob's key (made before) is dropped for good; ann's own deploys
    // still count (she made them and holds them).
    let at = c.send(&claim[..64], eve);
    assert_eq!(c.owner(&claim), c.addr(eve));
    assert_eq!(site(&c)["site"]["id"], eves.as_str(), "eve holds the name now: her own deploy counts");
    c.send(&at, ann);
    assert_eq!(c.owner(&claim), ann_at);
    assert!(sites::deploy_keys(&c.db, c.p, "frog.dgb", &ann_at, sites::held_since(&c.db, c.p, &claim), &c.newest()).unwrap().is_empty());
    assert_eq!(site(&c)["site"]["id"], mine2.as_str());
    c.inscribe(&dep(7), bob);
    assert_eq!(site(&c)["site"]["id"], mine2.as_str(), "the old key's holder deploys: doesn't count");
}

/// A site kept in the name's own dns records counts like a deploy: written by the holder's key, the newest of all wins.
#[test]
fn a_dns_record_is_a_site() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob, eve) = (7u8, 9u8, 13u8);
    let page = |n: u8| format!("{}i0", format!("{n:02x}").repeat(32));
    let map = |n: u8| format!(r#"{{"p":"dns","op":"config","name":"frog.dgb","map":{{"/":"{}"}}}}"#, page(n));
    let points = |id: &str| format!(r#"{{"p":"dns","op":"config","name":"frog.dgb","site":"{id}"}}"#);
    let site = |c: &Chain| sites::site(&c.db, c.p, "frog.dgb", &c.newest());
    let listed = |c: &Chain| sites::directory(&c.db, c.p, &c.newest(), false).into_iter().find(|n| n["name"] == "frog.dgb");

    let claim = c.inscribe(r#"{"p":"dns","op":"reg","name":"frog.dgb"}"#, ann);
    c.inscribe(r#"{"p":"dns","op":"config","name":"frog.dgb","content":"hello"}"#, ann);
    assert!(c.newest().is_empty(), "claims and other records aren't listed");
    let deploy = c.inscribe(&format!(r#"{{"p":"deploy","v":2,"name":"frog.dgb","map":{{"/index.html":"{}"}}}}"#, page(1)), ann);
    assert_eq!(site(&c)["site"]["id"], deploy.as_str());

    // ann's own config is newer than her deploy.
    let mine = c.inscribe(&map(2), ann);
    let s = site(&c);
    assert_eq!((s["site"]["kind"].as_str(), s["site"]["id"].as_str(), s["site"]["record"].as_str()), (Some("deploy"), Some(mine.as_str()), Some(mine.as_str())), "{s}");
    assert_eq!(listed(&c).unwrap()["page"], mine.as_str());
    // eve's config, and the one she inscribes to ann, change nothing.
    c.inscribe(&map(3), eve);
    let gift = c.inscribe_to(&map(4), eve, ann);
    assert_eq!(c.owner(&gift), c.addr(ann));
    assert_eq!(site(&c)["site"]["id"], mine.as_str());
    // Nor does ann's when its commit is more than 30 blocks old.
    c.inscribe_locked(&map(5), &redeem(ann), ann, 31);
    assert_eq!(site(&c)["site"]["id"], mine.as_str());
    // A lock that checks each push instead of dropping it is ann's key too.
    let checks = [vec![33], key(ann), vec![0xad, 0xa9, 20], vec![1; 20], vec![0x88, 0x51]].concat();
    let checked = c.inscribe_locked(&map(6), &checks, ann, 0);
    assert_eq!(site(&c)["site"]["id"], checked.as_str(), "{}", site(&c));
    // Moving the config away doesn't take the site with it.
    c.send(&checked[..64], eve);
    assert_eq!(site(&c)["site"]["id"], checked.as_str());

    // `site` may name a deploy already on chain, or one inscription.
    let to_deploy = c.inscribe(&points(&deploy), ann);
    let s = site(&c);
    assert_eq!((s["site"]["id"].as_str(), s["site"]["record"].as_str()), (Some(deploy.as_str()), Some(to_deploy.as_str())), "{s}");
    let to_page = c.inscribe(&points(&page(7)), ann);
    let s = site(&c);
    assert!(s["site"].is_null(), "{s}");
    assert_eq!((s["page"]["id"].as_str(), s["page"]["pages"]["/"]["id"].as_str()), (Some(to_page.as_str()), Some(page(7).as_str())));
    // Cleared: no dns site, older ones included; ann's deploy is the site again.
    c.inscribe(&points(""), ann);
    let s = site(&c);
    assert_eq!((s["site"]["id"].as_str(), s["site"]["record"].as_str()), (Some(deploy.as_str()), None), "{s}");
    assert_eq!(listed(&c).unwrap()["page"], deploy.as_str());
    // A newer deploy is the site over an older config, as before.
    c.inscribe(&map(8), ann);
    let newer = c.inscribe(&format!(r#"{{"p":"deploy","v":2,"name":"frog.dgb","map":{{"/index.html":"{}"}}}}"#, page(9)), ann);
    assert_eq!(site(&c)["site"]["id"], newer.as_str());

    // The name goes to bob: none of ann's count, his does.
    c.send(&claim[..64], bob);
    let s = site(&c);
    assert!(s["site"].is_null() && s["page"].is_null(), "{s}");
    let bobs = c.inscribe(&map(10), bob);
    assert_eq!(site(&c)["site"]["id"], bobs.as_str());

    // A claim that carries a site: the winning one's counts, a later one's doesn't.
    let toad = |n: u8| format!(r#"{{"p":"dns","op":"reg","name":"toad.dgb","site":"{}"}}"#, page(n));
    let first = c.inscribe(&toad(11), ann);
    c.inscribe(&toad(12), ann);
    let s = sites::site(&c.db, c.p, "toad.dgb", &c.newest());
    assert_eq!((s["claim"].as_str(), s["page"]["id"].as_str()), (Some(first.as_str()), Some(first.as_str())), "{s}");
}

/// The maker is the key that signs the reveal: on a scriptSig chain its Legacy address, matched against the holder's
/// P2PKH or P2WPKH address; on a Taproot chain an x-only key, matched against P2PKH, P2WPKH and key-path P2TR.
#[test]
fn a_maker_matches_the_addresses_of_its_key() {
    use arcade_chain::params::LITECOIN_MAIN;
    use arcade_ledger::address;
    let dgb: &ChainParams = &DIGIBYTE_MAIN;
    let k = key(5);
    let legacy = address::base58check(dgb.p2pkh_version, &address::hash160(&k));
    assert!(sites::made_by(dgb, &legacy, &legacy));
    if let Some(hrp) = dgb.bech32_hrp {
        assert!(sites::made_by(dgb, &legacy, &address::bech32::segwit_v0(hrp, &address::hash160(&k))));
    }
    assert!(!sites::made_by(dgb, &legacy, &address::base58check(dgb.p2pkh_version, &address::hash160(&key(6)))));
    assert!(!sites::made_by(dgb, "", ""));
    // Litecoin: an x-only key.
    let ltc: &ChainParams = &LITECOIN_MAIN;
    let sk = secp256k1::SecretKey::from_slice(&[9; 32]).unwrap();
    let pk = secp256k1::PublicKey::from_secret_key(secp256k1::SECP256K1, &sk);
    let (x, _) = pk.x_only_public_key();
    let maker = hex::encode(x.serialize());
    let hrp = ltc.bech32_hrp.unwrap();
    let wpkh = address::bech32::segwit_v0(hrp, &address::hash160(&pk.serialize()));
    assert!(sites::made_by(ltc, &maker, &wpkh));
    let tweak = {
        use sha2::{Digest, Sha256};
        let tag = Sha256::digest(b"TapTweak");
        let t: [u8; 32] = Sha256::new().chain_update(tag).chain_update(tag).chain_update(x.serialize()).finalize().into();
        x.add_tweak(secp256k1::SECP256K1, &secp256k1::Scalar::from_be_bytes(t).unwrap()).unwrap().0
    };
    let p2tr = address::bech32::encode_segwit(hrp, 1, &tweak.serialize());
    assert!(sites::made_by(ltc, &maker, &p2tr));
    // The untweaked key as a P2TR address is another address.
    assert!(!sites::made_by(ltc, &maker, &address::bech32::encode_segwit(hrp, 1, &x.serialize())));
    assert!(!sites::made_by(ltc, &maker, &address::bech32::segwit_v0(hrp, &address::hash160(&key(6)))));
}

/// Nobody's dns inscriptions are listed for a name they don't hold, however many: not their own, not ones given to the
/// holder. So they can't push the holder's deploy or records out of view (and the dns ones have their own window).
#[test]
fn dns_spam_is_never_listed() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, eve) = (7u8, 13u8);
    let page = |n: u8| format!("{}i0", format!("{n:02x}").repeat(32));
    let map = |n: u8| format!(r#"{{"p":"dns","op":"config","name":"frog.dgb","map":{{"/":"{}"}}}}"#, page(n));
    c.inscribe(r#"{"p":"dns","op":"reg","name":"frog.dgb"}"#, ann);
    let deploy = c.inscribe(&format!(r#"{{"p":"deploy","v":2,"name":"frog.dgb","map":{{"/index.html":"{}"}}}}"#, page(1)), ann);
    for n in 0..30u8 {
        if n % 2 == 0 { c.inscribe(&map(n), eve) } else { c.inscribe_to(&map(n), eve, ann) };
    }
    // A name nobody holds isn't listed either.
    c.inscribe(r#"{"p":"dns","op":"config","name":"nobody.dgb","map":{"/":"aa"}}"#, eve);
    let (recs, dns) = sites::records_split(&c.db, c.p, 0, ord::count(&c.db, c.p.chain_no));
    assert_eq!((recs.len(), dns.len()), (1, 0), "{recs:?} {dns:?}");
    assert_eq!(recs[0].1, deploy);
    let s = sites::site(&c.db, c.p, "frog.dgb", &c.newest());
    assert_eq!(s["site"]["id"], deploy.as_str(), "{s}");
    assert!(s["trust"].is_null(), "{s}");
    // The holder's own config is listed, in the dns list.
    let mine = c.inscribe(&map(99), ann);
    let (_, dns) = sites::records_split(&c.db, c.p, 0, ord::count(&c.db, c.p.chain_no));
    assert_eq!(dns.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), vec![mine.as_str()]);
}

/// Records belong to a holding (dns spec §5.3): when the name moves, none of the old holding's dns records count again,
/// also when the name comes back to the same holder. Deploys keep their own rule.
#[test]
fn a_dns_record_counts_only_for_the_holding_that_wrote_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob) = (7u8, 9u8);
    let page = |n: u8| format!("{}i0", format!("{n:02x}").repeat(32));
    let map = |n: u8| format!(r#"{{"p":"dns","op":"config","name":"frog.dgb","map":{{"/":"{}"}}}}"#, page(n));
    let claim = c.inscribe(r#"{"p":"dns","op":"reg","name":"frog.dgb"}"#, ann);
    let old = c.inscribe(&map(1), ann);
    assert_eq!(sites::site(&c.db, c.p, "frog.dgb", &c.newest())["site"]["id"], old.as_str());
    let to_bob = c.send(&claim[..64], bob);
    c.send(&to_bob, ann);
    let s = sites::site(&c.db, c.p, "frog.dgb", &c.newest());
    assert!(s["site"].is_null() && s["page"].is_null(), "ann's config of her first holding: {s}");
    let new = c.inscribe(&map(2), ann);
    assert_eq!(sites::site(&c.db, c.p, "frog.dgb", &c.newest())["site"]["id"], new.as_str());
}

/// When the site is a deploy but the holder's dns records say something else, other dns readers show another site:
/// the answer says which, in yellow.
#[test]
fn a_site_says_when_dns_readers_show_another() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let ann = 7u8;
    let page = |n: u8| format!("{}i0", format!("{n:02x}").repeat(32));
    let site = |c: &Chain| sites::site(&c.db, c.p, "frog.dgb", &c.newest());
    let deploy = |c: &mut Chain, n: u8| c.inscribe(&format!(r#"{{"p":"deploy","v":2,"name":"frog.dgb","map":{{"/index.html":"{}"}}}}"#, page(n)), ann);
    c.inscribe(r#"{"p":"dns","op":"reg","name":"frog.dgb"}"#, ann);
    // A deploy alone: nothing to say.
    let d1 = deploy(&mut c, 1);
    let s = site(&c);
    assert!(s["dns_readers"].is_null() && s["trust"].is_null(), "{s}");
    // A dns config, then a newer deploy: dns readers open the config's map.
    let cfg = c.inscribe(&format!(r#"{{"p":"dns","op":"config","name":"frog.dgb","map":{{"/":"{}"}}}}"#, page(2)), ann);
    assert!(site(&c)["dns_readers"].is_null(), "the config is the site");
    let d2 = deploy(&mut c, 3);
    let s = site(&c);
    assert_eq!((s["site"]["id"].as_str(), s["dns_readers"]["site"].as_str(), s["trust"].as_str()), (Some(d2.as_str()), Some(cfg.as_str()), Some("yellow")), "{s}");
    // One pointing at a page: they open that page.
    let pointed = c.inscribe(&format!(r#"{{"p":"dns","op":"config","name":"frog.dgb","site":"{}"}}"#, page(4)), ann);
    let d3 = deploy(&mut c, 5);
    let s = site(&c);
    assert_eq!((s["site"]["id"].as_str(), s["dns_readers"]["site"].as_str()), (Some(d3.as_str()), Some(page(4).as_str())), "{pointed} {s}");
    // Cleared after the deploy: they show none; ours is still the deploy.
    c.inscribe(r#"{"p":"dns","op":"config","name":"frog.dgb","site":""}"#, ann);
    let s = site(&c);
    assert_eq!(s["site"]["id"], d3.as_str());
    assert!(s["dns_readers"]["site"].is_null() && s["dns_readers"].is_object(), "{s}");
    assert_eq!(s["trust"], "yellow");
    let _ = d1;
}
