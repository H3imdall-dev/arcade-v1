//! HDPlay (arcade_ledger::hdplay) through a real chain store with the ord and maps indexes. Every inscription here is
//! signed (its reveal's lock script starts with its maker's key, as the Doginals inscribers write it), every item is a
//! real inscription moved by real transactions, and every offer is signed with a real key and checked as the index
//! checks it.
use arcade_chain::encode::write_varint;
use arcade_chain::hash::{hash160, merkle_root};
use arcade_chain::params::{ChainParams, DIGIBYTE_MAIN};
use arcade_chain::{Block, Hash256, Header, Tx};
use arcade_chaindb::ChainDb;
use arcade_ledger::hdplay as hd;
use secp256k1::{PublicKey, SecretKey, SECP256K1};
use serde_json::{json, Value};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

/// Counts what each thread holds and the most it held (a block is read into the indexes on the thread that connects it).
struct Counting;

thread_local! {
    static HELD: Cell<isize> = const { Cell::new(0) };
    static MOST: Cell<isize> = const { Cell::new(0) };
}

fn count(n: isize) {
    let _ = HELD.try_with(|h| {
        h.set(h.get() + n);
        let _ = MOST.try_with(|m| m.set(m.get().max(h.get())));
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count(l.size() as isize);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(-(l.size() as isize));
        System.dealloc(p, l)
    }
    // (Counted as both at once while it moves, as it may be.)
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        count(new as isize);
        count(-(l.size() as isize));
        System.realloc(p, l, new)
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// What `f` gives, the most memory this thread held during it beyond what it held before, and how long it took.
fn measured<T>(f: impl FnOnce() -> T) -> (T, usize, std::time::Duration) {
    let was = HELD.get();
    MOST.set(was);
    let t = std::time::Instant::now();
    let x = f();
    (x, (MOST.get() - was) as usize, t.elapsed())
}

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

/// A number as a script number push (OP_0, OP_1..OP_16, or its little-endian bytes for a big body's countdown).
fn small(n: usize) -> Vec<u8> {
    if n <= 16 {
        return vec![if n == 0 { 0 } else { 0x50 + n as u8 }];
    }
    let mut b = Vec::new();
    let mut x = n;
    while x > 0 {
        b.push((x & 0xff) as u8);
        x >>= 8;
    }
    if b.last().is_some_and(|l| l & 0x80 != 0) {
        b.push(0);
    }
    push(&b)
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
    /// A Doginal's lock: the key, OP_CHECKSIGVERIFY, drops, OP_TRUE.
    fn redeem(&self) -> Vec<u8> {
        [vec![33u8], self.pk.clone(), vec![0xad, 0x75, 0x75, 0x51]].concat()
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

/// A Dogecoin signed message of `text` by `k` (the wallet's signmessage: compact, recoverable, compressed key), base64.
fn sign_text(text: &str, k: &Key) -> String {
    use base64::Engine as _;
    let rs = SECP256K1.sign_ecdsa_recoverable(&secp256k1::Message::from_digest(hd::message_digest(text)), &k.sk);
    let (rec, sig) = rs.serialize_compact();
    let mut raw = vec![31 + rec.to_i32() as u8];
    raw.extend_from_slice(&sig);
    base64::engine::general_purpose::STANDARD.encode(raw)
}

/// The other valid form of a recoverable signature: n - s and the other recovery bit.
fn other_form(sig: &str) -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut raw = b64.decode(sig).unwrap();
    const N: [u8; 32] = [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36,
        0x41, 0x41,
    ];
    let mut borrow = 0i16;
    for i in (0..32).rev() {
        let d = N[i] as i16 - raw[33 + i] as i16 - borrow;
        borrow = (d < 0) as i16;
        raw[33 + i] = d.rem_euclid(256) as u8;
    }
    raw[0] = 31 + ((raw[0] - 31) ^ 1);
    b64.encode(raw)
}

/// An op as a game writes it (docs/HDPLAY.md "Signed ops"): its JSON text, then that text's signature as its last
/// member: `{...,"sig":"<base64>"}`.
fn signed_op(v: &Value, k: &Key) -> Vec<u8> {
    let s = v.to_string();
    format!("{},\"sig\":\"{}\"}}", &s[..s.len() - 1], sign_text(&s, k)).into_bytes()
}

struct Chain {
    db: ChainDb,
    p: &'static ChainParams,
    tip: Hash256,
    nonce: u32,
    /// Every block, when a test asks for them (put in before its first one is mined).
    log: Option<Vec<Block>>,
    _dir: tempfile::TempDir,
}

impl Chain {
    fn new() -> Chain {
        Chain::kept_blocks(false)
    }
    /// (`log`: every block is kept beside the store, to read the chain again another way.)
    fn kept_blocks(log: bool) -> Chain {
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
        let mut ch = Chain { db, p, tip: g.hash(), nonce: 1, log: log.then(|| vec![g]), _dir: dir };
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
        if let Some(l) = &mut self.log {
            l.push(b);
        }
        self.tip
    }
    fn undo(&mut self) {
        self.tip = self.db.disconnect_tip(self.p.chain_no).unwrap().hash;
    }
    fn height(&self) -> u32 {
        self.db.tip(self.p.chain_no).unwrap().unwrap().height
    }
    /// A new coin of `value` to `script` (made up: a null input), in its own block.
    fn coin(&mut self, value: u64, script: &[u8]) -> Coin {
        self.nonce += 1;
        let t = txn(&[], &[(value, script.to_vec())], self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        (id, 0, value)
    }
    /// An inscription of `body` (type `ct`), its reveal signed by `by` (None: a lock with no key), first sent to `to`.
    fn inscribe_by(&mut self, ct: &str, body: &[u8], by: Option<&Key>, to: &[u8]) -> (String, Coin) {
        let fund = self.coin(200_000, &[0x51]);
        // Pieces of 240 bytes, as Doginals inscribers write them.
        let chunks: Vec<&[u8]> = body.chunks(240).collect();
        let mut s = [push(b"ord"), small(chunks.len()), push(ct.as_bytes())].concat();
        for (i, ch) in chunks.iter().enumerate() {
            s.extend(small(chunks.len() - 1 - i));
            s.extend(push(ch));
        }
        s.extend(push(&[0x30; 71]));
        s.extend(push(&by.map(|k| k.redeem()).unwrap_or_else(|| vec![0x51])));
        self.nonce += 1;
        let t = txn(&[(fund.0, 0, s)], &[(100_000, to.to_vec())], self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        (format!("{}i0", id.to_hex()), (id, 0, 100_000))
    }
    /// Ops signed and inscribed by their keys to their own addresses, all in one block, in this order: their ids.
    fn json_one_block(&mut self, ops: &[(Value, &Key)]) -> Vec<String> {
        let funds: Vec<Coin> = ops.iter().map(|_| self.coin(200_000, &[0x51])).collect();
        let mut txs = Vec::new();
        for ((v, k), fund) in ops.iter().zip(funds) {
            let body = signed_op(v, k);
            let chunks: Vec<&[u8]> = body.chunks(240).collect();
            let mut s = [push(b"ord"), small(chunks.len()), push(b"application/json")].concat();
            for (i, ch) in chunks.iter().enumerate() {
                s.extend(small(chunks.len() - 1 - i));
                s.extend(push(ch));
            }
            s.extend(push(&[0x30; 71]));
            s.extend(push(&k.redeem()));
            self.nonce += 1;
            txs.push(txn(&[(fund.0, 0, s)], &[(100_000, k.script())], self.nonce));
        }
        let ids = txs.iter().map(|t| format!("{}i0", t.txid.to_hex())).collect();
        self.mine(txs);
        ids
    }
    /// What this arcade keeps of listings file `id`: (its head, its entries), or None.
    fn kept(&self, id: &str) -> Option<(Value, Value)> {
        let c = self.p.chain_no;
        let key = arcade_store::KeyBuf::new().u16(c).bytes(&arcade_ledger::ord::parse_iid(id).unwrap()).done();
        let get = |t: &str| self.db.wstore(c).unwrap().read(|r| r.get(t, &key)).unwrap().map(|b| serde_json::from_slice::<Value>(&b).unwrap());
        Some((get(hd::FILE)?, get(hd::FILE_ITEMS)?["items"].clone()))
    }
    /// Empty blocks up to listings files' height.
    fn to_files_height(&mut self) {
        while self.height() + 1 < hd::REG_FILES_FROM {
            self.mine(vec![]);
        }
    }
    /// Empty blocks up to the height names are held from.
    fn to_names_height(&mut self) {
        while self.height() + 1 < hd::REG_NAMES_FROM {
            self.mine(vec![]);
        }
    }
    /// Inscribed by `k` to its own address.
    fn inscribe(&mut self, ct: &str, body: &[u8], k: &Key) -> (String, Coin) {
        self.inscribe_by(ct, body, Some(k), &k.script())
    }
    /// An op inscribed by `k`, signed by `k` as a game signs it ([`signed_op`]).
    fn json(&mut self, v: Value, k: &Key) -> (String, Coin) {
        self.inscribe("application/json", &signed_op(&v, k), k)
    }
    /// The inscription on `coin` sent whole to `to`.
    fn send(&mut self, coin: Coin, to: &[u8]) -> Coin {
        self.nonce += 1;
        let t = txn(&[(coin.0, coin.1, push(&[0x30; 71]))], &[(coin.2, to.to_vec())], self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        (id, 0, coin.2)
    }
    /// The inscription on `coin` sent whole to `to`, spent by `k` (its scriptSig ends in k's public key).
    fn send_by(&mut self, coin: Coin, to: &[u8], k: &Key) -> Coin {
        self.nonce += 1;
        let t = txn(&[(coin.0, coin.1, [push(&[0x30; 71]), push(&k.pk)].concat())], &[(coin.2, to.to_vec())], self.nonce);
        let id = t.txid;
        self.mine(vec![t]);
        (id, 0, coin.2)
    }
    fn info(&self, id: &str) -> Value {
        hd::item_info(&self.db, self.p, id).unwrap_or(Value::Null)
    }
    fn game(&self, tag: &str) -> Value {
        hd::game(&self.db, self.p, tag).unwrap_or(Value::Null)
    }
    /// `n` pictures inscribed by `k` to itself: (id, coin) each.
    fn pictures(&mut self, k: &Key, n: u8, mark: u8) -> Vec<(String, Coin)> {
        (0..n).map(|i| self.inscribe("image/png", &[b"\x89PNG item ".as_slice(), &[mark, i]].concat(), k)).collect()
    }
}

/// The seller's offer for the item on `coin` (prev tx `prev`, or none): input 1 the item, output 1 the seller's
/// payment, signed SIGHASH_SINGLE|ANYONECANPAY. Input 0 and output 0 are the buyer's to fill. Base64 PSBT.
fn offer(seller: &Key, coin: Coin, prev: Option<&Tx>, pay: u64) -> (String, Vec<u8>) {
    let unsigned = txn(&[(Hash256::ZERO, 0, vec![]), (coin.0, coin.1, vec![])], &[(0, vec![]), (pay, seller.script())], 0);
    let digest = hd::sighash_single_acp(&unsigned, 1, &seller.script(), 0x83).unwrap();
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
    (base64::engine::general_purpose::STANDARD.encode(&b), sig)
}

fn kinds() -> Value {
    json!({
        "character": {"roll": [["billy",25],["dead",25],["briggimus",18],["punk",18],["minidoge",10],["heimdall",4]], "sell_opened": true},
        "supply": {"on": "dogemap"},
    })
}

fn entries(items: &[(String, Coin)], kind: &str, from_n: u64) -> Vec<Value> {
    items.iter().enumerate().map(|(i, (id, _))| json!({"id": id, "kind": kind, "tier": 1, "n": format!("{}", from_n + i as u64)})).collect()
}

/// A buy in the one-coin layout: the buyer's coin, the item (with the offer's signature) and a small coin in; the
/// buyer's change, the seller's payment, the item to the buyer and `extra` outputs out.
fn buy(ch: &mut Chain, buyer: &Key, seller: &Key, item: Coin, sig: &[u8], pay: u64, extra: &[(u64, Vec<u8>)]) -> Tx {
    let fund = ch.coin(pay + 1_000_000_000, &buyer.script());
    let more = ch.coin(50_000_000, &buyer.script());
    ch.nonce += 1;
    let mut outs = vec![(fund.2 - pay, buyer.script()), (pay, seller.script()), (item.2, buyer.script())];
    outs.extend_from_slice(extra);
    let t = txn(&[(fund.0, fund.1, push(&[0x30; 71])), (item.0, item.1, [push(sig), push(&seller.pk)].concat()), (more.0, more.1, push(&[0x30; 71]))], &outs, ch.nonce);
    ch.mine(vec![t.clone()]);
    t
}

#[test]
fn a_game_deploys_tests_goes_live_and_trades() {
    let creator = Key::new(1);
    let (player, seller, buyer, stranger) = (Key::new(2), Key::new(3), Key::new(4), Key::new(5));
    let mut ch = Chain::new();
    let p = ch.p;
    let (c_addr, pl_addr, s_addr, b_addr) = (creator.addr(p), player.addr(p), seller.addr(p), buyer.addr(p));

    ch.inscribe("text/plain;charset=utf-8", b"1.dogemap", &player);
    ch.inscribe("text/plain;charset=utf-8", b"2.dogemap", &buyer);
    let items = ch.pictures(&creator, 12, 0);
    // Sent to the creator by someone else, or inscribed by the creator to someone else: never items.
    let (gift, _) = ch.inscribe_by("image/png", b"\x89PNG a gift", Some(&stranger), &creator.script());
    let (theirs, _) = ch.inscribe_by("image/png", b"\x89PNG sent away", Some(&creator), &player.script());

    // ---- deploys that don't count
    let deploy = |list: Vec<Value>, test: bool| {
        json!({"p": "hdplay", "op": "deploy", "tag": "demogame", "v": 1, "name": "DemoGame", "fee_bps": 100, "fee_min": "0.01",
               "saves": {"on": "dogemap", "from": 0, "max": 102400}, "test": test, "series": {"kinds": kinds(), "items": list}})
    };
    let mut nine = entries(&items[..9], "supply", 1);
    nine.push(json!({"id": gift, "kind": "supply"}));
    nine.push(json!({"id": theirs, "kind": "supply"}));
    ch.json(deploy(nine, true), &creator);
    assert!(ch.game("demogame").is_null(), "nine items of its own: ignored, the tag stays free");
    ch.json(deploy(entries(&items[..10], "supply", 1), true), &stranger);
    assert!(ch.game("demogame").is_null(), "someone else's items: ignored");
    let mut bad = deploy(entries(&items[..10], "supply", 1), true);
    bad["v"] = json!(2);
    ch.json(bad, &creator);
    assert!(ch.game("demogame").is_null(), "an unknown version: ignored");
    for name in [Value::Null, json!(""), json!("   "), json!("x".repeat(65)), json!(7)] {
        let mut bad = deploy(entries(&items[..10], "supply", 1), true);
        bad["name"] = name.clone();
        ch.json(bad, &creator);
        assert!(ch.game("demogame").is_null(), "no name ({name}): ignored");
    }

    // ---- the test deploy: ten supply crates
    let (deploy_id, _) = ch.json(deploy(entries(&items[..10], "supply", 1), true), &creator);
    let g = ch.game("demogame");
    assert_eq!((g["id"].as_str(), g["owner"].as_str(), g["test"].as_bool(), g["live"].as_bool()), (Some(deploy_id.as_str()), Some(c_addr.as_str()), Some(true), Some(true)), "{g}");
    assert_eq!((g["fee_bps"].as_u64(), g["fee_min"].as_u64(), g["pay_to"].as_str(), g["saves"]["max"].as_u64()), (Some(100), Some(1_000_000), Some(c_addr.as_str()), Some(102_400)));
    assert!(g["lapses_at"].is_u64());
    assert_eq!(hd::games(&ch.db, p).len(), 1);
    // A later deploy of the tag counts for nothing.
    let others = ch.pictures(&stranger, 10, 1);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "demogame", "v": 1, "name": "Not DemoGame", "series": {"items": entries(&others, "supply", 1)}}), &stranger);
    assert_eq!(ch.game("demogame")["owner"], c_addr.as_str());
    let t0 = ch.info(&items[0].0);
    assert_eq!((t0["test"].as_bool(), t0["counts"].as_bool(), t0["holder"].as_str(), t0["kind"].as_str()), (Some(true), Some(true), Some(c_addr.as_str()), Some("supply")), "{t0}");
    assert!(ch.info(&gift).is_null() && ch.info(&items[10].0).is_null());

    // ---- a test crate opened into a map
    let t_coin = ch.send(items[0].1, &player.script());
    assert_eq!(hd::items_of(&ch.db, p, &pl_addr, Some("demogame")).len(), 1);
    let open = |id: &str, map: Option<&str>| json!({"p": "hdplay", "op": "open", "tag": "demogame", "item": id, "map": map});
    // Inscribed by someone else to the player's address: not the player's opening.
    ch.inscribe_by("application/json", &signed_op(&open(&items[0].0, Some("1.dogemap")), &stranger), Some(&stranger), &player.script());
    // No key in its lock: no signer.
    ch.inscribe_by("application/json", &signed_op(&open(&items[0].0, Some("1.dogemap")), &player), None, &player.script());
    // A supply crate needs a claimed map.
    ch.json(open(&items[0].0, Some("77.dogemap")), &player);
    ch.json(open(&items[0].0, None), &player);
    assert_eq!(ch.info(&items[0].0)["opened"], false);
    let (receipt, _) = ch.json(open(&items[0].0, Some("1.dogemap")), &player);
    let t0 = ch.info(&items[0].0);
    assert_eq!((t0["opened"].as_bool(), t0["open"]["receipt"].as_str(), t0["open"]["mapOk"].as_bool()), (Some(true), Some(receipt.as_str()), Some(true)), "{t0}");
    assert_eq!(t0["open"]["seed"].as_str().map(|s| s.len()), Some(64));
    assert!(t0["roll"].is_null(), "a supply crate has no roll table");
    assert!(ch.game("demogame")["built"].is_null(), "test actions don't build");
    let _ = t_coin;

    // ---- while only test series are in, fees may go up as well as down
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "fee_bps": 200, "fee_min": "0.5"}), &creator);
    let g = ch.game("demogame");
    assert_eq!((g["fee_bps"].as_u64(), g["fee_min"].as_u64()), (Some(200), Some(50_000_000)), "raised before going live");
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "fee_bps": 9000}), &creator);
    assert_eq!(ch.game("demogame")["fee_bps"], 200, "never above 5000");
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "fee_bps": 100, "fee_min": "0.01"}), &creator);
    let g = ch.game("demogame");
    assert_eq!((g["fee_bps"].as_u64(), g["fee_min"].as_u64()), (Some(100), Some(1_000_000)));

    // ---- going live: the real series 1 (two unmoved test crates again, and two new character crates)
    let new = ch.pictures(&creator, 2, 2);
    let mut real = entries(&items[1..3], "supply", 1);
    real.extend(entries(&new, "character", 3));
    // The opened test crate (it left the creator) can't come along.
    real.push(json!({"id": items[0].0, "kind": "supply"}));
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "demogame", "n": 1, "kinds": kinds(), "items": real}), &creator);
    let g = ch.game("demogame");
    assert_eq!(g["test"], false, "{g}");
    assert!(g["series"].as_array().unwrap().iter().any(|s| s["test"] == true && s["replaced"] == true));
    assert_eq!((ch.info(&items[0].0)["counts"].as_bool(), ch.info(&items[3].0)["counts"].as_bool()), (Some(false), Some(false)), "test crates stop counting");
    let r1 = ch.info(&items[1].0);
    assert_eq!((r1["counts"].as_bool(), r1["test"].as_bool()), (Some(true), Some(false)), "{r1}");
    // A test series 1 after the real one counts for nothing; a second real series 1 neither.
    let late = ch.pictures(&creator, 1, 3);
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "demogame", "n": 1, "test": true, "items": entries(&late, "supply", 9)}), &creator);
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "demogame", "n": 1, "items": entries(&late, "supply", 9)}), &creator);
    assert!(ch.info(&late[0].0).is_null());
    // Not the owner: no series.
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "demogame", "n": 2, "items": entries(&others, "supply", 1)}), &stranger);
    assert!(ch.info(&others[0].0).is_null());

    // ---- update: with a real series in, fees only go down; pay_to moves
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "fee_bps": 500, "fee_min": "1"}), &creator);
    let g = ch.game("demogame");
    assert_eq!((g["fee_bps"].as_u64(), g["fee_min"].as_u64()), (Some(100), Some(1_000_000)), "a higher fee is ignored once live");
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "fee_bps": 100, "pay_to": s_addr}), &stranger);
    assert_eq!(ch.game("demogame")["pay_to"], c_addr.as_str(), "not the owner");
    let treasury = Key::new(9);
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "pay_to": treasury.addr(p)}), &creator);
    assert_eq!(ch.game("demogame")["pay_to"], treasury.addr(p).as_str());
    // (deploy, the raise to 2%, back to 1%, the new pay_to)
    assert_eq!(ch.game("demogame")["history"].as_array().map(|h| h.len()), Some(4));
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "name": ""}), &creator);
    assert_eq!(ch.game("demogame")["name"], "DemoGame", "a name can't be emptied");

    // ---- a listing and a sale without its fee, then the fee paid
    let a_coin = ch.send(items[1].1, &seller.script());
    let b_coin = ch.send(new[0].1, &seller.script());
    let a_prev = Tx::parse_with(&ch.db.tx_raw(p, &a_coin.0).unwrap().unwrap().0, &p.format).unwrap();
    let (price, fee) = (2_500_000_000u64, 25_000_000u64);
    let (psbt, sig) = offer(&seller, a_coin, Some(&a_prev), price - fee);
    let list = |id: &str, price: u64, fee: u64, psbt: &str| json!({"p": "hdplay", "op": "list", "tag": "demogame", "item": id, "price": price, "fee": fee, "psbt": psbt});
    ch.json(list(&items[1].0, price, fee - 1, &psbt), &seller);
    let (forged, _) = offer(&stranger, a_coin, Some(&a_prev), price - fee);
    ch.json(list(&items[1].0, price, fee, &forged), &seller);
    ch.json(list(&items[1].0, price, fee, &psbt), &stranger);
    assert!(ch.info(&items[1].0)["listing"].is_null());
    let a = ch.info(&items[1].0);
    assert_eq!((a["status"].as_str(), a["canOpen"].as_bool(), a["canList"].as_bool()), (Some("sealed"), Some(true), Some(true)), "{a}");
    let (listing, _) = ch.json(list(&items[1].0, price, fee, &psbt), &seller);
    let a = ch.info(&items[1].0);
    assert_eq!((a["listing"]["listingId"].as_str(), a["listing"]["to"].as_str()), (Some(listing.as_str()), Some(treasury.addr(p).as_str())), "{a}");
    assert_eq!(hd::listings(&ch.db, p, "demogame", &json!({"kind": "supply"}))["total"], 1);
    assert_eq!(hd::listings(&ch.db, p, "other", &json!({}))["total"], 0);
    assert_eq!((a["status"].as_str(), a["canOpen"].as_bool(), a["canList"].as_bool()), (Some("for_sale"), Some(false), Some(true)), "{a}");
    let bought = buy(&mut ch, &buyer, &seller, a_coin, &sig, price - fee, &[]);
    let a = ch.info(&items[1].0);
    assert_eq!((a["holder"].as_str(), a["feeUnpaid"].as_bool(), a["feeOwed"].as_u64()), (Some(b_addr.as_str()), Some(true), Some(fee)), "{a}");
    assert!(a["listing"].is_null());
    assert_eq!(ch.game("demogame")["built"].as_u64().is_some(), true, "a real sale builds the game");
    assert_eq!((a["status"].as_str(), a["canOpen"].as_bool(), a["canList"].as_bool()), (Some("owes_fee"), Some(false), Some(false)), "{a}");
    let owing = hd::unpaid(&ch.db, p, "demogame", 0, 20);
    assert_eq!((owing["total"].as_u64(), owing["items"][0]["id"].as_str()), (Some(1), Some(items[1].0.as_str())), "{owing}");
    assert_eq!(hd::unpaid(&ch.db, p, "other", 0, 20)["total"], 0);
    let unpaid_sales = hd::sales(&ch.db, p, Some("demogame"), None, None, Some(false));
    assert_eq!((unpaid_sales.len(), unpaid_sales[0]["item"].as_str()), (1, Some(items[1].0.as_str())));
    // Owing its fee, it doesn't open; paid to the listing's pay_to, it does.
    ch.json(open(&items[1].0, Some("2.dogemap")), &buyer);
    assert_eq!(ch.info(&items[1].0)["opened"], false);
    let fees = ch.coin(50_000_000, &buyer.script());
    ch.nonce += 1;
    let a_now: Coin = (bought.txid, 2, a_coin.2);
    let settle = txn(&[(a_now.0, a_now.1, push(&[0x30; 71])), (fees.0, fees.1, push(&[0x30; 71]))],
                     &[(a_now.2, buyer.script()), (fee, treasury.script()), (20_000_000, buyer.script())], ch.nonce);
    ch.mine(vec![settle]);
    assert_eq!(ch.info(&items[1].0)["feeUnpaid"], false);
    assert_eq!(ch.info(&items[1].0)["status"], "sealed", "paid off");
    assert_eq!(hd::unpaid(&ch.db, p, "demogame", 0, 20)["total"], 0);
    // The same signed op again counts for nothing (a signed op is read once); with a nonce of its own it is a new op.
    ch.json(open(&items[1].0, Some("2.dogemap")), &buyer);
    assert_eq!(ch.info(&items[1].0)["opened"], false, "read once");
    let mut again = open(&items[1].0, Some("2.dogemap"));
    again["nonce"] = json!(2);
    ch.json(again, &buyer);
    assert_eq!(ch.info(&items[1].0)["opened"], true);
    let a = ch.info(&items[1].0);
    assert_eq!((a["status"].as_str(), a["canOpen"].as_bool(), a["canList"].as_bool()), (Some("opened"), Some(false), Some(false)), "{a}");
    assert_eq!(hd::sales(&ch.db, p, Some("demogame"), None, Some(&s_addr), None).len(), 1);

    // ---- a character crate sold with its fee, opened, rolled, and listed again after
    let b_prev = Tx::parse_with(&ch.db.tx_raw(p, &b_coin.0).unwrap().unwrap().0, &p.format).unwrap();
    let (price2, fee2) = (50_000_000u64, 1_000_000u64);
    let (psbt2, sig2) = offer(&seller, b_coin, Some(&b_prev), price2 - fee2);
    ch.json(list(&new[0].0, price2, fee2, &psbt2), &seller);
    let bought2 = buy(&mut ch, &buyer, &seller, b_coin, &sig2, price2 - fee2, &[(fee2, treasury.script())]);
    assert_eq!(ch.info(&new[0].0)["feeUnpaid"], false);
    let paid_sales = hd::sales(&ch.db, p, Some("demogame"), None, None, Some(true));
    assert!(paid_sales.iter().any(|x| x["item"] == new[0].0.as_str()) && paid_sales.iter().all(|x| x["paid"] == true));
    ch.json(open(&new[0].0, None), &buyer);
    let b = ch.info(&new[0].0);
    let who = b["roll"].as_str().unwrap_or("").to_string();
    let seed = hd::seed(&new[0].0, b["open"]["receipt"].as_str().unwrap(), b["open"]["hash"].as_str().unwrap());
    assert_eq!(b["open"]["seed"], seed.as_str());
    let table: Vec<(String, u64)> = kinds()["character"]["roll"].as_array().unwrap().iter().map(|e| (e[0].as_str().unwrap().to_string(), e[1].as_u64().unwrap())).collect();
    assert_eq!(Some(who.clone()), hd::draw(&seed, 0, &table), "{b}");
    assert_eq!(hd::opened_by(&ch.db, p, &b_addr, None).len(), 2);
    let b_now: Coin = (bought2.txid, 2, b_coin.2);
    let b_prev2 = Tx::parse_with(&ch.db.tx_raw(p, &b_now.0).unwrap().unwrap().0, &p.format).unwrap();
    let (psbt3, _) = offer(&buyer, b_now, Some(&b_prev2), price2 - fee2);
    ch.json(list(&new[0].0, price2, fee2, &psbt3), &buyer);
    assert!(ch.info(&new[0].0)["listing"].is_object(), "an opened character can be sold");
    assert_eq!(hd::listings(&ch.db, p, "demogame", &json!({"roll": who}))["total"], 1);

    // ---- a reorg takes the listing back
    ch.undo();
    assert!(ch.info(&new[0].0)["listing"].is_null());
    let _ = (deploy_id, c_addr);
}

