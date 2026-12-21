//! Dogecraft (arcade_ledger::dogecraft) through a real chain store with the ord and maps indexes: saves, crate lists
//! (test, then real), receipts, a listing's signed offer, a sale in the one-coin layout without its fee and the fee
//! paid after, a sale with its fee, a character crate, and a reorg. Every crate here is a real inscription moved by
//! real transactions; every offer is signed with a real key and checked as the index checks it.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::{hash160, merkle_root};
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::dogecraft as dc;
use secp256k1::{PublicKey, SecretKey, SECP256K1};
use serde_json::{json, Value};
use std::sync::Arc;

fn push(v: &[u8]) -> Vec<u8> {
    let mut s = Vec::new();
    match v.len() {
        n if n < 0x4c => s.push(n as u8),
        n if n <= 0xff => {
            s.push(0x4c);
            s.push(n as u8);
        }
        n => {
            s.push(0x4d);
            s.extend_from_slice(&(n as u16).to_le_bytes());
        }
    }
    s.extend_from_slice(v);
    s
}

/// A small number as a script number push (OP_0, OP_1..OP_16).
fn small(n: usize) -> Vec<u8> {
    vec![if n == 0 { 0 } else { 0x50 + n as u8 }]
}

struct Key {
    sk: SecretKey,
    pk: Vec<u8>,
}

impl Key {
    fn new(n: u8) -> Key {
        let sk = SecretKey::from_slice(&[n; 32]).unwrap();
        let pk = PublicKey::from_secret_key(SECP256K1, &sk).serialize().to_vec();
        Key { sk, pk }
    }
    fn script(&self) -> Vec<u8> {
        [vec![0x76, 0xa9, 0x14], hash160(&self.pk).to_vec(), vec![0x88, 0xac]].concat()
    }
    fn addr(&self, p: &ChainParams) -> String {
        arcade_ledger::address::base58check(p.p2pkh_version, &hash160(&self.pk))
    }
}

/// A transaction: inputs (txid, vout, scriptSig), outputs (value, script); `nonce` its lock time (unique).
fn txn(inputs: &[(Hash256, u32, Vec<u8>)], outs: &[(u64, Vec<u8>)], nonce: u32) -> Tx {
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
        for (prev, vout, sig) in inputs {
            o.extend_from_slice(&prev.0);
            o.extend_from_slice(&vout.to_le_bytes());
            write_varint(&mut o, sig.len() as u64);
            o.extend_from_slice(sig);
            o.extend_from_slice(&u32::MAX.to_le_bytes());
        }
    }
    write_varint(&mut o, outs.len() as u64);
    for (v, s) in outs {
        o.extend_from_slice(&v.to_le_bytes());
        write_varint(&mut o, s.len() as u64);
        o.extend_from_slice(s);
    }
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

