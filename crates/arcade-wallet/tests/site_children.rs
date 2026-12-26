//! A site's versions as children of its first deploy, from the wallet's own transactions through a real chain store:
//! what ordtap writes, the ord index lists (ordkids) and the site rules read (sites).
use arcade_chain::encode::write_varint;
use arcade_chain::hash::merkle_root;
use arcade_chain::params::{ChainParams, LITECOIN_MAIN};
use arcade_chain::{Block, Hash256, Header, OutPoint, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::{address, ord, ordkids, sites};
use arcade_wallet::ordtap::{self, Fields};
use arcade_wallet::tx::{self, TxOutSpec, Utxo};
use arcade_wallet::SecretKey;
use std::sync::Arc;

const POSTAGE: u64 = 5_460;
const EACH: u64 = 1_000_000;

fn key(n: u8) -> SecretKey {
    SecretKey::from_slice(&[n; 32]).unwrap()
}

/// `n`'s Legacy address, as this arcade's inscriber uses by default (a name's holder is read from those alone).
fn script(n: u8) -> Vec<u8> {
    let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &key(n));
    address::p2pkh_script(&address::hash160(&pk.serialize()))
}

/// A coinbase of `outs`.
fn coinbase(nonce: u32, outs: &[(u64, Vec<u8>)]) -> Tx {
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
    fn new(dir: &std::path::Path) -> Chain {
        let db = ChainDb::open(dir.join("chain.mdbx")).unwrap();
        let g = block(Hash256::ZERO, vec![coinbase(0, &[(50, script(1))])], 1);
        let mut p: ChainParams = LITECOIN_MAIN.clone();
        p.net = "ltcreg";
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        let p: &'static ChainParams = Box::leak(Box::new(p));
        db.add_indexer(p.chain_no, Arc::new(ord::OrdIndexer::new(&["names"]))).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        Chain { db, p, tip: g.hash(), n: 0 }
    }
    fn mine(&mut self, txs: Vec<Tx>, pays: &[(u64, Vec<u8>)]) -> Tx {
        self.n += 1;
        let cb = coinbase(self.n, pays);
        let mut all = vec![cb.clone()];
        all.extend(txs);
        let b = block(self.tip, all, self.n + 1);
        // (Made-up blocks carry no witness commitment.)
        self.db.connect_blocks_checked(self.p, &[b.clone()], false).unwrap();
        self.tip = b.hash();
        cb
    }
    fn fund(&mut self, who: u8) -> Utxo {
        let cb = self.mine(vec![], &[(EACH, script(who))]);
        Utxo { outpoint: OutPoint { txid: cb.txid, vout: 0 }, value: EACH, script: script(who) }
    }
    /// The coin `id` sits on, at its start.
    fn coin(&self, id: &str) -> Utxo {
        let (op, off) = ord::location(&self.db, self.p, id).unwrap();
        assert_eq!((off, ord::on_coin(&self.db, self.p, &op)), (0, vec![id.to_string()]), "alone at the start of its coin");
        let c = self.db.coin(self.p, &op).unwrap().unwrap();
        Utxo { outpoint: op, value: c.value, script: c.script }
    }
    /// `maker` inscribes `body` to `to`, naming `parent` when given; its coin is spent only when `spends`.
    fn inscribe(&mut self, body: &str, maker: u8, to: u8, parent: Option<&str>, spends: bool) -> String {
        let coin = self.fund(maker);
        let field = parent.map(|id| ordtap::id_field(id).unwrap());
        let f = Fields { content_type: b"application/json", metadata: None, metaprotocol: None, parent: field.as_deref() };
        let (k, own) = (key(maker), script(maker));
        let g = match parent.filter(|_| spends) {
            Some(id) => ordtap::inscribe_under(self.p, &k, &[k], &[coin], &own, &f, body.as_bytes(), &script(to), POSTAGE, &self.coin(id), 1_000, 1_000, 0),
            None => ordtap::inscribe(self.p, &k, &[k], &[coin], &own, &f, body.as_bytes(), &script(to), POSTAGE, 1_000, 1_000, 0),
        }
        .unwrap();
        let reveal = Tx::parse_with(&g.reveal, &self.p.format).unwrap();
        self.mine(vec![g.commit], &[(50, script(1))]);
        self.mine(vec![reveal], &[(50, script(1))]);
        format!("{}i0", g.txid.to_hex())
    }
    /// The inscription `id`'s coin, whole, from `from` to `to`.
    fn send(&mut self, id: &str, from: u8, to: u8) {
        let (fee, c) = (self.fund(from), self.coin(id));
        let outs = [TxOutSpec { value: c.value, script: script(to) }];
        let t = tx::sign_keys(self.p, 2, &[c, fee], &outs, &[key(from)], 0).unwrap();
        self.mine(vec![t], &[(50, script(1))]);
    }
    fn kids(&self, id: &str) -> Vec<String> {
        ordkids::children(&self.db, self.p.chain_no, id, 0, ordkids::PAGE).unwrap().0
    }
    /// (the site's deploy, its root), read by name.
    fn site(&self, name: &str) -> (String, Option<String>) {
        let named = ordkids::named(&self.db, self.p.chain_no, name).expect("listed");
        let s = sites::site(&self.db, self.p, name, &named);
        let mut all = sites::records(&self.db, self.p.chain_no, 0, ord::count(&self.db, self.p.chain_no));
        all.reverse();
        assert_eq!(s, sites::site(&self.db, self.p, name, &all), "an arcade reading the chain's records, as before, finds the same site");
        let id = s["site"]["id"].as_str().unwrap_or("").to_string();
        (id.clone(), sites::root(&self.db, self.p, name, s["holder"].as_str().unwrap(), &id, &named))
    }
    fn list_all(&self, batch: u64) {
        while { let (upto, end) = ordkids::backfill(&self.db, self.p, batch).unwrap(); upto < end } {}
    }
    fn rows(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let pre = self.p.chain_no.to_be_bytes().to_vec();
        self.db.store(self.p.chain_no).read(|r| r.scan_prefix(ordkids::KIDS, &pre)).unwrap().into_iter().filter(|(k, _)| k[2] != b'm').collect()
    }
}