#[test]
fn the_mint_minters_owner_and_close() {
    let creator = Key::new(1);
    let (buyer, minter, heir, stranger) = (Key::new(6), Key::new(7), Key::new(8), Key::new(5));
    let mut ch = Chain::new();
    let p = ch.p;
    let none = |_: &arcade_chain::OutPoint| false;
    let items = ch.pictures(&creator, 10, 0);
    let p1 = 500_000_000u64;
    let (o0, sig0) = offer(&creator, items[0].1, None, p1);
    let (bad, _) = offer(&stranger, items[1].1, None, p1);
    let (cheap, _) = offer(&creator, items[2].1, None, p1 - 1);
    let mut list = entries(&items, "crate", 1);
    list[0]["price"] = json!(p1);
    list[0]["psbt"] = json!(o0);
    list[1]["price"] = json!(p1);
    list[1]["psbt"] = json!(bad);
    list[2]["price"] = json!(p1);
    list[2]["psbt"] = json!(cheap);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "packs", "v": 1, "name": "Packs", "series": {"items": list}}), &creator);
    let st = hd::mint_state(&ch.db, p, "packs", &none);
    assert_eq!((st["open"].as_bool(), st["tiers"][0]["left"].as_u64()), (Some(true), Some(1)), "forged and cheap offers don't count: {st}");
    assert_eq!(ch.game("packs")["fee_bps"], 0, "no fee by default");
    // In the mempool already: not handed out.
    let busy = |op: &arcade_chain::OutPoint| op.txid == items[0].1 .0;
    assert!(hd::mint_pick(&ch.db, p, "packs", "crate", 1, 3, &busy).is_none());
    let pick = hd::mint_pick(&ch.db, p, "packs", "crate", 1, 3, &none).unwrap();
    assert_eq!(pick["psbt"], o0.as_str());
    // An offer by its own op.
    let (o3, _) = offer(&creator, items[3].1, None, p1 * 2);
    ch.json(json!({"p": "hdplay", "op": "offer", "tag": "packs", "item": items[3].0, "price": p1 * 2, "psbt": o3}), &creator);
    assert_eq!(ch.info(&items[3].0)["mint"]["price"], p1 * 2);
    ch.json(json!({"p": "hdplay", "op": "offer", "tag": "packs", "item": items[3].0}), &creator);
    assert!(ch.info(&items[3].0)["mint"].is_null(), "an offer without a psbt takes it down");

    // ---- minted: a sale with no fee; the game is built
    buy(&mut ch, &buyer, &creator, items[0].1, &sig0, p1, &[]);
    let m = ch.info(&items[0].0);
    assert_eq!((m["holder"].as_str(), m["minted"].as_bool(), m["feeUnpaid"].as_bool()), (Some(buyer.addr(p).as_str()), Some(true), Some(false)), "{m}");
    let sold = hd::sales(&ch.db, p, None, Some(&items[0].0), None, None);
    assert_eq!((sold.len(), sold[0]["mint"].as_bool(), sold[0]["tag"].as_str()), (1, Some(true), Some("packs")));
    assert!(ch.game("packs")["built"].is_u64());
    assert!(hd::mint_pick(&ch.db, p, "packs", "crate", 1, 3, &none).is_none(), "SOLD_OUT");

    // ---- a minter adds series 2 with its own items and offers
    ch.json(json!({"p": "hdplay", "op": "minters", "tag": "packs", "add": [minter.addr(p)]}), &creator);
    assert_eq!(ch.game("packs")["minters"][0], minter.addr(p).as_str());
    let mine = ch.pictures(&minter, 2, 1);
    let (om, _) = offer(&minter, mine[0].1, None, p1);
    let mut l2 = entries(&mine, "crate", 11);
    l2[0]["price"] = json!(p1);
    l2[0]["psbt"] = json!(om);
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "packs", "n": 2, "items": l2}), &minter);
    assert_eq!(ch.info(&mine[0].0)["series"], 2);
    assert_eq!(ch.info(&mine[0].0)["mint"]["to"], minter.addr(p).as_str());
    // A minter can't open.
    ch.json(json!({"p": "hdplay", "op": "open", "tag": "packs", "item": mine[1].0}), &minter);
    assert_eq!(ch.info(&mine[1].0)["opened"], false);

    // ---- handed over: only the heir changes things now
    ch.json(json!({"p": "hdplay", "op": "owner", "tag": "packs", "to": heir.addr(p)}), &creator);
    assert_eq!(ch.game("packs")["owner"], heir.addr(p).as_str());
    ch.json(json!({"p": "hdplay", "op": "close", "tag": "packs"}), &creator);
    assert!(ch.game("packs")["closed"].is_null(), "the old owner can't close it");
    ch.json(json!({"p": "hdplay", "op": "close", "tag": "packs"}), &heir);
    assert!(ch.game("packs")["closed"].is_u64());
    // Closed: no offers, no series; players keep and open what they have.
    assert!(ch.info(&mine[0].0)["mint"].is_null());
    assert_eq!(hd::mint_state(&ch.db, p, "packs", &none)["open"], false);
    let more = ch.pictures(&minter, 1, 2);
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "packs", "n": 3, "items": entries(&more, "crate", 20)}), &minter);
    assert!(ch.info(&more[0].0).is_null());
    ch.json(json!({"p": "hdplay", "op": "open", "tag": "packs", "item": items[0].0}), &buyer);
    assert_eq!(ch.info(&items[0].0)["opened"], true);
}