/// A coin: (txid, vout, value).
type Coin = (Hash256, u32, u64);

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
        let g = block(Hash256::ZERO, vec![txn(&[], &[(50, vec![0x51])], 0)], 1);
        let mut p: ChainParams = DIGIBYTE_MAIN.clone();
        p.net = "dgbreg";
        p.genesis = Box::leak(g.hash().to_hex().into_boxed_str());
        p.genesis_header = "";
        p.format = arcade_chain::params::PEPECOIN_TEST.format.clone();
        let p: &'static ChainParams = Box::leak(Box::new(p));
        db.add_indexer(p.chain_no, Arc::new(arcade_ledger::ord::OrdIndexer::new(&["maps"]))).unwrap();
        db.connect_blocks(p, &[g.clone()]).unwrap();
        let mut ch = Chain { db, p, tip: g.hash(), nonce: 1, _dir: dir };
        for _ in 0..8 {
            ch.mine(vec![]);
        }
        ch
    }
    fn mine(&mut self, mut txs: Vec<Tx>) -> Hash256 {
        self.nonce += 1;
        txs.insert(0, txn(&[], &[(5000, vec![0x51])], self.nonce));
        let b = block(self.tip, txs, self.nonce);
        self.db.connect_blocks_checked(self.p, &[b.clone()], false).unwrap();
        self.tip = b.hash();
        b.hash()
    }
    fn undo(&mut self) {
        self.tip = self.db.disconnect_tip(self.p.chain_no).unwrap().hash;
    }
    /// A new coin of `value` to `script` (made up: a null input), in its own block.
    fn coin(&mut self, value: u64, script: &[u8]) -> Coin {
        self.nonce += 1;
        let t = txn(&[], &[(value, script.to_vec())], self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        (id, 0, value)
    }
    /// An inscription of `body` (type `ct`) first sent to `to`: its id and its coin.
    fn inscribe(&mut self, ct: &str, body: &[u8], to: &[u8]) -> (String, Coin) {
        let fund = self.coin(200_000, &[0x51]);
        // Pieces of 240 bytes, as Doginals inscribers write them (a push over 255 bytes reads as wonky-ord does).
        let chunks: Vec<&[u8]> = body.chunks(240).collect();
        let mut s = [push(b"ord"), small(chunks.len()), push(ct.as_bytes())].concat();
        for (i, ch) in chunks.iter().enumerate() {
            s.extend(small(chunks.len() - 1 - i));
            s.extend(push(ch));
        }
        s.extend(push(&[0x30; 71]));
        self.nonce += 1;
        let t = txn(&[(fund.0, 0, s)], &[(100_000, to.to_vec())], self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        (format!("{}i0", id.to_hex()), (id, 0, 100_000))
    }
    fn json(&mut self, v: Value, to: &Key) -> (String, Coin) {
        self.inscribe("application/json", v.to_string().as_bytes(), &to.script())
    }
    /// The inscription on `coin` sent whole to `to`.
    fn send(&mut self, coin: Coin, to: &[u8]) -> Coin {
        self.nonce += 1;
        let t = txn(&[(coin.0, coin.1, push(&[0x30; 71]))], &[(coin.2, to.to_vec())], self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        (id, 0, coin.2)
    }
    fn info(&self, id: &str) -> Value {
        dc::crate_info(&self.db, self.p, id).unwrap_or(Value::Null)
    }
}

/// The seller's offer for the crate on `coin` (prev tx `prev`, or none: a mint offer is small): input 1 the crate,
/// output 1 the seller's payment, signed SIGHASH_SINGLE|ANYONECANPAY. Input 0 and output 0 are the buyer's to fill.
/// Base64 PSBT.
fn offer(p: &ChainParams, seller: &Key, coin: Coin, prev: Option<&Tx>, pay: u64) -> (String, Vec<u8>) {
    let unsigned = txn(&[(Hash256::ZERO, 0, vec![]), (coin.0, coin.1, vec![])], &[(0, vec![]), (pay, seller.script())], 0);
    let digest = dc::sighash_single_acp(&unsigned, 1, &seller.script(), 0x83).unwrap();
    let mut sig = SECP256K1.sign_ecdsa(&secp256k1::Message::from_digest(digest), &seller.sk).serialize_der().to_vec();
    sig.push(0x83);
    let mut b = b"psbt\xff".to_vec();
    let kv = |b: &mut Vec<u8>, k: &[u8], v: &[u8]| {
        write_varint(b, k.len() as u64);
        b.extend_from_slice(k);
        write_varint(b, v.len() as u64);
        b.extend_from_slice(v);
    };
    kv(&mut b, &[0], &unsigned.encode_legacy());
    b.push(0);
    b.push(0); // input 0: the buyer's
    if let Some(prev) = prev {
        kv(&mut b, &[0], &prev.raw);
    }
    kv(&mut b, &[[2u8].as_slice(), &seller.pk].concat(), &sig);
    b.push(0);
    b.push(0);
    b.push(0);
    use base64::Engine as _;
    let _ = p;
    (base64::engine::general_purpose::STANDARD.encode(&b), sig)
}

#[test]
fn crates_open_list_sell_and_pay_their_fee() {
    let creator = Key::new(1);
    let (opener, seller, buyer, stranger) = (Key::new(2), Key::new(3), Key::new(4), Key::new(5));
    // The creator for this regtest chain (crate::dogecraft::cfg), before any block is read.
    let p0 = {
        let mut p: ChainParams = DIGIBYTE_MAIN.clone();
        p.net = "dgbreg";
        p
    };
    std::env::set_var("ARCADE_DOGECRAFT_CREATOR", creator.addr(&p0));
    let mut ch = Chain::new();
    let p = ch.p;
    let c = p.chain_no;
    let (o_addr, s_addr, b_addr) = (opener.addr(p), seller.addr(p), buyer.addr(p));

    // ---- maps and saves
    let (_, map1) = ch.inscribe("text/plain;charset=utf-8", b"1.dogemap", &opener.script());
    ch.inscribe("text/plain;charset=utf-8", b"2.dogemap", &buyer.script());
    ch.json(json!({"p": "dogecraft", "op": "save", "v": 1, "map": "1.dogemap", "rev": 1, "d": "a"}), &opener);
    let (save2, _) = ch.json(json!({"p": "dogecraft", "op": "save", "v": 1, "map": "1.dogemap", "rev": 2, "d": "b"}), &opener);
    // Someone else's save of the same map never counts.
    ch.json(json!({"p": "dogecraft", "op": "save", "v": 1, "map": "1.dogemap", "rev": 9, "d": "x"}), &stranger);
    let s = dc::saves(&ch.db, p, None, 0, 50);
    assert_eq!(s["total"], 1, "{s}");
    assert_eq!((s["items"][0]["save_id"].as_str(), s["items"][0]["rev"].as_u64()), (Some(save2.as_str()), Some(2)));
    // The map sold: its new holder starts afresh; sold back: still afresh (made before it last moved).
    let map1 = ch.send(map1, &stranger.script());
    assert_eq!(dc::saves(&ch.db, p, Some(1), 0, 50)["total"], 0);
    ch.send(map1, &opener.script());
    assert_eq!(dc::saves(&ch.db, p, Some(1), 0, 50)["total"], 0, "a map bought back starts afresh");
    let (save3, _) = ch.json(json!({"p": "dogecraft", "op": "save", "v": 1, "map": "1.dogemap", "rev": 1, "d": "c"}), &opener);
    assert_eq!(dc::saves(&ch.db, p, Some(1), 0, 50)["items"][0]["save_id"], save3.as_str());

    // ---- crates: inscribed to the creator; a test list
    let png = |n: u8| [b"\x89PNG crate ".as_slice(), &[n]].concat();
    let (t_id, t_coin) = ch.inscribe("image/png", &png(0), &creator.script());
    let (a_id, a_coin) = ch.inscribe("image/png", &png(1), &creator.script());
    let (b_id, b_coin) = ch.inscribe("image/png", &png(2), &creator.script());
    // Not the creator's: never a crate, whatever a list says.
    let (x_id, _) = ch.inscribe("image/png", &png(3), &stranger.script());
    let test_list = json!({"p": "dogecraft", "op": "crates", "v": 1, "test": true,
                           "crates": [{"id": t_id, "n": "00001", "kind": "supply", "tier": 1}, {"id": x_id, "n": "00002", "kind": "supply", "tier": 1}]});
    // From anyone else, a list counts for nothing.
    ch.json(test_list.clone(), &stranger);
    assert!(dc::crate_info(&ch.db, p, &t_id).is_none());
    ch.json(test_list, &creator);
    assert!(dc::crate_info(&ch.db, p, &x_id).is_none(), "not born to the creator");
    let t = ch.info(&t_id);
    assert_eq!((t["n"].as_str(), t["real"].as_bool(), t["opened"].as_bool()), (Some("00001"), Some(true), Some(false)), "{t}");
    // In the creator's wallet it can't be opened.
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": t_id, "n": "00001", "map": "1.dogemap", "by": creator.addr(p)}), &creator);
    assert_eq!(ch.info(&t_id)["opened"], false);
    // Sent to the opener, who opens it into their map.
    ch.send(t_coin, &opener.script());
    assert_eq!(dc::crates_of(&ch.db, p, &o_addr).len(), 1);
    // A receipt with the wrong n, or made by someone else, doesn't count.
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": t_id, "n": 1, "map": "1.dogemap", "by": o_addr}), &opener);
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": t_id, "n": "00001", "map": "1.dogemap", "by": o_addr}), &stranger);
    assert_eq!(ch.info(&t_id)["opened"], false);
    let (receipt, _) = ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": t_id, "n": "00001", "map": "1.dogemap", "by": o_addr}), &opener);
    let t = ch.info(&t_id);
    assert_eq!((t["opened"].as_bool(), t["open"]["receipt"].as_str(), t["open"]["mapOk"].as_bool()), (Some(true), Some(receipt.as_str()), Some(true)), "{t}");
    assert_eq!(t["open"]["hash"].as_str().map(|h| h.len()), Some(64));
    // A second receipt never counts.
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": t_id, "n": "00001", "map": "1.dogemap", "by": o_addr}), &opener);
    assert_eq!(ch.info(&t_id)["open"]["receipt"], receipt.as_str());
    assert_eq!(dc::opened_by(&ch.db, p, &o_addr).len(), 1);

    // ---- the real list: test crates stop counting
    ch.json(json!({"p": "dogecraft", "op": "crates", "v": 1, "crates": [{"id": a_id, "n": 1, "kind": "supply", "tier": 2}, {"id": b_id, "n": 2, "kind": "character", "tier": 1}]}), &creator);
    assert_eq!(ch.info(&t_id)["real"], false);
    assert_eq!(ch.info(&a_id)["real"], true);
    // A test list after the real one counts for nothing.
    let (late, _) = ch.inscribe("image/png", &png(4), &creator.script());
    ch.json(json!({"p": "dogecraft", "op": "crates", "v": 1, "test": true, "crates": [{"id": late, "n": "00009", "kind": "supply", "tier": 1}]}), &creator);
    assert!(dc::crate_info(&ch.db, p, &late).is_none());

    // ---- a listing: the seller's signed offer
    let a_coin = ch.send(a_coin, &seller.script());
    let b_coin = ch.send(b_coin, &seller.script());
    let a_prev = ch.db.tx_raw(p, &a_coin.0).unwrap().unwrap().0;
    let a_prev = Tx::parse_with(&a_prev, &p.format).unwrap();
    let (price, fee) = (2_500_000_000u64, 25_000_000u64);
    let (psbt, sig) = offer(p, &seller, a_coin, Some(&a_prev), price - fee);
    // Refused: a fee under 1%, paying the seller less than price - fee, signed by another key, or listed by another.
    ch.json(json!({"p": "dogecraft", "op": "list", "v": 1, "crate": a_id, "n": 1, "price": price, "fee": fee - 1, "seller": s_addr, "psbt": psbt}), &seller);
    let (cheap, _) = offer(p, &seller, a_coin, Some(&a_prev), price - fee - 1);
    ch.json(json!({"p": "dogecraft", "op": "list", "v": 1, "crate": a_id, "n": 1, "price": price, "fee": fee, "seller": s_addr, "psbt": cheap}), &seller);
    let (forged, _) = offer(p, &stranger, a_coin, Some(&a_prev), price - fee);
    ch.json(json!({"p": "dogecraft", "op": "list", "v": 1, "crate": a_id, "n": 1, "price": price, "fee": fee, "seller": s_addr, "psbt": forged}), &seller);
    ch.json(json!({"p": "dogecraft", "op": "list", "v": 1, "crate": a_id, "n": 1, "price": price, "fee": fee, "seller": s_addr, "psbt": psbt}), &stranger);
    assert!(ch.info(&a_id)["listing"].is_null(), "{}", ch.info(&a_id));
    let (listing, _) = ch.json(json!({"p": "dogecraft", "op": "list", "v": 1, "crate": a_id, "n": 1, "price": price, "fee": fee, "seller": s_addr, "psbt": psbt}), &seller);
    assert_eq!(ch.info(&a_id)["listing"]["listingId"], listing.as_str());
    assert_eq!((ch.info(&a_id)["listing"]["psbt"].as_str(), ch.info(&a_id)["listing"]["pay"].as_u64()), (Some(psbt.as_str()), Some(price - fee)), "a buyer completes the offer itself");
    let l = dc::listings(&ch.db, p, &json!({"kind": "supply"}));
    assert_eq!((l["total"].as_u64(), l["items"][0]["price"].as_u64()), (Some(1), Some(price)), "{l}");
    assert_eq!(dc::listings(&ch.db, p, &json!({"kind": "character"}))["total"], 0);
    // Listed: the seller can't open it.
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": a_id, "n": 1, "map": "1.dogemap", "by": s_addr}), &seller);
    assert_eq!(ch.info(&a_id)["opened"], false);

    // ---- bought in the one-coin layout, without the market fee
    let pay = ch.coin(3_000_000_000, &buyer.script());
    let more = ch.coin(10_000_000, &buyer.script());
    let unlock = [push(&sig), push(&seller.pk)].concat();
    ch.nonce += 1;
    let buy = txn(
        &[(pay.0, pay.1, push(&[0x30; 71])), (a_coin.0, a_coin.1, unlock.clone()), (more.0, more.1, push(&[0x30; 71]))],
        &[(pay.2 - (price - fee), buyer.script()), (price - fee, seller.script()), (a_coin.2, buyer.script()), (9_000_000, buyer.script())],
        ch.nonce,
    );
    ch.mine(vec![buy.clone()]);
    let a = ch.info(&a_id);
    assert_eq!(a["holder"], b_addr.as_str(), "the crate lands on the buyer: {a}");
    assert!(a["listing"].is_null());
    assert_eq!((a["feeUnpaid"].as_bool(), a["feeOwed"].as_u64(), a["soldFor"].as_u64()), (Some(true), Some(fee), Some(price)), "{a}");
    let sold = dc::sales(&ch.db, p, Some(&a_id), None);
    assert_eq!((sold.len(), sold[0]["buyer"].as_str(), sold[0]["paid"].as_bool()), (1, Some(b_addr.as_str()), Some(false)));
    assert_eq!(dc::sales(&ch.db, p, None, Some(&s_addr)).len(), 1);
    assert_eq!(dc::listings(&ch.db, p, &json!({}))["total"], 0, "sold: the listing is dead");
    // Owing its fee, it doesn't open.
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": a_id, "n": 1, "map": "2.dogemap", "by": b_addr}), &buyer);
    assert_eq!(ch.info(&a_id)["opened"], false);
    // Paid: the crate to the buyer's own address and the fee to the creator in one transaction.
    let fees = ch.coin(50_000_000, &buyer.script());
    ch.nonce += 1;
    let a_now: Coin = (buy.txid, 2, a_coin.2);
    let settle = txn(&[(a_now.0, a_now.1, push(&[0x30; 71])), (fees.0, fees.1, push(&[0x30; 71]))],
                     &[(a_now.2, buyer.script()), (fee, creator.script()), (20_000_000, buyer.script())], ch.nonce);
    ch.mine(vec![settle]);
    assert_eq!(ch.info(&a_id)["feeUnpaid"], false);
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": a_id, "n": 1, "map": "2.dogemap", "by": b_addr}), &buyer);
    let a = ch.info(&a_id);
    assert_eq!((a["opened"].as_bool(), a["open"]["mapOk"].as_bool()), (Some(true), Some(true)), "{a}");

    // ---- a character crate, sold with its fee, then opened
    let b_prev = Tx::parse_with(&ch.db.tx_raw(p, &b_coin.0).unwrap().unwrap().0, &p.format).unwrap();
    let (price2, fee2) = (50_000_000u64, 1_000_000u64);
    let (psbt2, sig2) = offer(p, &seller, b_coin, Some(&b_prev), price2 - fee2);
    ch.json(json!({"p": "dogecraft", "op": "list", "v": 1, "crate": b_id, "n": 2, "price": price2, "fee": fee2, "seller": s_addr, "psbt": psbt2}), &seller);
    assert_eq!(dc::listings(&ch.db, p, &json!({"kind": "character", "opened": false}))["total"], 1);
    let pay2 = ch.coin(100_000_000, &buyer.script());
    let more2 = ch.coin(10_000_000, &buyer.script());
    ch.nonce += 1;
    let buy2 = txn(
        &[(pay2.0, pay2.1, push(&[0x30; 71])), (b_coin.0, b_coin.1, [push(&sig2), push(&seller.pk)].concat()), (more2.0, more2.1, push(&[0x30; 71]))],
        &[(pay2.2 - (price2 - fee2), buyer.script()), (price2 - fee2, seller.script()), (b_coin.2, buyer.script()), (fee2, creator.script()), (8_000_000, buyer.script())],
        ch.nonce,
    );
    ch.mine(vec![buy2]);
    let b = ch.info(&b_id);
    assert_eq!((b["holder"].as_str(), b["feeUnpaid"].as_bool()), (Some(b_addr.as_str()), Some(false)), "{b}");
    assert_eq!(dc::sales(&ch.db, p, Some(&b_id), None)[0]["paid"], true);
    assert_eq!(dc::crates_of(&ch.db, p, &b_addr).len(), 2);
    assert!(dc::crates_of(&ch.db, p, &s_addr).is_empty());
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": b_id, "n": 2, "by": b_addr}), &buyer);
    let b = ch.info(&b_id);
    let who = b["character"].as_str().unwrap_or("").to_string();
    assert!(dc::CHARACTERS.iter().any(|c| c.0 == who), "{b}");
    assert_eq!(who, dc::character(&b_id, b["open"]["receipt"].as_str().unwrap(), b["open"]["hash"].as_str().unwrap()));
    // ---- a reorg takes the opening back
    ch.undo();
    assert_eq!(ch.info(&b_id)["opened"], false);
    assert_eq!(dc::opened_by(&ch.db, p, &b_addr).len(), 1);
    let _ = c;
}

/// Saves from before an arcade kept this index are filled in from the ord index's own rows, and count the same.
#[test]
fn saves_from_before_the_index_are_filled_in() {
    let opener = Key::new(2);
    let mut ch = Chain::new();
    let p = ch.p;
    let c = p.chain_no;
    std::env::set_var("ARCADE_DOGECRAFT_CREATOR", Key::new(1).addr(p));
    ch.inscribe("text/plain;charset=utf-8", b"3.dogemap", &opener.script());
    let big = "z".repeat(3000);
    for rev in 1..=3 {
        ch.json(json!({"p": "dogecraft", "op": "save", "v": 1, "map": "3.dogemap", "rev": rev, "d": big}), &opener);
    }
    let before = dc::saves(&ch.db, p, None, 0, 50);
    assert_eq!(before["items"][0]["rev"], 3, "{before}");
    // As an arcade from before this index: no save rows, the fill not begun.
    let pre = arcade_store::KeyBuf::new().u16(c).done();
    ch.db.wstore(c).unwrap().write(|w| {
        for (k, _) in w.scan_prefix(dc::SAVE, &pre)? {
            w.del(dc::SAVE, &k)?;
        }
        Ok(())
    }).unwrap();
    assert_eq!(dc::saves(&ch.db, p, None, 0, 50)["total"], 0);
    assert!(!dc::filled(&ch.db, c));
    let mut rounds = 0;
    while !dc::fill(&ch.db, p, 2).unwrap() {
        rounds += 1;
        assert!(rounds < 20);
    }
    assert!(dc::filled(&ch.db, c));
    let after = dc::saves(&ch.db, p, None, 0, 50);
    assert_eq!(after["items"], before["items"], "{after}");
}

/// The creator's mint: offers in a crate list, crates from before the index filled in, a mint (a sale from the creator
/// with no fee owed), an offer dead once the creator moves its crate and given again by a later list, the mempool
/// counted, and test offers ending with the first real list.
#[test]
fn the_mint_sells_from_the_creator() {
    let creator = Key::new(1);
    let (buyer, stranger) = (Key::new(6), Key::new(7));
    let mut ch = Chain::new();
    let p = ch.p;
    let c = p.chain_no;
    std::env::set_var("ARCADE_DOGECRAFT_CREATOR", creator.addr(p));
    let (c_addr, b_addr) = (creator.addr(p), buyer.addr(p));
    let none = |_: &arcade_chain::OutPoint| false;
    ch.inscribe("text/plain;charset=utf-8", b"5.dogemap", &buyer.script());

    // ---- crates and a list from before this index: wiped, then filled in
    let png = |n: u8| [b"\x89PNG mint ".as_slice(), &[n]].concat();
    let (z_id, _) = ch.inscribe("image/png", &png(0), &creator.script());
    let (m1, m1c) = ch.inscribe("image/png", &png(1), &creator.script());
    let (m2, m2c) = ch.inscribe("image/png", &png(2), &creator.script());
    let (m3, m3c) = ch.inscribe("image/png", &png(3), &creator.script());
    ch.json(json!({"p": "dogecraft", "op": "crates", "v": 1, "test": true, "crates": [{"id": z_id, "n": "00099", "kind": "supply", "tier": 3}]}), &creator);
    assert!(dc::crate_info(&ch.db, p, &z_id).is_some());
    let pre = arcade_store::KeyBuf::new().u16(c).done();
    ch.db.wstore(c).unwrap().write(|w| {
        for t in dc::TABLES {
            for (k, _) in w.scan_prefix(t, &pre)? {
                w.del(t, &k)?;
            }
        }
        Ok(())
    }).unwrap();
    assert!(dc::crate_info(&ch.db, p, &z_id).is_none());
    while !dc::fill(&ch.db, p, 3).unwrap() {}
    let z = ch.info(&z_id);
    assert_eq!((z["n"].as_str(), z["holder"].as_str()), (Some("00099"), Some(c_addr.as_str())), "a list from before is filled in: {z}");

    // ---- a test list with mint offers (small: no previous transaction)
    let (p1, p3) = (500_000_000u64, 2_500_000_000u64);
    let (o1, sig1) = offer(p, &creator, m1c, None, p1);
    let (bad, _) = offer(p, &stranger, m2c, None, p1);
    let (o3, _) = offer(p, &creator, m3c, None, p3);
    let (cheap, _) = offer(p, &creator, m2c, None, p1 - 1);
    ch.json(json!({"p": "dogecraft", "op": "crates", "v": 1, "test": true, "mint": {"to": c_addr, "prices": {"supply1": p1}}, "crates": [
        {"id": m1, "n": "00001", "kind": "supply", "tier": 1, "price": p1, "psbt": o1},
        {"id": m2, "n": "00002", "kind": "supply", "tier": 1, "price": p1, "psbt": bad},
        {"id": m3, "n": "00003", "kind": "character", "tier": 1, "price": p3, "psbt": o3}]}), &creator);
    let st = dc::mint_state(&ch.db, p, &none);
    assert_eq!((st["open"].as_bool(), st["test"].as_bool(), st["to"].as_str()), (Some(true), Some(true), Some(c_addr.as_str())), "{st}");
    let tier = |st: &Value, kind: &str, t: u64| st["tiers"].as_array().unwrap().iter().find(|x| x["kind"] == kind && x["tier"] == t).cloned().unwrap_or(Value::Null);
    assert_eq!((tier(&st, "supply", 1)["left"].as_u64(), tier(&st, "supply", 1)["total"].as_u64(), tier(&st, "supply", 1)["price"].as_u64()), (Some(1), Some(1), Some(p1)), "a forged offer doesn't count: {st}");
    assert_eq!(tier(&st, "character", 1)["left"], 1);
    // A later list's offer paying less than its price: still not counted.
    ch.json(json!({"p": "dogecraft", "op": "crates", "v": 1, "test": true, "mint": {"to": c_addr}, "crates": [{"id": m2, "n": "00002", "kind": "supply", "tier": 1, "price": p1, "psbt": cheap}]}), &creator);
    assert_eq!(tier(&dc::mint_state(&ch.db, p, &none), "supply", 1)["left"], 1);
    // Waiting in the mempool already: not handed out.
    let busy = |op: &arcade_chain::OutPoint| op.txid == m1c.0;
    assert_eq!(tier(&dc::mint_state(&ch.db, p, &busy), "supply", 1)["left"], 0);
    assert!(dc::mint_pick(&ch.db, p, "supply", 1, 7, &busy).is_none());
    let pick = dc::mint_pick(&ch.db, p, "supply", 1, 7, &none).unwrap();
    assert_eq!((pick["id"].as_str(), pick["psbt"].as_str(), pick["price"].as_u64()), (Some(m1.as_str()), Some(o1.as_str()), Some(p1)), "{pick}");
    assert_eq!(ch.info(&m1)["mint"]["price"], p1);

    // ---- minted, in the one-coin layout with no fee output
    let pay = ch.coin(1_000_000_000, &buyer.script());
    let more = ch.coin(10_000_000, &buyer.script());
    ch.nonce += 1;
    let mint = txn(
        &[(pay.0, pay.1, push(&[0x30; 71])), (m1c.0, m1c.1, [push(&sig1), push(&creator.pk)].concat()), (more.0, more.1, push(&[0x30; 71]))],
        &[(pay.2 - p1, buyer.script()), (p1, creator.script()), (m1c.2, buyer.script()), (9_000_000, buyer.script())],
        ch.nonce,
    );
    ch.mine(vec![mint]);
    let m = ch.info(&m1);
    assert_eq!((m["holder"].as_str(), m["minted"].as_bool(), m["feeUnpaid"].as_bool()), (Some(b_addr.as_str()), Some(true), Some(false)), "{m}");
    assert!(m["mint"].is_null());
    let sold = dc::sales(&ch.db, p, Some(&m1), None);
    assert_eq!((sold.len(), sold[0]["mint"].as_bool(), sold[0]["paid"].as_bool(), sold[0]["price"].as_u64()), (1, Some(true), Some(true), Some(p1)), "{sold:?}");
    assert_eq!(dc::sales(&ch.db, p, None, Some(&b_addr)).len(), 1);
    let st = dc::mint_state(&ch.db, p, &none);
    assert_eq!((tier(&st, "supply", 1)["left"].as_u64(), tier(&st, "supply", 1)["total"].as_u64()), (Some(0), Some(1)), "{st}");
    assert!(dc::mint_pick(&ch.db, p, "supply", 1, 1, &none).is_none(), "SOLD_OUT");
    assert_eq!(dc::crates_of(&ch.db, p, &b_addr).len(), 1);
    // The buyer opens it like any crate.
    ch.json(json!({"p": "dogecraft", "op": "open", "v": 1, "crate": m1, "n": "00001", "map": "5.dogemap", "by": b_addr}), &buyer);
    assert_eq!(ch.info(&m1)["opened"], true);

    // ---- the creator moves a crate: its offer is dead, and a later list's offer counts
    let m3c = ch.send(m3c, &creator.script());
    assert!(tier(&dc::mint_state(&ch.db, p, &none), "character", 1).is_null(), "no character crate can be minted now");
    assert!(dc::mint_pick(&ch.db, p, "character", 1, 0, &none).is_none());
    let (o3b, _) = offer(p, &creator, m3c, None, p3 * 2);
    ch.json(json!({"p": "dogecraft", "op": "crates", "v": 1, "test": true, "mint": {"to": c_addr}, "crates": [{"id": m3, "n": "00003", "kind": "character", "tier": 1, "price": p3 * 2, "psbt": o3b}]}), &creator);
    let st = dc::mint_state(&ch.db, p, &none);
    assert_eq!((tier(&st, "character", 1)["left"].as_u64(), tier(&st, "character", 1)["price"].as_u64()), (Some(1), Some(p3 * 2)), "{st}");
    // The old offer can't be used: it isn't the crate's coin any more.
    assert_eq!(dc::mint_pick(&ch.db, p, "character", 1, 0, &none).unwrap()["psbt"], o3b.as_str());

    // ---- the first real list: test crates and their offers stop counting
    let (r1, r1c) = ch.inscribe("image/png", &png(9), &creator.script());
    let (or1, _) = offer(p, &creator, r1c, None, p1);
    ch.json(json!({"p": "dogecraft", "op": "crates", "v": 1, "mint": {"to": c_addr}, "crates": [{"id": r1, "n": 1, "kind": "supply", "tier": 2, "price": p1, "psbt": or1}]}), &creator);
    let st = dc::mint_state(&ch.db, p, &none);
    assert_eq!(st["test"], false);
    assert_eq!(st["tiers"].as_array().map(|t| t.len()), Some(1), "only the real crate: {st}");
    assert_eq!(tier(&st, "supply", 2)["left"], 1);
    assert!(dc::mint_pick(&ch.db, p, "character", 1, 0, &none).is_none());
    // A reorg takes the real list back: the test offers count again.
    ch.undo();
    assert_eq!(tier(&dc::mint_state(&ch.db, p, &none), "character", 1)["left"], 1);
}