#[test]
fn a_sites_versions_are_children_of_its_first_deploy() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let (ann, bob) = (7u8, 9u8);
    let dep = |n: u32| format!(r#"{{"p":"deploy","v":2,"name":"frog.ltc","entry":"/index.html","map":{{"/index.html":"{}i0"}}}}"#, format!("{n:02x}").repeat(32));
    c.inscribe(r#"{"x":"number 0 is never a name"}"#, bob, bob, None, false);
    let claim = c.inscribe(r#"{"p":"dns","op":"reg","name":"frog.ltc"}"#, ann, ann, None, false);
    let claim_at = c.coin(&claim).outpoint;
    let d1 = c.inscribe(&dep(1), ann, ann, None, false);
    // Before the older inscriptions are listed: no answer by name, never an incomplete one.
    assert!(ordkids::named(&c.db, c.p.chain_no, "frog.ltc").is_none());
    c.list_all(1_000);
    assert_eq!(c.site("frog.ltc"), (d1.clone(), Some(d1.clone())), "the first deploy is the root");

    // Two new versions under it. Each counts by its maker, as any deploy; the root keeps its place on its coin.
    let d2 = c.inscribe(&dep(2), ann, ann, Some(&d1), true);
    assert_eq!(c.site("frog.ltc"), (d2.clone(), Some(d1.clone())));
    let d3 = c.inscribe(&dep(3), ann, ann, Some(&d1), true);
    assert_eq!(c.site("frog.ltc"), (d3.clone(), Some(d1.clone())));
    assert_eq!(c.kids(&d1), [d2.clone(), d3.clone()], "oldest first");
    assert!(c.kids(&d2).is_empty());
    let row = ord::inscription(&c.db, c.p, &d3).unwrap();
    assert!(row["n"].as_i64().unwrap() > 0 && row["cursed"].is_null() && row["vindicated"].is_null(), "{row}");
    assert_eq!((row["parent"].as_str(), c.coin(&d1).value), (Some(d1.as_str()), POSTAGE));
    assert_eq!(c.coin(&claim).outpoint, claim_at, "the name's claim never moved");

    // Naming a parent without spending it makes no child, for its holder or for anyone.
    c.inscribe(&dep(4), bob, bob, Some(&d1), false);
    let loose = c.inscribe(&dep(5), ann, ann, Some(&d1), false);
    assert_eq!(c.kids(&d1), [d2.clone(), d3.clone()]);
    assert_eq!(c.site("frog.ltc"), (loose.clone(), Some(d1.clone())), "it is ann's newest deploy all the same");

    // ann gives the root away; bob makes a real child of it and gifts that to ann. A child of the root, held by the
    // holder, and still not the site: bob made it. Her next root is her oldest deploy that she still holds.
    c.send(&d1, ann, bob);
    let gift = c.inscribe(&dep(6), bob, ann, Some(&d1), true);
    assert_eq!(c.kids(&d1), [d2.clone(), d3.clone(), gift]);
    assert_eq!(c.site("frog.ltc"), (loose, Some(d2.clone())));

    // The background pass writes the very rows the blocks did, whatever its step.
    let live = c.rows();
    assert_eq!(live.len(), 3 + 6, "three children, six deploys by name");
    for batch in [1, 3, 1_000] {
        c.db.wstore(c.p.chain_no).unwrap().write(|w| { for (k, _) in &live { w.del(ordkids::KIDS, k)?; } w.del(ordkids::KIDS, &[&c.p.chain_no.to_be_bytes()[..], b"m"].concat()) }).unwrap();
        assert!(c.rows().is_empty() && !ordkids::done(&c.db, c.p.chain_no));
        c.list_all(batch);
        assert_eq!(c.rows(), live, "in steps of {batch}");
    }

    // The name goes to bob: his first deploy is a root of its own, though he holds ann's old one.
    c.send(&claim, ann, bob);
    let b1 = c.inscribe(&dep(7), bob, bob, None, false);
    assert_eq!(c.site("frog.ltc").0, b1);
    assert_ne!(c.site("frog.ltc").1, Some(d1), "ann made that one");
}

/// Pages: a hundred at a time, whether there are more, and past the end.
#[test]
fn children_come_in_pages() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Chain::new(dir.path());
    let root = c.inscribe("{}", 7, 7, None, false);
    let made: Vec<String> = (0..103).map(|i| c.inscribe(&format!(r#"{{"v":{i}}}"#), 7, 7, Some(&root), true)).collect();
    c.list_all(50);
    let at = |skip, n| ordkids::children(&c.db, c.p.chain_no, &root, skip, n).unwrap();
    assert_eq!(at(0, 100), (made[..100].to_vec(), true));
    assert_eq!(at(100, 100), (made[100..].to_vec(), false));
    assert_eq!(at(3, 100), (made[3..].to_vec(), false), "exactly a page left: no more after it");
    assert_eq!((at(103, 100), at(5_000, 100)), ((vec![], false), (vec![], false)));
    assert!(ordkids::children(&c.db, c.p.chain_no, &root, ordkids::SKIP_MAX, 100).is_err());
    assert!(ordkids::children(&c.db, c.p.chain_no, "frog", 0, 100).is_err());
}