#[test]
fn an_unbuilt_game_lapses_and_its_tag_is_free_again() {
    let (squatter, maker) = (Key::new(1), Key::new(2));
    let mut ch = Chain::new();
    let p = ch.p;
    let junk = ch.pictures(&squatter, 10, 0);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "pokedoge", "v": 1, "name": "PokeDoge", "test": true, "series": {"items": entries(&junk, "card", 1)}}), &squatter);
    let g = ch.game("pokedoge");
    let lapses = g["lapses_at"].as_u64().unwrap();
    assert_eq!(lapses, g["height"].as_u64().unwrap() + hd::REG_HOLD as u64);
    let real = ch.pictures(&maker, 10, 1);
    // (An inscription here takes two blocks: its coin, then itself.)
    while (ch.height() as u64) + 2 < lapses - 1 {
        ch.mine(vec![]);
    }
    // In the last block of the hold: still held.
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "pokedoge", "v": 1, "name": "PokeDoge", "series": {"items": entries(&real, "card", 1)}}), &maker);
    assert_eq!(ch.height() as u64, lapses - 1);
    assert_eq!(ch.game("pokedoge")["owner"], squatter.addr(p).as_str());
    assert_eq!(ch.game("pokedoge")["live"], true);
    ch.mine(vec![]);
    assert!(ch.game("pokedoge")["lapsed"] == true, "lapsed by now: {}", ch.game("pokedoge"));
    assert_eq!(ch.info(&junk[0].0)["counts"], false);
    // (Its own nonce: the same deploy signed again is the op already read.)
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "pokedoge", "v": 1, "name": "PokeDoge", "nonce": 2, "series": {"items": entries(&real, "card", 1)}}), &maker);
    let g = ch.game("pokedoge");
    assert_eq!((g["owner"].as_str(), g["live"].as_bool()), (Some(maker.addr(p).as_str()), Some(true)), "{g}");
    assert_eq!(ch.info(&real[0].0)["counts"], true);
    assert_eq!(ch.info(&junk[0].0)["counts"], false, "the lapsed game's items stay dead");
}

#[test]
fn a_live_game_holds_its_name_from_its_height() {
    let (a, b, c, d, e) = (Key::new(31), Key::new(32), Key::new(33), Key::new(34), Key::new(35));
    let mut ch = Chain::new();
    let deploy = |tag: &str, name: &str, nonce: u64, items: &[(String, Coin)]| {
        json!({"p": "hdplay", "op": "deploy", "tag": tag, "v": 1, "name": name, "nonce": nonce, "test": true, "series": {"items": entries(items, "card", 1)}})
    };
    // Before the height, names aren't held: two games may share one.
    let ia = ch.pictures(&a, 10, 0);
    ch.json(deploy("cards-a", "Shiba Cards", 1, &ia), &a);
    let ib = ch.pictures(&b, 10, 1);
    ch.json(deploy("cards-b", "shiba  cards", 1, &ib), &b);
    assert!(ch.height() < hd::REG_NAMES_FROM, "{}", ch.height());
    assert_eq!((ch.game("cards-a")["live"].as_bool(), ch.game("cards-b")["live"].as_bool()), (Some(true), Some(true)));
    ch.to_names_height();
    // From it, a deploy whose name a live game holds counts for nothing (capitals and spaces ignored), and its tag stays free.
    let ic = ch.pictures(&c, 10, 2);
    ch.json(deploy("cards-c", "  SHIBA   Cards ", 1, &ic), &c);
    assert!(ch.game("cards-c").is_null(), "{}", ch.game("cards-c"));
    let id = ch.pictures(&d, 10, 3);
    ch.json(deploy("cards-d", "Doge Cards", 1, &id), &d);
    assert_eq!(ch.game("cards-d")["name"], "Doge Cards");
    // A name can't change any more, not even to a free one or its own written another way; the rest of the update counts.
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "cards-d", "name": "Free Cards", "fee_bps": 300}), &d);
    let g = ch.game("cards-d");
    assert_eq!((g["name"].as_str(), g["fee_bps"].as_u64()), (Some("Doge Cards"), Some(300)), "{g}");
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "cards-d", "name": "DOGE cards"}), &d);
    let from = ch.height() + 5;
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "cards-d", "from": from, "name": "Later Cards"}), &d);
    let g = ch.game("cards-d");
    assert_eq!((g["name"].as_str(), g["history"].as_array().map(|h| h.len())), (Some("Doge Cards"), Some(2)), "nothing changed: {g}");
    // The tag that wasn't taken can be deployed under a free name.
    ch.json(deploy("cards-c", "Corgi Cards", 2, &ic), &c);
    assert_eq!(ch.game("cards-c")["live"], true);
    // Once the games holding a name lapse, it is free again.
    let lapses = ch.game("cards-b")["lapses_at"].as_u64().unwrap();
    while (ch.height() as u64) < lapses {
        ch.mine(vec![]);
    }
    assert_eq!((ch.game("cards-a")["lapsed"].as_bool(), ch.game("cards-b")["lapsed"].as_bool()), (Some(true), Some(true)));
    let ie = ch.pictures(&e, 10, 4);
    ch.json(deploy("cards-e", "Shiba Cards", 1, &ie), &e);
    assert_eq!(ch.game("cards-e")["live"], true, "{}", ch.game("cards-e"));
    // And the lapsed game's tag too.
    ch.json(deploy("cards-a", "Akita Cards", 2, &ia), &a);
    assert_eq!(ch.game("cards-a")["live"], true, "{}", ch.game("cards-a"));
}

/// The rule starts with the height's own block: a rename and a second game of one name count in the block before it, and
/// not in it.
#[test]
fn the_names_height_is_the_first_block_that_holds_them() {
    let (a, b) = (Key::new(51), Key::new(52));
    for born in [hd::REG_NAMES_FROM - 1, hd::REG_NAMES_FROM] {
        let before = born < hd::REG_NAMES_FROM;
        let deploy = |tag: &str, items: &[(String, Coin)]| {
            json!({"p": "hdplay", "op": "deploy", "tag": tag, "v": 1, "name": "Same Name", "test": true, "series": {"items": entries(items, "card", 1)}})
        };
        // (An op is inscribed in the second block after: its coin comes first.)
        let to = |ch: &mut Chain| {
            while ch.height() + 2 < born {
                ch.mine(vec![]);
            }
        };
        let mut ch = Chain::new();
        let (ia, ib) = (ch.pictures(&a, 10, 0), ch.pictures(&b, 10, 1));
        ch.json(deploy("one", &ia), &a);
        to(&mut ch);
        ch.json(deploy("two", &ib), &b);
        assert_eq!((ch.height(), ch.game("two").is_null()), (born, !before));
        let mut ch = Chain::new();
        let ia = ch.pictures(&a, 10, 0);
        ch.json(deploy("one", &ia), &a);
        to(&mut ch);
        ch.json(json!({"p": "hdplay", "op": "update", "tag": "one", "name": "New Name", "fee_bps": 300}), &a);
        let g = ch.game("one");
        assert_eq!((ch.height(), g["name"].as_str(), g["fee_bps"].as_u64()), (born, Some(if before { "New Name" } else { "Same Name" }), Some(300)), "{g}");
    }
}

/// Name changes from before the height stay: one made then is the game's name, and those set for later blocks take effect.
/// Every one still to come is held, and the name before is let go when the next takes effect.
#[test]
fn names_set_before_the_height_stay_and_are_held() {
    let (a, b) = (Key::new(41), Key::new(42));
    let mut ch = Chain::new();
    let deploy = |tag: &str, name: &str, nonce: u64, items: &[(String, Coin)]| {
        json!({"p": "hdplay", "op": "deploy", "tag": tag, "v": 1, "name": name, "nonce": nonce, "test": true, "series": {"items": entries(items, "card", 1)}})
    };
    let ia = ch.pictures(&a, 10, 0);
    ch.json(deploy("one", "First Name", 1, &ia), &a);
    let set = |ch: &mut Chain, name: &str, from: u32| {
        ch.json(json!({"p": "hdplay", "op": "update", "tag": "one", "from": from, "name": name}), &a);
    };
    let (mid, late) = (hd::REG_NAMES_FROM + 60, hd::REG_NAMES_FROM + 90);
    set(&mut ch, "Old Name", 0);
    set(&mut ch, "Mid Name", mid);
    // (Two from one block: the last is the one that applies.)
    set(&mut ch, "Never Name", late);
    set(&mut ch, "\u{c9}t\u{e9} CAF\u{c9}", late);
    assert!(ch.height() < hd::REG_NAMES_FROM, "{}", ch.height());
    assert_eq!(ch.game("one")["name"], "Old Name");
    let ib = ch.pictures(&b, 10, 1);
    ch.to_names_height();
    // Set from the height on: skipped, and it takes nothing's place.
    set(&mut ch, "Too Late", late);
    // Whether a deploy may take the name now. (Asked in blocks that are undone after, so nothing holds it.)
    let mut n = 0;
    let mut free = |ch: &mut Chain, name: &str| {
        n += 1;
        let at = ch.height();
        ch.json(deploy("two", name, n, &ib), &b);
        let got = !ch.game("two").is_null();
        while ch.height() > at {
            ch.undo();
        }
        assert!(ch.game("two").is_null());
        got
    };
    let mut look = |ch: &mut Chain| ["first name", "old name", "mid name", "never name", "too late", "\u{c9}t\u{e9}  caf\u{c9}", "\u{e9}t\u{e9} caf\u{e9}"].map(|n| free(ch, n));
    // (Capitals of the letters A to Z only: the last one is another name.)
    assert_eq!(look(&mut ch), [true, false, false, true, true, false, true], "in force, and both to come");
    while ch.height() < mid {
        ch.mine(vec![]);
    }
    assert_eq!(ch.game("one")["name"], "Mid Name");
    assert_eq!(look(&mut ch), [true, true, false, true, true, false, true], "the first is let go, the one in force is held");
    while ch.height() < late {
        ch.mine(vec![]);
    }
    assert_eq!(ch.game("one")["name"], "\u{c9}t\u{e9} CAF\u{c9}");
    assert_eq!(look(&mut ch), [true, true, true, true, true, false, true]);
}

/// An arcade that read the block names are held from on an older version isn't whole from there on.
#[test]
fn an_arcade_that_missed_the_names_height_is_not_whole() {
    let mut ch = Chain::new();
    let p = ch.p;
    assert!(hd::fill(&ch.db, p, 1).unwrap());
    let whole = |ch: &Chain| (hd::started(&ch.db, p), hd::filled(&ch.db, p));
    ch.to_names_height();
    assert_eq!((ch.height(), whole(&ch), state(&ch, b"names")), (hd::REG_NAMES_FROM - 1, (true, true), None));
    ch.mine(vec![]);
    let mark = Some(hd::REG_NAMES_FROM.to_be_bytes().to_vec());
    assert_eq!((ch.height(), whole(&ch), state(&ch, b"names")), (hd::REG_NAMES_FROM, (true, true), mark.clone()));
    let record = ch.db.journal(p.chain_no, arcade_chaindb::journal::HDPLAY, hd::REG_NAMES_FROM).unwrap();
    assert_eq!(record, Some(arcade_chaindb::journal::EMPTY.to_vec()), "the mark is in no record");
    // Undone and read again: marked again.
    ch.undo();
    assert_eq!(whole(&ch), (true, true));
    ch.mine(vec![]);
    assert_eq!((whole(&ch), state(&ch, b"names")), ((true, true), mark));
    // Read by an older version: no mark, though it has the one for listings files.
    set_state(&ch, b"names", None);
    assert!(state(&ch, b"files").is_some());
    assert_eq!(whole(&ch), (false, false));
    ch.mine(vec![]);
    assert_eq!(whole(&ch), (false, false));
}

#[test]
fn every_op_is_signed_by_its_signer_and_read_once() {
    let (maker, other) = (Key::new(1), Key::new(2));
    let mut ch = Chain::new();
    let p = ch.p;
    let items = ch.pictures(&maker, 10, 0);
    let deploy = json!({"p": "hdplay", "op": "deploy", "tag": "signed", "v": 1, "name": "Signed", "test": true, "series": {"items": entries(&items, "card", 1)}});
    let text = deploy.to_string();
    let with_sig = |s: &str, sig: &str| format!("{},\"sig\":\"{}\"}}", &s[..s.len() - 1], sig).into_bytes();
    // No sig; signed by another key; the text changed after signing; sig not the last member; not base64: none count.
    ch.inscribe("application/json", text.as_bytes(), &maker);
    ch.inscribe("application/json", &with_sig(&text, &sign_text(&text, &other)), &maker);
    let changed = text.replace("\"Signed\"", "\"Swapped\"");
    ch.inscribe("application/json", &with_sig(&changed, &sign_text(&text, &maker)), &maker);
    let mut late = deploy.clone();
    late["sig"] = json!(sign_text(&text, &maker));
    late["x"] = json!(1);
    ch.inscribe("application/json", late.to_string().as_bytes(), &maker);
    ch.inscribe("application/json", &with_sig(&text, "not base64!"), &maker);
    assert!(ch.game("signed").is_null(), "{}", ch.game("signed"));
    // Signed as a game signs it: counts.
    let (id, _) = ch.json(deploy.clone(), &maker);
    let g = ch.game("signed");
    assert_eq!((g["id"].as_str(), g["owner"].as_str()), (Some(id.as_str()), Some(maker.addr(p).as_str())), "{g}");
    // The same signed update inscribed twice is read once.
    let rename = json!({"p": "hdplay", "op": "update", "tag": "signed", "name": "Renamed"});
    ch.json(rename.clone(), &maker);
    ch.json(rename, &maker);
    assert_eq!(ch.game("signed")["history"].as_array().map(|h| h.len()), Some(2));
    // Nor does it count again with its signature written the other valid way (n - s, the other recovery bit).
    let first = json!({"p": "hdplay", "op": "update", "tag": "signed", "name": "First"}).to_string();
    let sig = sign_text(&first, &maker);
    ch.inscribe("application/json", &with_sig(&first, &sig), &maker);
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "signed", "name": "Second"}), &maker);
    let again = other_form(&sig);
    assert!(again != sig && hd::signed(&with_sig(&first, &again), &maker.addr(p)).is_some(), "the same signer signed it");
    ch.inscribe("application/json", &with_sig(&first, &again), &maker);
    let g = ch.game("signed");
    assert_eq!((g["name"].as_str(), g["history"].as_array().map(|h| h.len())), (Some("Second"), Some(4)), "{g}");
    // The history keeps the one in effect and what follows it: at most HIST_MOST.
    for i in 0..(hd::HIST_MOST + 6) {
        ch.json(json!({"p": "hdplay", "op": "update", "tag": "signed", "fee_bps": 200 + i}), &maker);
    }
    let g = ch.game("signed");
    assert_eq!(g["history"].as_array().map(|h| h.len()), Some(hd::HIST_MOST), "{g}");
    assert_eq!(g["fee_bps"], json!(200 + hd::HIST_MOST + 5));
}

#[test]
fn saves_and_what_came_before_the_index() {
    let (creator, player, stranger) = (Key::new(1), Key::new(2), Key::new(5));
    let mut ch = Chain::new();
    let p = ch.p;
    let c = p.chain_no;
    let (_, map) = ch.inscribe("text/plain;charset=utf-8", b"3.dogemap", &player);
    let items = ch.pictures(&creator, 10, 0);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "demogame", "v": 1, "name": "DemoGame", "saves": {"on": "dogemap", "max": 2000},
                   "series": {"items": entries(&items, "supply", 1)}}), &creator);
    let save = |rev: u64, d: &str| json!({"p": "hdplay", "op": "save", "tag": "demogame", "map": "3.dogemap", "rev": rev, "v": 1, "d": d});
    ch.json(save(1, "a"), &player);
    let (s2, _) = ch.json(save(2, "b"), &player);
    ch.json(save(9, "x"), &stranger);
    ch.json(save(8, &"z".repeat(2500)), &player);
    ch.json(json!({"p": "hdplay", "op": "save", "tag": "nogame", "map": "3.dogemap", "rev": 5}), &player);
    let s = hd::saves(&ch.db, p, "demogame", None, 0, 50);
    assert_eq!((s["total"].as_u64(), s["items"][0]["save_id"].as_str(), s["items"][0]["rev"].as_u64()), (Some(1), Some(s2.as_str()), Some(2)), "too big, or someone else's: {s}");
    assert_eq!(hd::saves(&ch.db, p, "nogame", None, 0, 50)["total"], 0);
    // The save max raised by update.
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "demogame", "saves": {"max": 4000}}), &creator);
    let mut big = save(8, &"z".repeat(2500));
    big["nonce"] = json!(2);
    let (s8, _) = ch.json(big, &player);
    assert_eq!(hd::saves(&ch.db, p, "demogame", Some(3), 0, 50)["items"][0]["save_id"], s8.as_str());
    // The map sold: its new holder starts afresh.
    ch.send(map, &stranger.script());
    assert_eq!(hd::saves(&ch.db, p, "demogame", Some(3), 0, 50)["total"], 0);

    // ---- as an arcade from before this index: nothing kept, then filled in
    let before = (ch.game("demogame"), ch.info(&items[4].0));
    let pre = arcade_store::KeyBuf::new().u16(c).done();
    ch.db.wstore(c).unwrap().write(|w| {
        for t in hd::TABLES {
            for (k, _) in w.scan_prefix(t, &pre)? {
                w.del(t, &k)?;
            }
        }
        Ok(())
    }).unwrap();
    assert!(ch.game("demogame").is_null() && !hd::filled(&ch.db, p));
    let mut rounds = 0;
    while !hd::fill(&ch.db, p, 4).unwrap() {
        rounds += 1;
        assert!(rounds < 100);
    }
    assert!(!hd::filled(&ch.db, p), "a game from before this index: its openings and sales aren't here");
    let after = (ch.game("demogame"), ch.info(&items[4].0));
    assert_eq!(after.0["id"], before.0["id"], "{}", after.0);
    assert_eq!(after.0["saves"]["max"], 4000);
    assert_eq!((after.1["kind"].as_str(), after.1["holder"].as_str(), after.1["counts"].as_bool()), (Some("supply"), Some(creator.addr(p).as_str()), Some(true)), "{}", after.1);
}

#[test]
fn saves_on_players_items_and_carried_maps() {
    let (creator, player, buyer, third, fourth) = (Key::new(1), Key::new(2), Key::new(3), Key::new(4), Key::new(6));
    let mut ch = Chain::new();
    let p = ch.p;
    let addr = |k: &Key| k.addr(p);

    // ---- a player's own slots
    let items = ch.pictures(&creator, 10, 0);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "slots", "v": 1, "name": "Slots", "saves": {"on": "player", "slots": 3, "max": 2000, "carry": true},
                   "series": {"items": entries(&items, "card", 1)}}), &creator);
    let g = ch.game("slots");
    assert_eq!((g["saves"]["on"].as_str(), g["saves"]["slots"].as_u64(), g["saves"]["carry"].as_bool(), g["saves"]["max"].as_u64()), (Some("player"), Some(3), Some(false), Some(2000)), "{g}");
    let save = |slot: Value, rev: u64| json!({"p": "hdplay", "op": "save", "tag": "slots", "slot": slot, "rev": rev, "d": "x"});
    ch.json(save(json!(1), 1), &player);
    let (a2, _) = ch.json(save(json!(1), 2), &player);
    let (b5, _) = ch.json(save(json!(2), 5), &player);
    ch.json(save(json!(2), 3), &player);
    ch.json(save(json!(4), 9), &player);
    ch.json(save(json!(0), 9), &player);
    ch.json(json!({"p": "hdplay", "op": "save", "tag": "slots", "slot": 1, "rev": 1, "d": "z".repeat(2500)}), &player);
    let (st, _) = ch.json(json!({"p": "hdplay", "op": "save", "tag": "slots", "rev": 7}), &third);
    let mine = hd::slot_saves(&ch.db, p, "slots", &json!({"address": addr(&player)}), 0, 50);
    assert_eq!(mine["total"], 2, "{mine}");
    let slot = |n: u64| mine["items"].as_array().unwrap().iter().find(|x| x["slot"] == n).cloned().unwrap_or(Value::Null);
    assert_eq!((slot(1)["save_id"].as_str(), slot(1)["rev"].as_u64()), (Some(a2.as_str()), Some(2)), "the highest rev in slot 1");
    assert_eq!((slot(2)["save_id"].as_str(), slot(2)["rev"].as_u64()), (Some(b5.as_str()), Some(5)), "a lower rev doesn't wind slot 2 back");
    let all = hd::slot_saves(&ch.db, p, "slots", &json!({}), 0, 50);
    assert_eq!(all["total"], 3, "{all}");
    assert!(all["items"].as_array().unwrap().iter().any(|x| x["save_id"] == st.as_str() && x["slot"] == 1), "no slot named: slot 1");
    assert_eq!(hd::slot_saves(&ch.db, p, "slots", &json!({"address": addr(&player), "slot": 2}), 0, 50)["total"], 1);
    // No slots named: unlimited. Any slot from 1 to 4,294,967,295 counts, each its own.
    let free = ch.pictures(&creator, 10, 2);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "freeslots", "v": 1, "name": "Free slots", "saves": {"on": "player"},
                   "series": {"items": entries(&free, "card", 1)}}), &creator);
    let g = ch.game("freeslots");
    assert!(g["saves"]["slots"].is_null(), "unlimited: {g}");
    let fsave = |slot: Value| json!({"p": "hdplay", "op": "save", "tag": "freeslots", "slot": slot, "rev": 1, "d": "x"});
    for s in [json!(1), json!(11), json!(500), json!(4_294_967_295u64), json!(0), json!(4_294_967_296u64)] {
        ch.json(fsave(s), &player);
    }
    let mine = hd::slot_saves(&ch.db, p, "freeslots", &json!({"address": addr(&player)}), 0, 50);
    let got: Vec<u64> = mine["items"].as_array().unwrap().iter().filter_map(|x| x["slot"].as_u64()).collect();
    assert_eq!(mine["total"], 4, "slots 1, 11, 500 and the highest; 0 and past the highest are ignored: {mine}");
    assert!([1, 11, 500, 4_294_967_295].iter().all(|s| got.contains(s)), "{got:?}");
    // Slots named but not a number from 1 up, or an unknown kind of save: the deploy counts for nothing.
    let more = ch.pictures(&creator, 10, 1);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "toomany", "v": 1, "name": "Too many", "saves": {"on": "player", "slots": 0},
                   "series": {"items": entries(&more, "card", 1)}}), &creator);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "cloud", "v": 1, "name": "Cloud", "saves": {"on": "cloud"},
                   "series": {"items": entries(&more, "card", 1)}}), &creator);
    assert!(ch.game("toomany").is_null() && ch.game("cloud").is_null());

    // ---- saves on the game's own items
    let worlds = ch.pictures(&creator, 10, 2);
    let world_items = [entries(&worlds[..9], "world", 1), entries(&worlds[9..], "card", 10)].concat();
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "worlds", "v": 1, "name": "Worlds", "saves": {"on": "item"},
                   "series": {"kinds": {"world": {"open": false, "saves": true}, "card": {}},
                              "items": world_items}}), &creator);
    assert_eq!(ch.game("worlds")["saves"]["on"], "item");
    let w = worlds[0].clone();
    let w_at_player = ch.send(w.1, &player.script());
    let wsave = |item: &str, rev: u64| json!({"p": "hdplay", "op": "save", "tag": "worlds", "item": item, "rev": rev, "d": "w"});
    ch.json(wsave(&w.0, 1), &player);
    let (w2, _) = ch.json(wsave(&w.0, 2), &player);
    ch.json(wsave(&w.0, 9), &third);
    ch.json(wsave(&worlds[9].0, 1), &creator);
    let one = |ch: &Chain| hd::slot_saves(&ch.db, p, "worlds", &json!({"item": w.0}), 0, 50);
    let r = one(&ch);
    assert_eq!((r["total"].as_u64(), r["items"][0]["save_id"].as_str(), r["items"][0]["carried"].as_bool()), (Some(1), Some(w2.as_str()), Some(false)), "the holder's own, not a stranger's: {r}");
    assert_eq!(hd::slot_saves(&ch.db, p, "worlds", &json!({}), 0, 50)["total"], 1, "a card's kind keeps no saves");
    // Sold without carry: the new holder starts empty.
    let w_at_buyer = ch.send(w_at_player, &buyer.script());
    assert_eq!(one(&ch)["total"], 0);
    // Carry turned on; it can't be turned off again.
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "worlds", "saves": {"carry": true}}), &creator);
    ch.json(json!({"p": "hdplay", "op": "update", "tag": "worlds", "saves": {"carry": false}}), &creator);
    assert_eq!(ch.game("worlds")["saves"]["carry"], true);
    assert_eq!(one(&ch)["total"], 0, "saves from before carry was on stay behind");
    let (w3, _) = ch.json(wsave(&w.0, 3), &buyer);
    ch.send(w_at_buyer, &third.script());
    let r = one(&ch);
    assert_eq!((r["items"][0]["save_id"].as_str(), r["items"][0]["owner"].as_str(), r["items"][0]["madeBy"].as_str(), r["items"][0]["carried"].as_bool()),
               (Some(w3.as_str()), Some(addr(&third).as_str()), Some(addr(&buyer).as_str()), Some(true)), "the world went with it: {r}");
    let (w4, _) = ch.json(wsave(&w.0, 1), &third);
    assert_eq!(one(&ch)["items"][0]["save_id"], w4.as_str(), "the holder's own save comes first");

    // ---- saves on Dogemaps, carried on
    let (_, map) = ch.inscribe("text/plain;charset=utf-8", b"7.dogemap", &player);
    let land = ch.pictures(&creator, 10, 3);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "mapgame", "v": 1, "name": "Map game", "saves": {"on": "dogemap", "carry": true},
                   "series": {"items": entries(&land, "supply", 1)}}), &creator);
    assert_eq!((ch.game("mapgame")["saves"]["carry"].as_bool(), ch.game("mapgame")["saves"]["max"].as_u64()), (Some(true), Some(102_400)), "100 KB when no max is named");
    let msave = |rev: u64| json!({"p": "hdplay", "op": "save", "tag": "mapgame", "map": "7.dogemap", "rev": rev, "d": "m"});
    ch.json(msave(1), &player);
    let (m4, _) = ch.json(msave(4), &player);
    let maps = |ch: &Chain| hd::saves(&ch.db, p, "mapgame", Some(7), 0, 50);
    assert_eq!((maps(&ch)["items"][0]["save_id"].as_str(), maps(&ch)["items"][0]["carried"].as_bool()), (Some(m4.as_str()), Some(false)));
    let map_at_buyer = ch.send_by(map, &buyer.script(), &player);
    let r = maps(&ch);
    assert_eq!((r["items"][0]["save_id"].as_str(), r["items"][0]["owner"].as_str(), r["items"][0]["madeBy"].as_str(), r["items"][0]["carried"].as_bool()),
               (Some(m4.as_str()), Some(addr(&buyer).as_str()), Some(addr(&player).as_str()), Some(true)), "the world came with the map: {r}");
    ch.json(msave(9), &player);
    assert_eq!(maps(&ch)["items"][0]["save_id"], m4.as_str(), "the old holder can't save on it any more");
    let (m5, _) = ch.json(msave(5), &buyer);
    assert_eq!((maps(&ch)["items"][0]["save_id"].as_str(), maps(&ch)["items"][0]["carried"].as_bool()), (Some(m5.as_str()), Some(false)));
    let map_at_third = ch.send_by(map_at_buyer, &third.script(), &buyer);
    assert_eq!((maps(&ch)["items"][0]["save_id"].as_str(), maps(&ch)["items"][0]["carried"].as_bool()), (Some(m5.as_str()), Some(true)), "carried on again");
    // Spent by no key the index can read: nothing carried.
    ch.send(map_at_third, &fourth.script());
    assert_eq!(maps(&ch)["total"], 0);
}

#[test]
fn a_world_is_sold_with_its_map() {
    let (creator, player, buyer, stranger) = (Key::new(1), Key::new(2), Key::new(3), Key::new(5));
    let mut ch = Chain::new();
    let p = ch.p;
    let tag = "worldmart";
    let (_, map) = ch.inscribe("text/plain;charset=utf-8", b"8.dogemap", &player);
    let land = ch.pictures(&creator, 10, 4);
    let deploy = |carry: bool| json!({"p": "hdplay", "op": "deploy", "tag": tag, "v": 1, "name": "World mart", "fee_bps": 100,
                                      "saves": {"on": "dogemap", "carry": carry}, "series": {"items": entries(&land, "supply", 1)}});
    ch.json(deploy(false), &creator);
    let save = |rev: u64| json!({"p": "hdplay", "op": "save", "tag": tag, "map": "8.dogemap", "rev": rev, "d": "world"});
    let (s1, _) = ch.json(save(1), &player);
    let (s2, _) = ch.json(save(2), &player);
    let prev = Tx::parse_with(&ch.db.tx_raw(p, &map.0).unwrap().unwrap().0, &p.format).unwrap();
    let (price, fee) = (1_000_000_000u64, 10_000_000u64);
    let (psbt, sig) = offer(&player, map, Some(&prev), price - fee);
    let list = |save: &str, psbt: &str| json!({"p": "hdplay", "op": "list", "tag": tag, "map": "8.dogemap", "save": save, "price": price, "fee": fee, "psbt": psbt});
    let info = |ch: &Chain| hd::map_info(&ch.db, p, tag, "8.dogemap").unwrap();
    // Not while the game doesn't carry saves on.
    ch.json(list(&s2, &psbt), &player);
    assert!(info(&ch)["listing"].is_null());
    ch.json(json!({"p": "hdplay", "op": "update", "tag": tag, "saves": {"carry": true}}), &creator);
    assert_eq!(info(&ch)["canList"], true, "{}", info(&ch));
    // Not an older save, not without the coin's transaction, not by someone else, not under the fee.
    ch.json(list(&s1, &psbt), &player);
    let (bare, _) = offer(&player, map, None, price - fee);
    ch.json(list(&s2, &bare), &player);
    let (forged, _) = offer(&stranger, map, Some(&prev), price - fee);
    ch.json(list(&s2, &forged), &stranger);
    ch.json(json!({"p": "hdplay", "op": "list", "tag": tag, "map": "8.dogemap", "save": s2, "price": price, "fee": fee - 1, "psbt": psbt}), &player);
    assert!(info(&ch)["listing"].is_null(), "{}", info(&ch));
    let mut l = list(&s2, &psbt);
    l["nonce"] = json!(2);
    let (l2, _) = ch.json(l, &player);
    let i = info(&ch);
    assert_eq!((i["listing"]["listingId"].as_str(), i["listing"]["save_id"].as_str(), i["listing"]["builtBy"].as_str()), (Some(l2.as_str()), Some(s2.as_str()), Some(player.addr(p).as_str())), "{i}");
    // Saving again ends it; listed again with the new world.
    let (s3, _) = ch.json(save(3), &player);
    assert!(info(&ch)["listing"].is_null(), "a new save ends the listing");
    ch.json(list(&s3, &psbt), &player);
    assert_eq!(hd::map_listings(&ch.db, p, tag, &json!({}))["total"], 1);
    assert_eq!(hd::map_listings(&ch.db, p, tag, &json!({}))["items"][0]["listing"]["save_id"], s3.as_str());
    // Bought without the fee: the world goes to the buyer, and the map owes the fee.
    let bought = buy(&mut ch, &buyer, &player, map, &sig, price - fee, &[]);
    let i = info(&ch);
    assert_eq!((i["holder"].as_str(), i["world"]["save_id"].as_str(), i["world"]["carried"].as_bool(), i["world"]["madeBy"].as_str()),
               (Some(buyer.addr(p).as_str()), Some(s3.as_str()), Some(true), Some(player.addr(p).as_str())), "{i}");
    assert_eq!((i["feeUnpaid"].as_bool(), i["feeOwed"].as_u64(), i["canList"].as_bool(), i["listing"].is_null()), (Some(true), Some(fee), Some(false), true), "{i}");
    assert_eq!(hd::unpaid(&ch.db, p, tag, 0, 20)["total"], 1);
    let unpaid = hd::sales(&ch.db, p, Some(tag), None, None, Some(false));
    assert_eq!((unpaid.len(), unpaid[0]["map"].as_str(), unpaid[0]["save"].as_str()), (1, Some("8.dogemap"), Some(s3.as_str())));
    // Paid: the map to the buyer's own address with the fee to pay_to; the world stays.
    let fees = ch.coin(50_000_000, &buyer.script());
    ch.nonce += 1;
    let settle = txn(&[((bought.txid), 2, [push(&[0x30; 71]), push(&buyer.pk)].concat()), (fees.0, fees.1, push(&[0x30; 71]))],
                     &[(map.2, buyer.script()), (fee, creator.script()), (30_000_000, buyer.script())], ch.nonce);
    ch.mine(vec![settle]);
    let i = info(&ch);
    assert_eq!((i["feeUnpaid"].as_bool(), i["world"]["save_id"].as_str(), i["world"]["carried"].as_bool()), (Some(false), Some(s3.as_str()), Some(true)), "{i}");
    assert_eq!(hd::unpaid(&ch.db, p, tag, 0, 20)["total"], 0);
    // The buyer builds on: their own save counts and they may list it.
    let (b4, _) = ch.json(save(4), &buyer);
    let i = info(&ch);
    assert_eq!((i["world"]["save_id"].as_str(), i["world"]["carried"].as_bool(), i["canList"].as_bool()), (Some(b4.as_str()), Some(false), Some(true)), "{i}");
}

#[test]
fn a_series_too_big_for_its_deploy_names_a_listings_file() {
    let creator = Key::new(1);
    let (buyer, minter, stranger) = (Key::new(6), Key::new(7), Key::new(5));
    let mut ch = Chain::new();
    ch.to_files_height();
    let p = ch.p;
    let none = |_: &arcade_chain::OutPoint| false;
    let items = ch.pictures(&creator, 12, 0);
    let p1 = 500_000_000u64;
    let (o0, sig0) = offer(&creator, items[0].1, None, p1);
    let (o1, _) = offer(&creator, items[1].1, None, p1);
    let mut list = entries(&items, "crate", 1);
    list[0]["price"] = json!(p1);
    list[0]["psbt"] = json!(o0);
    list[1]["price"] = json!(p1);
    list[1]["psbt"] = json!(o1);
    // Bigger than a deploy may be: entries for inscriptions that aren't the creator's are left out when a deploy takes it.
    let mut big = list.clone();
    for i in 0..4000u32 {
        big.push(json!({"id": format!("{:064x}i0", i + 1), "kind": "crate", "n": format!("{}", 100 + i), "name": "a crate that was never inscribed here"}));
    }
    let file = |n: u64, items: &Vec<Value>| json!({"p": "hdplay", "op": "items", "tag": "bigdrop", "n": n, "items": items});
    let deploy = |items: Value, nonce: u64| {
        json!({"p": "hdplay", "op": "deploy", "tag": "bigdrop", "v": 1, "name": "Big drop", "nonce": nonce, "series": {"kinds": kinds(), "items": items}})
    };

    // ---- files that can't be used
    let (theirs, _) = ch.json(file(1, &list), &stranger);
    ch.json(deploy(json!(theirs), 1), &creator);
    assert!(ch.game("bigdrop").is_null(), "someone else's file: the deploy counts for nothing");
    let (wrong_n, _) = ch.json(file(2, &list), &creator);
    ch.json(deploy(json!(wrong_n), 2), &creator);
    assert!(ch.game("bigdrop").is_null(), "a file for another series: the deploy counts for nothing");
    let mut other_tag = file(1, &list);
    other_tag["tag"] = json!("othergame");
    let (other_tag, _) = ch.json(other_tag, &creator);
    ch.json(deploy(json!(other_tag), 3), &creator);
    assert!(ch.game("bigdrop").is_null(), "a file for another game: the deploy counts for nothing");
    ch.json(deploy(json!(format!("{:064x}i0", 77)), 4), &creator);
    assert!(ch.game("bigdrop").is_null(), "no such file: the deploy counts for nothing");
    let (unsigned, _) = ch.inscribe("application/json", file(1, &list).to_string().as_bytes(), &creator);
    ch.json(deploy(json!(unsigned), 5), &creator);
    assert!(ch.game("bigdrop").is_null(), "a file without its own sig: the deploy counts for nothing");
    let (sent_away, _) = ch.inscribe_by("application/json", &signed_op(&file(1, &list), &creator), Some(&creator), &stranger.script());
    ch.json(deploy(json!(sent_away), 6), &creator);
    assert!(ch.game("bigdrop").is_null(), "a file first sent to someone else: the deploy counts for nothing");

    // ---- the file, then the deploy that names it
    let body = signed_op(&file(1, &big), &creator);
    assert!(body.len() > hd::BODY_MOST && body.len() <= hd::FILE_MOST, "{}", body.len());
    let (file_id, _) = ch.inscribe("application/json", &body, &creator);
    let (deploy_id, _) = ch.json(deploy(json!(file_id), 7), &creator);
    let g = ch.game("bigdrop");
    assert_eq!((g["id"].as_str(), g["series"][0]["items"].as_u64(), g["series"][0]["file"].as_str()), (Some(deploy_id.as_str()), Some(12), Some(file_id.as_str())), "{g}");
    let i0 = ch.info(&items[0].0);
    assert_eq!((i0["tag"].as_str(), i0["kind"].as_str(), i0["n"].as_str(), i0["mint"]["price"].as_u64()), (Some("bigdrop"), Some("crate"), Some("1"), Some(p1)), "{i0}");
    assert_eq!(hd::mint_state(&ch.db, p, "bigdrop", &none)["tiers"][0]["left"].as_u64(), Some(2), "both offers in the file count");
    // The same deploy over a list (the old way) is just as good: covered by every other test here.

    // ---- it trades like any item
    buy(&mut ch, &buyer, &creator, items[0].1, &sig0, p1, &[]);
    assert_eq!(ch.info(&items[0].0)["holder"], buyer.addr(p).as_str());

    // ---- a minter's series 2 from its own file; a file is for its own signer's series only
    ch.json(json!({"p": "hdplay", "op": "minters", "tag": "bigdrop", "add": [minter.addr(p)]}), &creator);
    let mine = ch.pictures(&minter, 3, 1);
    let (creators_file, _) = ch.json(file(2, &entries(&mine, "crate", 20)), &creator);
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "bigdrop", "n": 2, "items": creators_file}), &minter);
    assert!(ch.info(&mine[0].0).is_null(), "the creator's file, the minter's series: not used");
    let (f2, _) = ch.json(file(2, &entries(&mine, "crate", 20)), &minter);
    ch.json(json!({"p": "hdplay", "op": "series", "tag": "bigdrop", "n": 2, "items": f2}), &minter);
    assert_eq!(ch.info(&mine[0].0)["series"], 2);

    // ---- undone with its block
    ch.undo();
    assert!(ch.info(&mine[0].0).is_null());
    assert_eq!(ch.game("bigdrop")["id"].as_str(), Some(deploy_id.as_str()));

    // ---- as an arcade from before this index: the file and its deploy are filled in too
    let c = p.chain_no;
    let pre = arcade_store::KeyBuf::new().u16(c).done();
    ch.db.wstore(c).unwrap().write(|w| {
        for t in hd::TABLES {
            for (k, _) in w.scan_prefix(t, &pre)? {
                w.del(t, &k)?;
            }
        }
        Ok(())
    }).unwrap();
    assert!(ch.game("bigdrop").is_null());
    let mut rounds = 0;
    while !hd::fill(&ch.db, p, 8).unwrap() {
        rounds += 1;
        assert!(rounds < 100);
    }
    let g = ch.game("bigdrop");
    assert_eq!((g["id"].as_str(), g["series"][0]["file"].as_str()), (Some(deploy_id.as_str()), Some(file_id.as_str())), "{g}");
    // (The crate sold before the index isn't at the creator's any more: the fill leaves it out, as for any series.)
    assert_eq!(g["series"][0]["items"].as_u64(), Some(11), "{g}");
    assert_eq!(ch.info(&items[1].0)["mint"]["price"].as_u64(), Some(p1));
}

/// The biggest listings files are read, and used, in little more memory than their own size: 10,000 entries whose `info`
/// takes about a hundred times its text once it is built, and members of objects inside objects.
#[test]
fn a_big_listings_file_takes_little_memory() {
    let creator = Key::new(1);
    let mut ch = Chain::new();
    let p = ch.p;
    let me = creator.addr(p);
    ch.to_files_height();
    let sign = |s: &str| format!("{},\"sig\":\"{}\"}}", &s[..s.len() - 1], sign_text(s, &creator)).into_bytes();
    // Its reveal, in a block of its own.
    let reveal = |ch: &mut Chain, body: &[u8]| {
        let fund = ch.coin(200_000, &[0x51]);
        let chunks: Vec<&[u8]> = body.chunks(240).collect();
        let mut s = [push(b"ord"), small(chunks.len()), push(b"application/json")].concat();
        for (i, c) in chunks.iter().enumerate() {
            s.extend(small(chunks.len() - 1 - i));
            s.extend(push(c));
        }
        s.extend(push(&[0x30; 71]));
        s.extend(push(&creator.redeem()));
        ch.nonce += 1;
        let t = txn(&[(fund.0, 0, s)], &[(100_000, creator.script())], ch.nonce);
        (format!("{}i0", t.txid.to_hex()), t)
    };
    // What a block of that size takes to read when HDPlay has no use for it: the same body, not signed.
    let read = |ch: &mut Chain, body: &[u8]| {
        let (id, t) = reveal(ch, body);
        let (_, most, took) = measured(|| ch.mine(vec![t]));
        (id, most, took)
    };

    // ---- 10,000 entries, 8 MB
    let info: Vec<Value> = vec![json!({"": 0}); 73];
    assert!(json!(info).to_string().len() <= hd::INFO_MOST);
    let iid = |i: usize| format!("{:064x}i0", i + 1);
    let mut list: Vec<Value> = (0..hd::MOST_ITEMS).map(|i| json!({"id": iid(i), "kind": "crate", "n": i, "name": "\u{1f600}".repeat(35), "info": info})).collect();
    let file = |list: &[Value]| json!({"p": "hdplay", "op": "items", "tag": "heavy", "n": 1, "items": list}).to_string();
    let spare = (hd::FILE_MOST - file(&list).len() - 200) / list.len();
    for e in &mut list {
        e["pad"] = json!("x".repeat(spare.saturating_sub(9)));
    }
    let text = file(&list);
    let body = sign(&text);
    assert!(body.len() <= hd::FILE_MOST && body.len() > hd::FILE_MOST - 200_000, "{}", body.len());
    let (none, plain, plain_took) = read(&mut ch, text.as_bytes());
    let (id, birth, birth_took) = read(&mut ch, &body);
    assert!(ch.kept(&none).is_none());
    let key = arcade_store::KeyBuf::new().u16(p.chain_no).bytes(&arcade_ledger::ord::parse_iid(&id).unwrap()).done();
    let row = ch.db.wstore(p.chain_no).unwrap().read(|r| r.get(hd::FILE_ITEMS, &key)).unwrap().unwrap();
    for e in &mut list {
        e.as_object_mut().unwrap().remove("pad");
    }
    assert!(row == json!({"items": list}).to_string().into_bytes(), "the row of all its entries built at once");

    // ---- used by a deploy, every entry an item of its signer's
    ch.db.wstore(p.chain_no).unwrap().write(|w| {
        for i in 0..hd::MOST_ITEMS {
            let k = arcade_store::KeyBuf::new().u16(p.chain_no).bytes(&arcade_ledger::ord::parse_iid(&iid(i)).unwrap()).done();
            w.put(hd::CAND, &k, json!({"s": me, "h": me, "t": "00".repeat(32), "v": 0, "o": 0, "at": 1}).to_string().as_bytes())?;
        }
        Ok(())
    }).unwrap();
    let deploy = json!({"p": "hdplay", "op": "deploy", "tag": "heavy", "v": 1, "name": "Heavy", "series": {"kinds": {"crate": {}}, "items": id}});
    let (_, usage, use_took) = read(&mut ch, &signed_op(&deploy, &creator));
    let g = ch.game("heavy");
    assert_eq!((g["series"][0]["items"].as_u64(), g["series"][0]["file"].as_str()), (Some(hd::MOST_ITEMS as u64), Some(id.as_str())), "{g}");
    let last = ch.info(&iid(hd::MOST_ITEMS - 1));
    assert_eq!((last["n"].as_u64(), &last["info"]), (Some(hd::MOST_ITEMS as u64 - 1), &json!(info)), "{last}");

    // ---- objects inside objects, each with many members kept until it ends, in a member read before the signature
    let many = |last: &str| format!("{{{},\"~\":{last}}}", ('#'..='}').filter(|c| *c != '\\').take(84).map(|c| format!("\"{c}\":{}", json!(info))).collect::<Vec<_>>().join(","));
    let deep = (0..110).fold("0".to_string(), |x, _| many(&x));
    let (_, nested, nested_took) = read(&mut ch, format!("{{\"p\":{deep}}}").as_bytes());

    // ---- raw values inside raw values around a long plain text: each one's text is held while the next is read
    let raw = |x: String| json!({"$serde_json::private::RawValue": x}).to_string();
    let within = |deep: usize, plain: usize| (0..deep).fold(format!("{}0", " ".repeat(plain)), |x, _| raw(x));
    let long = within(17, 7_000_000);
    assert!(long.len() < hd::FILE_MOST - 100, "{}", long.len());
    let (_, raws, raws_took) = read(&mut ch, format!("{{\"p\":{long}}}").as_bytes());
    // As long as they are read at all, in a body as big.
    let most = within(15, hd::BODY_MOST - within(14, 0).len());
    let (_, raws_most, raws_most_took) = read(&mut ch, format!("{{\"p\":{most},\"pad\":\"{}\"}}", "x".repeat(7_000_000)).as_bytes());

    // ---- a file whose entries carry offers that count: each is kept again in a row of its own
    let coin = (Hash256([0; 32]), 0, 100_000);
    let price = 500_000_000u64;
    let (psbt, _) = offer(&creator, coin, None, price);
    let sold: Vec<Value> = (0..hd::MOST_ITEMS).map(|i| json!({"id": iid(20_000 + i), "kind": "crate", "n": i, "price": price, "psbt": psbt})).collect();
    ch.db.wstore(p.chain_no).unwrap().write(|w| {
        for i in 0..hd::MOST_ITEMS {
            let k = arcade_store::KeyBuf::new().u16(p.chain_no).bytes(&arcade_ledger::ord::parse_iid(&iid(20_000 + i)).unwrap()).done();
            w.put(hd::CAND, &k, json!({"s": me, "h": me, "t": "00".repeat(32), "v": 0, "o": 0, "at": 1}).to_string().as_bytes())?;
        }
        Ok(())
    }).unwrap();
    let text = json!({"p": "hdplay", "op": "items", "tag": "heavy", "n": 2, "items": sold}).to_string();
    let body2 = sign(&text);
    assert!(body2.len() <= hd::FILE_MOST, "{}", body2.len());
    let (id2, offers, offers_took) = read(&mut ch, &body2);
    let series = json!({"p": "hdplay", "op": "series", "tag": "heavy", "n": 2, "items": id2});
    let (_, offers_use, offers_use_took) = read(&mut ch, &signed_op(&series, &creator));
    for i in [0, hd::MOST_ITEMS - 1] {
        assert_eq!(ch.info(&iid(20_000 + i))["mint"]["price"], price, "entry {i}'s offer counts");
    }

    let mb = |n: usize| n as f64 / 1e6;
    println!("{:.1} MB of raw values inside raw values {:.1} MB {raws_took:?}, and of the longest read {:.1} MB {raws_most_took:?}; a file of {:.1} MB with offers {:.1} MB {offers_took:?}, used {:.1} MB {offers_use_took:?}",
             mb(long.len()), mb(raws), mb(raws_most), mb(body2.len()), mb(offers), mb(offers_use));
    println!("a file of {:.1} MB, its row {:.1} MB: not signed {:.1} MB {plain_took:?}, inscribed {:.1} MB {birth_took:?}, used {:.1} MB {use_took:?}; {:.1} MB of objects inside objects {:.1} MB {nested_took:?}",
             mb(body.len()), mb(row.len()), mb(plain), mb(birth), mb(usage), mb(deep.len()), mb(nested));
    // (Built all at once: about 1 GB for the file and again for its use; 480 MB for the objects. The raw values, every
    // text held whatever its length: 370 MB.)
    assert!(plain > body.len(), "the block is read on this thread");
    assert!(birth < plain + 60_000_000, "{birth} {plain}");
    assert!(usage < 60_000_000, "{usage}");
    assert!(nested < plain + 10_000_000, "{nested} {plain}");
    assert!(raws < plain + 10_000_000 && raws_most < plain + 10_000_000, "{raws} {raws_most} {plain}");
    assert!(offers < plain + 10_000_000 && offers_use < 60_000_000, "{offers} {offers_use} {plain}");
}

/// The bulk build of the ord index (arcade_chaindb::ixbulk) against blocks read one by one, on a chain with all that
/// hangs on more than input 0 of a transaction: an item sold with its fee paid and one with it owed, a mint, a map
/// carried on and a map sold with its world, before the block listings files count from and after it. Every HDPlay row
/// and record is the same, however the build is cut short.
#[test]
fn a_bulk_build_has_the_same_sales_mints_and_carried_worlds() {
    use arcade_chaindb::ixbulk::Ran;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    let (creator, player, buyer, third) = (Key::new(1), Key::new(2), Key::new(3), Key::new(4));
    let mut ch = Chain::kept_blocks(true);
    let p = ch.p;
    let mut items = ch.pictures(&creator, 20, 0);
    let early = items.split_off(10);
    let (_, map) = ch.inscribe("text/plain;charset=utf-8", b"7.dogemap", &player);
    let (_, map2) = ch.inscribe("text/plain;charset=utf-8", b"8.dogemap", &player);
    let (_, map3) = ch.inscribe("text/plain;charset=utf-8", b"9.dogemap", &player);
    let (price, fee) = (1_000_000_000u64, 10_000_000u64);
    // Before the files height: a mint, a sale with its fee owed, and a carried map that moves on after the height.
    let (mint, mint_sig) = offer(&creator, early[0].1, None, price);
    let mut list = entries(&early, "crate", 1);
    list[0]["price"] = json!(price);
    list[0]["psbt"] = json!(mint);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "early", "v": 1, "name": "Early", "fee_bps": 100, "saves": {"on": "dogemap", "carry": true},
                   "series": {"items": list}}), &creator);
    buy(&mut ch, &buyer, &creator, early[0].1, &mint_sig, price, &[]);
    let at = ch.send(early[1].1, &player.script());
    let (psbt, sig) = offer(&player, at, None, price - fee);
    ch.json(json!({"p": "hdplay", "op": "list", "tag": "early", "item": early[1].0, "price": price, "fee": fee, "psbt": psbt}), &player);
    buy(&mut ch, &buyer, &player, at, &sig, price - fee, &[]);
    ch.json(json!({"p": "hdplay", "op": "save", "tag": "early", "map": "9.dogemap", "rev": 1, "d": "w"}), &player);
    let map3 = ch.send_by(map3, &third.script(), &player);
    assert_eq!((hd::sales(&ch.db, p, Some("early"), None, None, None).len(), hd::unpaid(&ch.db, p, "early", 0, 20)["total"].as_u64()), (2, Some(1)));
    assert_eq!(hd::saves(&ch.db, p, "early", Some(9), 0, 50)["items"][0]["carried"], true);
    assert!(ch.height() < hd::REG_FILES_FROM - 1);
    ch.to_files_height();
    ch.send_by(map3, &buyer.script(), &third);
    // The deploy names a file whose first entry is on offer.
    let (mint, mint_sig) = offer(&creator, items[0].1, None, price);
    let mut list = entries(&items, "crate", 1);
    list[0]["price"] = json!(price);
    list[0]["psbt"] = json!(mint);
    let (file, _) = ch.json(json!({"p": "hdplay", "op": "items", "tag": "bulk", "n": 1, "items": list}), &creator);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "bulk", "v": 1, "name": "Bulk", "fee_bps": 100, "saves": {"on": "dogemap", "carry": true},
                   "series": {"items": file}}), &creator);
    buy(&mut ch, &buyer, &creator, items[0].1, &mint_sig, price, &[]);
    // Two items sold on the market: one with its fee, one without.
    for (i, paid) in [(1, true), (2, false)] {
        let at = ch.send(items[i].1, &player.script());
        let (psbt, sig) = offer(&player, at, None, price - fee);
        ch.json(json!({"p": "hdplay", "op": "list", "tag": "bulk", "item": items[i].0, "price": price, "fee": fee, "psbt": psbt}), &player);
        buy(&mut ch, &buyer, &player, at, &sig, price - fee, &[(fee, creator.script())][..paid as usize]);
    }
    // A map carried on, and one sold with its world.
    let save = |m: &str, rev: u64| json!({"p": "hdplay", "op": "save", "tag": "bulk", "map": m, "rev": rev, "d": "w"});
    ch.json(save("7.dogemap", 1), &player);
    ch.send_by(map, &third.script(), &player);
    let (world, _) = ch.json(save("8.dogemap", 1), &player);
    let prev = Tx::parse_with(&ch.db.tx_raw(p, &map2.0).unwrap().unwrap().0, &p.format).unwrap();
    let (psbt, sig) = offer(&player, map2, Some(&prev), price - fee);
    ch.json(json!({"p": "hdplay", "op": "list", "tag": "bulk", "map": "8.dogemap", "save": world, "price": price, "fee": fee, "psbt": psbt}), &player);
    buy(&mut ch, &buyer, &player, map2, &sig, price - fee, &[]);
    let sales = hd::sales(&ch.db, p, Some("bulk"), None, None, None);
    assert_eq!((sales.len(), hd::unpaid(&ch.db, p, "bulk", 0, 20)["total"].as_u64()), (4, Some(2)), "{sales:?}");
    assert_eq!(hd::saves(&ch.db, p, "bulk", Some(7), 0, 50)["items"][0]["carried"], true);
    assert!(ch.game("bulk")["built"].is_u64());
    // (A bulk build stops 1,000 blocks below the tip.)
    for _ in 0..1000 {
        ch.mine(vec![]);
    }
    let want = rows(&ch);
    let blocks = ch.log.take().unwrap();
    assert_eq!(blocks.len() as u32, ch.height() + 1);

    // (What the pass reads by, stop after every n stretches: 0 never, memory.)
    for (reread, every, mem) in [(false, 0u32, None), (false, 1, None), (false, 3, None), (false, 0, Some(0u64)), (true, 0, None)] {
        let what = format!("reread {reread}, stopped every {every}, memory {mem:?}");
        let dir = tempfile::tempdir().unwrap();
        ChainDb::open(dir.path().join("chain.mdbx")).unwrap().connect_blocks_checked(p, &blocks, false).unwrap();
        let (mut again, mut ran, mut stops) = (0, 0, 0);
        let db = loop {
            let db = ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
            db.add_indexer(p.chain_no, Arc::new(arcade_ledger::ord::OrdIndexer::new(&["maps"]))).unwrap();
            db.set_index_init_dir(p.chain_no, Some(dir.path().join("indexinit")));
            db.set_index_init_min(1);
            db.set_index_init_reread(Some(reread));
            if let Some(mb) = mem {
                db.set_index_init_mem_mb(mb);
            }
            db.index_init_stop_after(every, false);
            let r = db.index_init_run(p, "ord.v1", false, false, Duration::ZERO, &AtomicBool::new(false), &mut |_| {}).unwrap();
            again += db.index_init_reread_count();
            ran += db.index_init_counts().0;
            match r {
                Ran::Stopped => stops += 1,
                Ran::Done { .. } => break db,
                other => panic!("{what}: {other:?}"),
            }
        };
        assert_eq!(stops > 0, every > 0, "{what}");
        while db.backfill(p, "ord.v1", 500).unwrap() > 0 {}
        assert!(hd::started(&db, p), "{what}");
        for (t, w) in &want.0 {
            assert_eq!(&db.scan_all(t).unwrap(), w, "{what}: {t}");
        }
        for (h, w) in want.1.iter().enumerate() {
            assert_eq!(&db.journal(p.chain_no, arcade_chaindb::journal::HDPLAY, h as u32).unwrap(), w, "{what}: block {h}'s record");
        }
        // (HDPlay counts from block 0 on this chain, so all that matters is read whole.)
        assert_eq!(again, ran, "{what}");
    }
}

/// The rows of this arcade's own that HDPlay keeps: a mark or the fill's place.
fn state(ch: &Chain, what: &[u8]) -> Option<Vec<u8>> {
    let key = arcade_store::KeyBuf::new().u16(ch.p.chain_no).bytes(what).done();
    ch.db.wstore(ch.p.chain_no).unwrap().read(|r| r.get(hd::STATE, &key)).unwrap()
}

fn set_state(ch: &Chain, what: &[u8], v: Option<&[u8]>) {
    let key = arcade_store::KeyBuf::new().u16(ch.p.chain_no).bytes(what).done();
    ch.db.wstore(ch.p.chain_no).unwrap().write(|w| match v {
        Some(v) => w.put(hd::STATE, &key, v),
        None => w.del(hd::STATE, &key).map(|_| ()),
    }).unwrap();
}

/// Every HDPlay row but the arcade's own state rows, and HDPlay's journal records, block by block.
#[allow(clippy::type_complexity)]
fn rows(ch: &Chain) -> (Vec<(String, Vec<(Vec<u8>, Vec<u8>)>)>, Vec<Option<Vec<u8>>>) {
    let t = hd::TABLES.iter().filter(|t| **t != hd::STATE).map(|t| (t.to_string(), ch.db.scan_all(t).unwrap())).collect();
    (t, (0..=ch.height()).map(|h| ch.db.journal(ch.p.chain_no, arcade_chaindb::journal::HDPLAY, h).unwrap()).collect())
}

/// HDPlay's rows gone, as an arcade that never kept it has them.
fn clear(ch: &Chain) {
    let pre = arcade_store::KeyBuf::new().u16(ch.p.chain_no).done();
    ch.db.wstore(ch.p.chain_no).unwrap().write(|w| {
        for t in hd::TABLES {
            for (k, _) in w.scan_prefix(t, &pre)? {
                w.del(t, &k)?;
            }
        }
        Ok(())
    }).unwrap();
}

#[test]
fn an_arcade_that_missed_the_listings_files_height_is_not_whole() {
    let creator = Key::new(1);
    let mut ch = Chain::new();
    let p = ch.p;
    let items = ch.pictures(&creator, 12, 0);
    let whole = |ch: &Chain| (hd::started(&ch.db, p), hd::filled(&ch.db, p));

    // ---- read from the first block: the fill has nothing to do, and reads nothing
    // (With one candidate's row taken out: a fill that read back would put it there again.)
    let gone = arcade_store::KeyBuf::new().u16(p.chain_no).bytes(&arcade_ledger::ord::parse_iid(&items[11].0).unwrap()).done();
    ch.db.wstore(p.chain_no).unwrap().write(|w| w.del(hd::CAND, &gone).map(|_| ())).unwrap();
    let before = rows(&ch);
    assert_eq!(whole(&ch), (true, false), "not looked at yet");
    assert!(hd::fill(&ch.db, p, 1).unwrap(), "done at once");
    assert_eq!((state(&ch, b"fill").as_deref(), rows(&ch) == before), (Some(&b"done"[..]), true), "nothing put beside the journal's rows");
    assert_eq!(whole(&ch), (true, true));
    // (v0.1.250's fill looked through such an index, and ended in part over an operation the index had read itself.)
    set_state(&ch, b"fill", Some(b"part"));
    assert_eq!(whole(&ch), (true, true));
    set_state(&ch, b"fill", Some(b"done"));

    // ---- over the height with this version: whole at every block, and the mark is in no record
    ch.to_files_height();
    assert_eq!((ch.height(), whole(&ch), state(&ch, b"files")), (hd::REG_FILES_FROM - 1, (true, true), None));
    ch.mine(vec![]);
    let mark = Some(hd::REG_FILES_FROM.to_be_bytes().to_vec());
    assert_eq!((ch.height(), whole(&ch), state(&ch, b"files")), (hd::REG_FILES_FROM, (true, true), mark.clone()));
    let record = |ch: &Chain, h: u32| ch.db.journal(p.chain_no, arcade_chaindb::journal::HDPLAY, h).unwrap();
    assert_eq!(record(&ch, hd::REG_FILES_FROM), Some(arcade_chaindb::journal::EMPTY.to_vec()), "a block with nothing of HDPlay in it: the empty record");
    ch.mine(vec![]);
    assert_eq!(whole(&ch), (true, true));

    // ---- undone below it and read again
    ch.undo();
    ch.undo();
    assert_eq!((ch.height(), whole(&ch)), (hd::REG_FILES_FROM - 1, (true, true)));
    ch.mine(vec![]);
    assert_eq!((whole(&ch), state(&ch, b"files"), record(&ch, hd::REG_FILES_FROM)), ((true, true), mark.clone(), Some(arcade_chaindb::journal::EMPTY.to_vec())));

    // ---- an older version read that block: no mark, and the arcade isn't whole from there on, whatever it reads next
    set_state(&ch, b"files", None);
    assert_eq!(whole(&ch), (false, false));
    let (file, _) = ch.json(json!({"p": "hdplay", "op": "items", "tag": "late", "n": 1, "items": entries(&items[..10], "crate", 1)}), &creator);
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "late", "v": 1, "name": "Late", "series": {"items": file}}), &creator);
    assert!(!ch.game("late").is_null());
    assert_eq!((whole(&ch), state(&ch, b"files")), ((false, false), None));
    // Its fill, if it wasn't done: looks as a late start's does, and never makes it whole.
    set_state(&ch, b"fill", None);
    while !hd::fill(&ch.db, p, 5).unwrap() {}
    assert_eq!((state(&ch, b"fill").as_deref(), whole(&ch)), (Some(&b"part"[..]), (false, false)));
    // A mark of another height says nothing.
    set_state(&ch, b"files", Some(&7u32.to_be_bytes()));
    assert_eq!(whole(&ch), (false, false));

    // ---- the ord index built again from its start: whole, with the same records
    let c = p.chain_no;
    let ix = Arc::new(arcade_ledger::ord::OrdIndexer::new(&["maps"]));
    let want = rows(&ch).1;
    ch.db.remove_indexer(c, "ord.v1");
    let tables = ix.tables_named();
    while ch.db.remove_index_batch(c, "ord.v1", &tables, 1000).unwrap() > 0 {}
    assert_eq!((state(&ch, b"files"), state(&ch, b"start"), state(&ch, b"fill")), (None, None, None), "a rebuild starts clean");
    ch.db.add_indexer(c, ix).unwrap();
    while ch.db.backfill(p, "ord.v1", 7).unwrap() > 0 {}
    assert_eq!((hd::started(&ch.db, p), state(&ch, b"files")), (true, mark));
    assert!(hd::fill(&ch.db, p, 1).unwrap());
    assert_eq!(whole(&ch), (true, true));
    assert!(rows(&ch).1 == want, "the same records");
    assert!(!ch.game("late").is_null());

    // ---- a late start: read back, in part
    clear(&ch);
    assert_eq!(whole(&ch), (false, false));
    while !hd::fill(&ch.db, p, 5).unwrap() {}
    ch.mine(vec![]);
    assert_eq!((state(&ch, b"fill").as_deref(), whole(&ch)), (Some(&b"part"[..]), (false, false)));
}

#[test]
fn ids_are_kept_in_their_standard_form() {
    let creator = Key::new(1);
    let mut ch = Chain::new();
    ch.to_files_height();
    let items = ch.pictures(&creator, 11, 0);
    let mut list = entries(&items, "crate", 1);
    // One id written three ways: one item, by its first entry.
    let long = |id: &str| id.replace('i', "i000");
    list[0]["id"] = json!(long(&items[0].0));
    list[1]["id"] = json!(items[1].0.to_uppercase().replace('I', "i"));
    let mut again = list[0].clone();
    again["id"] = json!(items[0].0);
    again["n"] = json!("90");
    list.push(again.clone());
    again["id"] = json!(items[0].0.replace('i', "i+"));
    list.push(again);
    // The body over a deploy's size too, and serde_json's raw value name in an `info`: read as in a small one.
    let raw = "$serde_json::private::RawValue";
    list[2]["info"] = json!({ raw: "{\"b\":1, \"a\":[2]}" });
    let file = |pad: usize, nonce: u32, list: &Vec<Value>| json!({"p": "hdplay", "op": "items", "tag": "forms", "n": 1, "nonce": nonce, "items": list, "pad": "x".repeat(pad)});
    let (small, _) = ch.json(file(0, 1, &list), &creator);
    let (big, _) = ch.json(file(hd::BODY_MOST, 2, &list), &creator);
    for id in [&small, &big] {
        let (head, kept) = ch.kept(id).unwrap();
        assert_eq!(head["count"], 11, "{head}");
        let ids: Vec<&str> = kept.as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect();
        assert_eq!(ids, items.iter().map(|i| i.0.as_str()).collect::<Vec<_>>());
        assert_eq!((kept[0]["n"].as_str(), kept[2]["info"].to_string().as_str()), (Some("1"), "{\"a\":[2],\"b\":1}"), "{kept}");
    }
    // A raw value that isn't one: the whole file can't be read, at either size.
    list[2]["info"] = json!({ raw: 5 });
    let (small_bad, _) = ch.json(file(0, 3, &list), &creator);
    let (big_bad, _) = ch.json(file(hd::BODY_MOST, 4, &list), &creator);
    assert!(ch.kept(&small_bad).is_none() && ch.kept(&big_bad).is_none());
    // The file named another way: found, and shown (and kept) in its standard form.
    ch.json(json!({"p": "hdplay", "op": "deploy", "tag": "forms", "v": 1, "name": "Forms", "series": {"kinds": kinds(), "items": long(&big)}}), &creator);
    let g = ch.game("forms");
    assert_eq!((g["series"][0]["file"].as_str(), g["series"][0]["items"].as_u64()), (Some(big.as_str()), Some(11)), "{g}");
    assert_eq!(ch.kept(&big).unwrap().0["uses"], 1);
}

#[test]
fn listings_files_count_from_their_height_and_only_within_their_limits() {
    let creator = Key::new(1);
    let (minter, stranger) = (Key::new(7), Key::new(5));
    let mut ch = Chain::new();
    let p = ch.p;
    let tag = "limits";
    let file = |n: u64, items: &Vec<Value>| json!({"p": "hdplay", "op": "items", "tag": tag, "n": n, "items": items});
    let deploy = |items: Value, nonce: u64| json!({"p": "hdplay", "op": "deploy", "tag": tag, "v": 1, "name": "Limits", "nonce": nonce, "series": {"kinds": kinds(), "items": items}});
    let series = |n: u64, test: bool, items: Value, nonce: u64| json!({"p": "hdplay", "op": "series", "tag": tag, "n": n, "test": test, "items": items, "nonce": nonce});
    let items = ch.pictures(&creator, 10, 0);
    let list = entries(&items, "crate", 1);

    // ---- before the height: a file is never kept, a deploy naming one counts for nothing, a big body isn't read
    assert!(ch.height() + 6 < hd::REG_FILES_FROM, "{}", ch.height());
    let (early, _) = ch.json(file(1, &list), &creator);
    let mut padded = list.clone();
    padded[0]["pad"] = json!("x".repeat(hd::BODY_MOST));
    let (early_big, _) = ch.json(file(1, &padded), &creator);
    ch.json(deploy(json!(early), 1), &creator);
    assert!(ch.height() < hd::REG_FILES_FROM);
    assert!(ch.kept(&early).is_none() && ch.kept(&early_big).is_none(), "inscribed before the height: not kept");
    assert!(ch.game(tag).is_null(), "a deploy naming a file before the height counts for nothing");
    ch.to_files_height();
    ch.json(deploy(json!(early), 2), &creator);
    assert!(ch.game(tag).is_null(), "a file from before the height never counts, even named after it");
    assert!(ch.height() >= hd::REG_FILES_FROM);

    // ---- the file and its deploy in one block: the file first counts, the deploy first doesn't
    let mut late = ch.pictures(&creator, 2, 1);
    let ids = ch.json_one_block(&[(deploy(json!(format!("{:064x}i0", 1)), 3), &creator)]);
    assert!(ch.game(tag).is_null(), "{ids:?}");
    // (The same signed text as the early file would be read once only: a nonce makes it a new op.)
    let mut f_then_d = file(1, &list);
    f_then_d["nonce"] = json!(1);
    let first = signed_op(&f_then_d, &creator);
    // (The deploy names the file by its id, known before both are mined: the file's reveal is the block's next tx.)
    let fund_f = ch.coin(200_000, &[0x51]);
    let fund_d = ch.coin(200_000, &[0x51]);
    let reveal = |ch: &mut Chain, body: &[u8], fund: Coin| {
        let chunks: Vec<&[u8]> = body.chunks(240).collect();
        let mut s = [push(b"ord"), small(chunks.len()), push(b"application/json")].concat();
        for (i, c) in chunks.iter().enumerate() {
            s.extend(small(chunks.len() - 1 - i));
            s.extend(push(c));
        }
        s.extend(push(&[0x30; 71]));
        s.extend(push(&creator.redeem()));
        ch.nonce += 1;
        txn(&[(fund.0, 0, s)], &[(100_000, creator.script())], ch.nonce)
    };
    let tf = reveal(&mut ch, &first, fund_f);
    let file_id = format!("{}i0", tf.txid.to_hex());
    let td = reveal(&mut ch, &signed_op(&deploy(json!(file_id), 4), &creator), fund_d);
    let deploy_id = format!("{}i0", td.txid.to_hex());
    // The deploy before the file in the block: counts for nothing.
    ch.mine(vec![td.clone(), tf.clone()]);
    assert!(ch.game(tag).is_null(), "a deploy before its file in the same block counts for nothing");
    assert!(ch.kept(&file_id).is_some(), "the file itself is kept");
    ch.undo();
    ch.mine(vec![tf, td]);
    let g = ch.game(tag);
    assert_eq!((g["id"].as_str(), g["series"][0]["items"].as_u64(), g["series"][0]["file"].as_str()), (Some(deploy_id.as_str()), Some(10), Some(file_id.as_str())), "{g}");
    assert_eq!(ch.kept(&file_id).unwrap().0["uses"], 1);

    // ---- what is kept: each id once, only HDPlay's fields, invalid entries left out, a long psbt keeps no offer
    let s2 = ch.pictures(&creator, 4, 2);
    let (o0, _) = offer(&creator, s2[0].1, None, 700_000_000);
    let mut l2 = entries(&s2, "crate", 20);
    l2[0]["price"] = json!(700_000_000u64);
    l2[0]["psbt"] = json!(o0);
    l2[0]["extra"] = json!({"big": "x".repeat(2000)});
    l2[1]["price"] = json!(700_000_000u64);
    l2[1]["psbt"] = json!("A".repeat(hd::PSBT_MOST + 1));
    l2[2]["kind"] = json!("not a kind!");
    let mut dup = l2[3].clone();
    dup["kind"] = json!("supply");
    dup["n"] = json!("99");
    l2.push(dup);
    l2.push(json!("not an entry"));
    l2.push(json!({"kind": "crate"}));
    let (f2, _) = ch.json(file(2, &l2), &creator);
    let (head, kept) = ch.kept(&f2).unwrap();
    assert_eq!((head["count"].as_u64(), head["uses"].as_u64(), head["s"].as_str()), (Some(3), Some(0), Some(creator.addr(p).as_str())), "{head}");
    let kept = kept.as_array().unwrap().clone();
    assert_eq!(kept.len(), 3, "{kept:?}");
    assert!(kept[0].get("extra").is_none() && kept[0]["psbt"] == o0.as_str() && kept[0]["price"] == 700_000_000u64, "{:?}", kept[0]);
    assert!(kept[1].get("psbt").is_none() && kept[1].get("price").is_none(), "a psbt over the limit: the entry kept, no offer");
    assert_eq!((kept[2]["id"].as_str(), kept[2]["kind"].as_str(), kept[2]["n"].as_str()), (Some(s2[3].0.as_str()), Some("crate"), Some("23")), "the first entry for an id");
    for e in &kept {
        assert!(e.as_object().unwrap().keys().all(|k| ["id", "kind", "tier", "n", "name", "info", "price", "psbt"].contains(&k.as_str())), "{e}");
    }

    // ---- a test series then the real one from the same file
    ch.json(series(2, true, json!(f2), 1), &creator);
    let i0 = ch.info(&s2[0].0);
    assert_eq!((i0["series"].as_u64(), i0["test"].as_bool(), i0["mint"]["price"].as_u64()), (Some(2), Some(true), Some(700_000_000)), "{i0}");
    assert!(ch.info(&s2[1].0)["mint"].is_null() && !ch.info(&s2[1].0).is_null(), "listed, with no offer");
    assert!(ch.info(&s2[2].0).is_null(), "an invalid entry: left out");
    ch.json(series(2, false, json!(f2), 2), &creator);
    let i0 = ch.info(&s2[0].0);
    assert_eq!((i0["series"].as_u64(), i0["test"].as_bool()), (Some(2), Some(false)), "{i0}");
    assert_eq!(ch.kept(&f2).unwrap().0["uses"], 2);

    // ---- the use cap: others' and mismatched names don't count; 4 uses do; a 5th is ignored
    ch.json(json!({"p": "hdplay", "op": "minters", "tag": tag, "add": [minter.addr(p)]}), &creator);
    let s3 = ch.pictures(&creator, 2, 3);
    let (f3, _) = ch.json(file(3, &entries(&s3, "crate", 40)), &creator);
    ch.json(series(3, false, json!(f3), 1), &minter);
    ch.json(series(3, false, json!(f3), 2), &stranger);
    ch.json(series(4, false, json!(f3), 3), &creator);
    assert_eq!(ch.kept(&f3).unwrap().0["uses"], 0, "a minter's, a stranger's and another series' names don't use it");
    for nonce in 4..7 {
        ch.json(series(3, true, json!(f3), nonce), &creator);
    }
    assert_eq!(ch.kept(&f3).unwrap().0["uses"], 3);
    ch.json(series(3, false, json!(f3), 7), &creator);
    assert_eq!(ch.info(&s3[0].0)["test"], false, "the 4th use counts");
    let s5 = ch.pictures(&creator, 2, 5);
    let (f5, _) = ch.json(file(5, &entries(&s5, "crate", 50)), &creator);
    for nonce in 1..5 {
        ch.json(series(5, true, json!(f5), nonce), &creator);
    }
    ch.json(series(5, false, json!(f5), 5), &creator);
    assert_eq!(ch.kept(&f5).unwrap().0["uses"], hd::FILE_USES);
    assert_eq!(ch.info(&s5[0].0)["test"], true, "a 5th use is ignored: the series stays a test");
    ch.undo();
    ch.json(series(5, false, json!(f5), 6), &creator);
    assert_eq!(ch.kept(&f5).unwrap().0["uses"], hd::FILE_USES, "undone with its block, and still at the cap");

    // ---- over 10,000 entries: not kept; 10,000: kept
    let many = |n: usize| (0..n).map(|i| json!({"id": format!("{:064x}i0", i + 1), "kind": "crate", "n": i})).collect::<Vec<_>>();
    let (f_most, _) = ch.json(file(6, &many(hd::MOST_ITEMS)), &creator);
    let (f_over, _) = ch.json(file(6, &many(hd::MOST_ITEMS + 1)), &creator);
    assert_eq!(ch.kept(&f_most).unwrap().0["count"].as_u64(), Some(hd::MOST_ITEMS as u64));
    assert!(ch.kept(&f_over).is_none(), "10,001 entries: not a listings file");
    ch.json(series(6, false, json!(f_over), 1), &creator);
    assert!(hd::game(&ch.db, p, tag).unwrap()["series"].as_array().unwrap().iter().all(|x| x["n"] != 6), "a series naming it counts for nothing");

    // ---- over 8 MB: not kept; just under, with padding: kept, and the padding isn't
    late.truncate(1);
    let mut near = entries(&late, "crate", 60);
    let base = signed_op(&file(7, &near), &creator).len();
    near[0]["pad"] = json!("x".repeat(hd::FILE_MOST - base - 200));
    let body = signed_op(&file(7, &near), &creator);
    assert!(body.len() <= hd::FILE_MOST && body.len() > hd::FILE_MOST - 400, "{}", body.len());
    let (f_near, _) = ch.inscribe("application/json", &body, &creator);
    let (h, e) = ch.kept(&f_near).expect("8 MB less a little: kept");
    assert!(h["count"] == 1 && e[0].get("pad").is_none() && e.to_string().len() < 300, "{e}");
    near[0]["pad"] = json!("x".repeat(hd::FILE_MOST - base + 10));
    let body = signed_op(&file(7, &near), &creator);
    assert!(body.len() > hd::FILE_MOST);
    let (f_big, _) = ch.inscribe("application/json", &body, &creator);
    assert!(ch.kept(&f_big).is_none(), "over 8 MB: not kept");
    // A body over the deploy limit that isn't a listings file: not read.
    let free = ch.pictures(&creator, 10, 9);
    let mut big_deploy = deploy(json!(entries(&free, "crate", 1)), 9);
    big_deploy["tag"] = json!("toobig");
    big_deploy["name"] = json!("Too Big"); // (a name of its own: a live game holds "Limits")
    let fits = big_deploy.clone();
    big_deploy["pad"] = json!("x".repeat(hd::BODY_MOST));
    let (bd, _) = ch.json(big_deploy, &creator);
    assert!(ch.kept(&bd).is_none() && ch.game("toobig").is_null(), "a deploy over 512 KB counts for nothing");
    let (fd, _) = ch.json(fits, &creator);
    assert_eq!(ch.game("toobig")["id"].as_str(), Some(fd.as_str()), "the same deploy without the padding counts");

    // ---- as an arcade that starts late: the fill agrees, file by file and use by use
    let before: Vec<_> = [&early, &early_big, &file_id, &f2, &f3, &f5, &f_most, &f_over, &f_near, &f_big].iter().map(|id| ch.kept(id)).collect();
    let game_before = ch.game(tag);
    let c = p.chain_no;
    let pre = arcade_store::KeyBuf::new().u16(c).done();
    ch.db.wstore(c).unwrap().write(|w| {
        for t in hd::TABLES {
            for (k, _) in w.scan_prefix(t, &pre)? {
                w.del(t, &k)?;
            }
        }
        Ok(())
    }).unwrap();
    let mut rounds = 0;
    while !hd::fill(&ch.db, p, 7).unwrap() {
        rounds += 1;
        assert!(rounds < 1000);
    }
    let after: Vec<_> = [&early, &early_big, &file_id, &f2, &f3, &f5, &f_most, &f_over, &f_near, &f_big].iter().map(|id| ch.kept(id)).collect();
    assert_eq!(before, after);
    assert_eq!(game_before, ch.game(tag));
    assert_eq!((state(&ch, b"fill").as_deref(), hd::filled(&ch.db, p)), (Some(&b"part"[..]), false), "a late start is in part");
}
