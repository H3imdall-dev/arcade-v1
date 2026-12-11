//! D://, the DogeFeed Protocol, read and checked here exactly as DogeFeed's indexer guide (v1) says, so that
//! DogeFeed, or anyone, can use an arcade as its D:// back end. The `dogefeed` index (arcade_ledger::dproto)
//! keeps every candidate record; this module judges each one when it is read, against every registrar known
//! now:
//!
//! * DogeFeed's own keys (`dfreg1`, built in, refreshed daily from https://dogefeed.app/.well-known/dogefeed.json);
//! * this arcade's own registrar key, from its wallet, with a kid naming the arcade (`arc-` + 20 hex of the
//!   key's hash160): every arcade is a D:// registrar of its own, published at /.well-known/dogefeed.json in
//!   DogeFeed's own format, so DogeFeed may list arcade keys if it chooses;
//! * registrars the operator adds (other arcades).
//!
//! A record is valid when the guide's checks pass with one of them: the author's signature, the registrar's
//! signature (an inscription's `att`, or a paid action's 64-byte OP_RETURN signature over the guide's digest),
//! and the fee to THAT registrar's fee address (0.1 DOGE; 90/10 for tips and reveals), plus the author payout.

use crate::node::Node;
use crate::shares::Trust;
use arcade_chain::params::{by_key, ChainParams};
use arcade_ledger::dproto as dp;
use arcade_store::KeyBuf;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAGIC: &str = "Dogecoin Signed Message:\n";
/// 0.1 DOGE: the registrar's fee on every record.
pub const FEE: u64 = 10_000_000;
/// 0.01 DOGE: Dogecoin's dust limit, the least an author payout may be.
pub const DUST: u64 = 1_000_000;
/// Records count from 6 confirmations; below that they show as pending.
pub const CONFIRMED: u32 = 6;
/// DogeFeed's registrar and fee address as its guide publishes them (refreshed from its .well-known).
const DFREG1_PUB: &str = "0393d51fc970f5b98eff5fe6e3f4758e3c76a118c23d2dc9ffee24ae9b01d3eebd";
const DFREG1_ADDR: &str = "D5n1bGXmDEkvgz6fDX1vHHtWYBwGrk5u2Q";
const DOGEFEED_FEE: &str = "D73nYZFPhhCx2JMqBqifF3BXH46Xbvk9v6";
const WELL_KNOWN: &str = "https://dogefeed.app/.well-known/dogefeed.json";
/// META: DogeFeed's .well-known as last fetched {at, doc}; the operator's added registrars; this arcade's fee address.
const META_WELL_KNOWN: &[u8] = b"dproto_well_known";
const META_ADDED: &[u8] = b"dproto_registrars";
const META_FEE_TO: &[u8] = b"dproto_fee_address";
/// This arcade's registrar key: its Dogecoin wallet key at this index (m/44'/3'/0'/0/4468527, "D//").
const OWN_INDEX: u32 = 0x0044_2f2f;

/// Op numbers (the low 4 bits of an OP_RETURN's 5th byte; the high 4 bits are the version, 1).
pub fn op_name(op: u8) -> Option<&'static str> {
    Some(match op {
        1 => "like",
        2 => "branch",
        3 => "follow",
        4 => "tip",
        5 => "reveal",
        6 => "delete",
        7 => "keyrevoke",
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Registrar {
    pub kid: String,
    pub pubkey: Vec<u8>,
    pub address: String,
    pub fee_address: String,
    pub name: String,
    /// "dogefeed", "this arcade" or "added".
    pub source: String,
}

impl Registrar {
    fn view(&self) -> Value {
        json!({"kid": self.kid, "pubkey": hex::encode(&self.pubkey), "address": self.address,
               "fee_address": self.fee_address, "name": self.name, "source": self.source})
    }
}

#[cfg(test)]
fn doge() -> &'static ChainParams {
    by_key("doge").expect("Dogecoin")
}

/// A chain D:// is written on. DogeFeed on Dogecoin is DogeFeed's own (its registrar keys from dogefeed.app count
/// here). DigiFeed on DigiByte (and its testnet) is ours (2026-12-05): the same records with map.app "digifeed" and
/// aip.alg "DGB_ECDSA", signed as DigiByte signs messages, every arcade its own registrar, the same amounts in DGB
/// (0.1 to the registrar, 1 in all for a like, branch or follow, tips 90/10).
#[derive(Debug)]
pub struct Feed {
    pub key: &'static str,
    pub name: &'static str,
    /// map.app of its records.
    pub app: &'static str,
    /// aip.alg of its records.
    pub alg: &'static str,
    /// How its chain signs a message (the author's aip.sig, a registrar's att).
    pub magic: &'static str,
    /// The coin's ticker and its chain's name, for what the arcade says.
    pub coin: &'static str,
    pub chain_name: &'static str,
    /// DogeFeed's own registrars (dogefeed.app) and its legacy v0.3 records count only on Dogecoin.
    pub dogefeed: bool,
    /// Where the operator's choices (its fee address, registrars added) are kept: Dogecoin keeps the first names.
    meta: &'static str,
}

/// A feed written by arcades on a Doginals coin: the same records, its own app, alg and message magic (so a record
/// signed for one coin is never good on another), every arcade its own registrar, DogeFeed's amounts in its coin.
const fn ours(key: &'static str, name: &'static str, app: &'static str, alg: &'static str, magic: &'static str, coin: &'static str,
              chain_name: &'static str, meta: &'static str) -> Feed {
    Feed { key, name, app, alg, magic, coin, chain_name, dogefeed: false, meta }
}

/// Every feed (2026-12-11: PepeFeed, FlopFeed, WojakFeed and ShibaFeed join; a testnet's is "<name> testnet"). The
/// magics of Flopcoin, Wojakcoin and Shibacoin are the chain's name in Core's form: only arcades sign and check these
/// records, and a distinct magic keeps a signature from counting on another coin.
pub static FEEDS: [Feed; 8] = [
    Feed { key: "doge", name: "DogeFeed", app: "dogefeed", alg: "DOGE_ECDSA", magic: MAGIC, coin: "DOGE",
           chain_name: "Dogecoin", dogefeed: true, meta: "" },
    ours("dgb", "DigiFeed", "digifeed", "DGB_ECDSA", DGB_MAGIC, "DGB", "DigiByte", ":dgb"),
    ours("dgbtest", "DigiFeed testnet", "digifeed", "DGB_ECDSA", DGB_MAGIC, "DGB", "DigiByte testnet", ":dgbtest"),
    ours("pep", "PepeFeed", "pepefeed", "PEP_ECDSA", arcade_wallet::keys::PEPECOIN_MAGIC, "PEP", "Pepecoin", ":pep"),
    ours("peptest", "PepeFeed testnet", "pepefeed", "PEP_ECDSA", arcade_wallet::keys::PEPECOIN_MAGIC, "PEP", "Pepecoin testnet", ":peptest"),
    ours("flop", "FlopFeed", "flopfeed", "FLOP_ECDSA", "Flopcoin Signed Message:\n", "FLOP", "Flopcoin", ":flop"),
    ours("wjk", "WojakFeed", "wojakfeed", "WJK_ECDSA", "Wojakcoin Signed Message:\n", "WJK", "Wojakcoin", ":wjk"),
    ours("shic", "ShibaFeed", "shibafeed", "SHIC_ECDSA", "Shibacoin Signed Message:\n", "SHIC", "Shibacoin", ":shic"),
];

const DGB_MAGIC: &str = "DigiByte Signed Message:\n";

/// The feed on a chain, if D:// is written there.
pub fn feed(key: &str) -> Option<&'static Feed> {
    FEEDS.iter().find(|f| f.key == key)
}

/// The feed a request names by `chain` (Dogecoin when it names none).
pub fn feed_of(req: &Value) -> Result<&'static Feed, String> {
    let k = req["chain"].as_str().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).unwrap_or_else(|| "doge".into());
    feed(&k).ok_or_else(|| {
        let all: Vec<String> = FEEDS.iter().map(|f| format!("{} ({})", f.name, f.key)).collect();
        format!("D:// feeds are {}; not on {k}", all.join(", "))
    })
}

impl Feed {
    pub fn params(&self) -> &'static ChainParams {
        by_key(self.key).expect("a feed's chain")
    }
    fn meta_key(&self, base: &[u8]) -> Vec<u8> {
        [base, self.meta.as_bytes()].concat()
    }
}

fn meta_get(node: &Node, k: &[u8]) -> Option<Vec<u8>> {
    node.app.store.read(|r| r.get(arcade_app::META, k)).ok().flatten()
}

fn meta_put(node: &Node, k: &[u8], v: &[u8]) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, k, v)).map_err(|e| e.to_string())
}

/// The kid naming a registrar key: "arc-" and the first 20 hex of its hash160.
pub fn kid_of(pubkey: &[u8]) -> String {
    format!("arc-{}", &hex::encode(arcade_chain::hash::hash160(pubkey))[..20])
}

/// This arcade's registrar on a feed: its key on that chain, kid and fee address (the operator's choice, else its
/// own address on that chain).
pub fn own(node: &Node, f: &Feed) -> Result<(Registrar, arcade_wallet::SecretKey), String> {
    let p = f.params();
    let (k, sk) = node.app.tag_key(p, OWN_INDEX).map_err(|e| format!("this arcade has no wallet to sign with: {e}"))?;
    let pubkey = hex::decode(&k.pubkey).map_err(|e| e.to_string())?;
    let fee = meta_get(node, &f.meta_key(META_FEE_TO)).and_then(|v| String::from_utf8(v).ok()).filter(|a| !a.is_empty())
        .or_else(|| node.app.tag_key(p, 0).ok().map(|(t, _)| t.address))
        .unwrap_or_else(|| k.address.clone());
    let r = Registrar { kid: kid_of(&pubkey), pubkey, address: k.address, fee_address: fee,
                        name: format!("arcade {}", &node.id_hex()[..16.min(node.id_hex().len())]), source: "this arcade".into() };
    Ok((r, sk))
}

/// DogeFeed's registrars: from its .well-known (fetched at most once a day, in the background), else built in.
fn dogefeed_registrars(node: &Node) -> Vec<Registrar> {
    let kept: Value = meta_get(node, META_WELL_KNOWN).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(Value::Null);
    let doc = &kept["doc"]["dproto"];
    let fee = doc["fee_address"].as_str().unwrap_or(DOGEFEED_FEE).to_string();
    let mut out: Vec<Registrar> = doc["registrar_keys"].as_array().into_iter().flatten().filter_map(|k| {
        Some(Registrar { kid: k["kid"].as_str()?.into(), pubkey: hex::decode(k["pubkey"].as_str()?).ok()?,
                         address: k["address"].as_str()?.into(), fee_address: fee.clone(), name: "DogeFeed".into(),
                         source: "dogefeed".into() })
    }).collect();
    if !out.iter().any(|r| r.kid == "dfreg1") {
        out.push(Registrar { kid: "dfreg1".into(), pubkey: hex::decode(DFREG1_PUB).unwrap(), address: DFREG1_ADDR.into(),
                             fee_address: fee, name: "DogeFeed".into(), source: "dogefeed".into() });
    }
    out
}

/// Whether the dogefeed (D://) index is on here for a feed's chain (installed with it).
pub fn on(node: &Node, f: &Feed) -> bool {
    node.extra.lock().unwrap().get(f.key).is_some_and(|r| r.indexes.iter().any(|i| i == "dogefeed"))
}

static WELL_KNOWN_TRIED: Mutex<Option<Instant>> = Mutex::new(None);

/// DogeFeed's .well-known, fetched once a day while the dogefeed index is on (its keys rotate by new kids).
pub fn run(node: std::sync::Arc<Node>) {
    let mut handles_at: HashMap<&'static str, Instant> = HashMap::new();
    loop {
        let kept: Value = meta_get(&node, META_WELL_KNOWN).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(Value::Null);
        let age = arcade_app::now().saturating_sub(kept["at"].as_u64().unwrap_or(0));
        // Handles: as soon as a feed's index is on after a start, then every half hour (one pass over the winning names).
        for f in &FEEDS {
            if on(&node, f) && handles_at.get(f.key).is_none_or(|t| t.elapsed() > Duration::from_secs(1800)) {
                refresh_handles(&node, f);
                handles_at.insert(f.key, Instant::now());
            }
        }
        if on(&node, &FEEDS[0]) && age > 86_400 && WELL_KNOWN_TRIED.lock().unwrap().is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            *WELL_KNOWN_TRIED.lock().unwrap() = Some(Instant::now());
            let got = ureq::get(WELL_KNOWN).timeout(Duration::from_secs(20)).set("user-agent", "arcade/1.0").call()
                .ok().and_then(|r| r.into_json::<Value>().ok());
            if let Some(doc) = got.filter(|d| d["dproto"]["registrar_keys"].is_array()) {
                let _ = meta_put(&node, META_WELL_KNOWN, json!({"at": arcade_app::now(), "doc": doc}).to_string().as_bytes());
            }
        }
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn added(node: &Node, f: &Feed) -> Vec<Registrar> {
    let v: Value = meta_get(node, &f.meta_key(META_ADDED)).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(json!([]));
    v.as_array().into_iter().flatten().filter_map(|k| Some(Registrar {
        kid: k["kid"].as_str()?.into(), pubkey: hex::decode(k["pubkey"].as_str()?).ok()?, address: k["address"].as_str()?.into(),
        fee_address: k["fee_address"].as_str()?.into(), name: k["name"].as_str().unwrap_or("").into(), source: "added".into(),
    })).collect()
}

/// Every registrar a record on a feed may be stamped by: DogeFeed's (on Dogecoin), this arcade's, the operator's.
pub fn registrars(node: &Node, f: &Feed) -> Vec<Registrar> {
    let mut v = if f.dogefeed { dogefeed_registrars(node) } else { Vec::new() };
    if let Ok((r, _)) = own(node, f) {
        v.push(r);
    }
    for r in added(node, f) {
        if !v.iter().any(|x| x.kid == r.kid) {
            v.push(r);
        }
    }
    v
}

// ---------------- canonical JSON and signatures ----------------

/// RFC 8785 (JCS) for the records D:// signs: keys sorted, no spaces, JSON escapes as JavaScript's.
pub fn jcs(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", Value::String((*k).clone()), jcs(&o[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(jcs).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

/// What the author signs: "D://:v1:" + JCS(the record without aip.sig and att).
pub fn signed_string(rec: &Value) -> String {
    let mut r = rec.clone();
    if let Some(o) = r.as_object_mut() {
        o.remove("att");
        if let Some(a) = o.get_mut("aip").and_then(|a| a.as_object_mut()) {
            a.remove("sig");
        }
    }
    format!("D://:v1:{}", jcs(&r))
}

/// What the registrar signs for an inscribed record: "D://-att:v1:" + sha256hex(signedString + aip.sig).
pub fn att_message(rec: &Value) -> String {
    let s = signed_string(rec) + rec["aip"]["sig"].as_str().unwrap_or("");
    format!("D://-att:v1:{}", hex::encode(arcade_chain::hash::sha256(s.as_bytes())))
}

fn verify_msg(f: &Feed, address: &str, sig: &str, message: &str) -> bool {
    arcade_wallet::keys::verifymessage(address, sig, f.magic, message)
}

/// A paid action's registrar digest (the guide, §3): sha256 of "D://-att:v1:" || op byte || full target ||
/// n inputs || their outpoints || the recipient output (not for ops 6, 7) || the registrar's fee output.
pub fn action_digest(op_byte: u8, full_target: &[u8], outpoints: &[([u8; 32], u32)], recipient: Option<(u64, &[u8])>, fee: (u64, &[u8])) -> [u8; 32] {
    let mut m = b"D://-att:v1:".to_vec();
    m.push(op_byte);
    m.extend_from_slice(full_target);
    m.push(outpoints.len() as u8);
    for (t, v) in outpoints {
        m.extend_from_slice(t);
        m.extend_from_slice(&v.to_le_bytes());
    }
    let mut out = |(value, script): (u64, &[u8])| {
        m.extend_from_slice(&value.to_le_bytes());
        arcade_chain::encode::write_varint(&mut m, script.len() as u64);
        m.extend_from_slice(script);
    };
    if let Some(r) = recipient {
        out(r);
    }
    out(fee);
    arcade_chain::hash::sha256(&m)
}

fn verify_digest(pubkey: &[u8], digest: &[u8; 32], sig64: &[u8]) -> bool {
    use arcade_wallet::secp256k1::{ecdsa::Signature, Message, PublicKey, SECP256K1};
    let (Ok(pk), Ok(sig)) = (PublicKey::from_slice(pubkey), Signature::from_compact(sig64)) else { return false };
    // libsecp256k1 accepts only low-S signatures, as the guide asks.
    SECP256K1.verify_ecdsa(&Message::from_digest(*digest), &sig, &pk).is_ok()
}

/// A registrar's 64-byte signature over a digest (low-S, r||s).
pub fn sign_digest(sk: &arcade_wallet::SecretKey, digest: &[u8; 32]) -> [u8; 64] {
    use arcade_wallet::secp256k1::{Message, SECP256K1};
    SECP256K1.sign_ecdsa(&Message::from_digest(*digest), sk).serialize_compact()
}

// ---------------- reading the index ----------------

/// The dogefeed index's rows on one feed's chain store, and that chain's tip (for confirmations).
pub struct Rows {
    store: std::sync::Arc<arcade_store::Store>,
    c: u16,
    tip: u32,
    f: &'static Feed,
}

impl Rows {
    fn new(node: &Node, f: &'static Feed) -> Self {
        let c = f.params().chain_no;
        Rows { store: node.chain.store(c), c, tip: node.chain.tip(c).ok().flatten().map(|t| t.height).unwrap_or(0), f }
    }
    #[cfg(test)]
    fn of(store: std::sync::Arc<arcade_store::Store>, tip: u32, f: &'static Feed) -> Self {
        Rows { store, c: f.params().chain_no, tip, f }
    }
    fn rec_at(&self, at: &[u8]) -> Option<Value> {
        let k = KeyBuf::new().u16(self.c).bytes(at).done();
        self.store.read(|r| r.get(dp::REC, &k)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
    }
    fn by_txid(&self, txid: &str) -> Option<Value> {
        let mut b = [0u8; 32];
        hex::decode_to_slice(txid.get(..64)?, &mut b).ok()?;
        let k = KeyBuf::new().u16(self.c).bytes(&b).done();
        let at = self.store.read(|r| r.get(dp::BY_TX, &k)).ok().flatten()?;
        self.rec_at(&at)
    }
    /// The `at` suffixes under a prefix of a list table, newest first, after a cursor.
    fn list(&self, table: &str, prefix: &[u8], after: Option<&[u8]>, n: usize) -> Vec<Vec<u8>> {
        let k = KeyBuf::new().u16(self.c).bytes(prefix).done();
        let after_k = after.map(|a| [k.as_slice(), a].concat());
        self.store.read(|r| r.scan_after(table, &k, after_k.as_deref(), n)).unwrap_or_default()
            .into_iter().map(|(key, _)| key[key.len() - 8..].to_vec()).collect()
    }
    /// Inscribed records whose txid starts with these 10 bytes, oldest first.
    fn posts_with_prefix(&self, prefix10: &[u8]) -> Vec<Value> {
        let k = KeyBuf::new().u16(self.c).bytes(prefix10).done();
        let mut v: Vec<Value> = self.store.read(|r| r.scan_prefix_limit(dp::BY_TX, &k, 16)).unwrap_or_default()
            .into_iter().filter_map(|(_, at)| self.rec_at(&at)).filter(|r| r["k"] != "act").collect();
        v.sort_by_key(|r| (r["h"].as_u64(), r["pos"].as_u64()));
        v
    }
    fn tip(&self) -> u32 {
        self.tip
    }
}

fn out_addr(o: &Value) -> Option<&str> {
    o["a"].as_str()
}
fn out_value(o: &Value) -> u64 {
    o["v"].as_u64().unwrap_or(0)
}
fn out_script(o: &Value) -> Vec<u8> {
    hex::decode(o["s"].as_str().unwrap_or("")).unwrap_or_default()
}
fn earlier(a: &Value, b: &Value) -> bool {
    (a["h"].as_u64(), a["pos"].as_u64()) < (b["h"].as_u64(), b["pos"].as_u64())
}

/// One record judged: the guide's event fields plus what an explorer shows, `valid` and, when not, `reason`.
pub fn judge(node: &Node, f: &'static Feed, rec: &Value) -> Value {
    static CACHE: Mutex<Option<HashMap<String, (Instant, Value)>>> = Mutex::new(None);
    let txid = format!("{}:{}", f.key, rec["txid"].as_str().unwrap_or(""));
    if let Some((t, v)) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&txid) {
        if t.elapsed() < Duration::from_secs(120) {
            let mut v = v.clone();
            confirmations(node, f, &mut v);
            return v;
        }
    }
    let rows = Rows::new(node, f);
    let mut ev = judge_with(&rows, &registrars(node, f), rec);
    let mut c = CACHE.lock().unwrap();
    let m = c.get_or_insert_with(HashMap::new);
    if m.len() > 20_000 {
        m.clear();
    }
    m.insert(txid, (Instant::now(), ev.clone()));
    drop(c);
    confirmations(node, f, &mut ev);
    ev
}

/// One record judged against these registrars (no confirmations yet).
pub fn judge_with(rows: &Rows, regs: &[Registrar], rec: &Value) -> Value {
    let mut ev = if rec["k"] == "act" { judge_action(rows, regs, rec) } else { judge_inscribed(rows, regs, rec) };
    ev["txid"] = rec["txid"].clone();
    ev["height"] = rec["h"].clone();
    ev["position"] = rec["pos"].clone();
    ev
}

fn confirmations(node: &Node, f: &Feed, ev: &mut Value) {
    let tip = node.chain.tip(f.params().chain_no).ok().flatten().map(|t| t.height).unwrap_or(0);
    let n = (tip + 1).saturating_sub(ev["height"].as_u64().unwrap_or(u64::MAX).min(u32::MAX as u64) as u32);
    ev["confirmations"] = json!(n);
    ev["status"] = json!(if n >= CONFIRMED { "confirmed" } else { "pending" });
}

fn bad(mut ev: Value, why: impl Into<String>) -> Value {
    ev["valid"] = json!(false);
    ev["reason"] = json!(why.into());
    ev
}

/// The account an author acts for: the main wallet that linked this key (keylink, before `at`, not revoked
/// since, `op` among its ops), else the author itself.
fn account_of(rows: &Rows, regs: &[Registrar], author: &str, op: &str, at: &Value) -> String {
    let Some(t) = dp::h160_target(author) else { return author.into() };
    let prefix = [&[b'k'][..], &t[..]].concat();
    for a in rows.list(dp::BY_TARGET, &prefix, None, 50) {
        let Some(link) = rows.rec_at(&a) else { continue };
        if !earlier(&link, at) || link["body"]["map"]["key"] != author {
            continue;
        }
        let j = judge_inscribed(rows, regs, &link);
        if j["valid"] != true || !link["body"]["map"]["ops"].as_array().is_some_and(|o| o.iter().any(|x| x == op)) {
            continue;
        }
        let account = j["author"].as_str().unwrap_or(author).to_string();
        // Revoked by the account (op 7 targeting this key) before `at`?
        let revoked = rows.list(dp::BY_TARGET, &[&[b'a'][..], &t[..]].concat(), None, 200).into_iter().filter_map(|x| rows.rec_at(&x))
            .any(|r| r["k"] == "act" && earlier(&r, at) && earlier(&link, &r)
                 && hex::decode(r["data"].as_str().unwrap_or("")).ok().and_then(|d| d.get(4).copied()) == Some(0x17)
                 && r["in_addrs"][0] == account.as_str());
        if !revoked {
            return account;
        }
    }
    author.into()
}

fn judge_inscribed(rows: &Rows, regs: &[Registrar], rec: &Value) -> Value {
    let body = &rec["body"];
    let txid = rec["txid"].as_str().unwrap_or("");
    let legacy = rec["k"] == "legacy";
    let map = &body["map"];
    let ty = if legacy {
        match (body["op"].as_str(), body["target"]["type"].as_str()) {
            (Some("TIP"), _) => "tip",
            (Some("REVEAL"), Some("follow")) => "follow",
            (Some("REVEAL"), _) => "reveal",
            _ => "unknown",
        }
    } else {
        map["type"].as_str().unwrap_or("")
    };
    let author = if legacy { body["a"].as_str() } else { body["aip"]["addr"].as_str() }.unwrap_or("").to_string();
    let id = format!("{txid}i0");
    let mut ev = json!({
        "id": id, "inscription": id, "type": ty, "kind": "inscription", "legacy": legacy, "author": author,
        "account": author, "ts": map["ts"].clone(), "owner": rec["owner"].clone(), "bytes": rec["bytes"].clone(),
        "record": body.clone(), "valid": true,
    });
    if !legacy {
        ev["text"] = body["b"]["text"].clone();
        // Inscription ids only: the record is anyone's, and pages put each entry in a /content/ address.
        ev["media"] = json!(body["b"]["media"].as_array().map(|m| m.iter().filter_map(|x| x.as_str().filter(|s| dp::parse_iid(s).is_some())).collect::<Vec<_>>()).unwrap_or_default());
        ev["tags"] = map["tags"].clone();
        ev["mentions"] = map["mentions"].clone();
    }
    let target = map["reply"].as_str().or(map["quote"].as_str()).or(map["ref"].as_str()).map(String::from)
        .or_else(|| map["pay"].as_str().map(String::from)).or_else(|| map["key"].as_str().map(String::from));
    ev["target"] = json!(target);
    let f = rows.f;
    if legacy && !f.dogefeed {
        return bad(ev, format!("a v0.3 record is DogeFeed's, on Dogecoin; not {}", f.name));
    }
    if legacy {
        // v0.3: "dogefeed:v2:" + op + ":" + JCS(record without sig/att), attested "dogefeed-att:v2:" + sha256hex(signed + sig).
        let mut r = body.clone();
        if let Some(o) = r.as_object_mut() {
            o.remove("sig");
            o.remove("att");
        }
        let signed = format!("dogefeed:v2:{}:{}", body["op"].as_str().unwrap_or(""), jcs(&r));
        let sig = body["sig"].as_str().unwrap_or("");
        if !verify_msg(f, &author, sig, &signed) {
            return bad(ev, "the author's signature does not verify");
        }
        let msg = format!("dogefeed-att:v2:{}", hex::encode(arcade_chain::hash::sha256((signed + sig).as_bytes())));
        let kid = body["att"]["kid"].as_str().unwrap_or("");
        match regs.iter().find(|r| r.kid == kid && verify_msg(f, &r.address, body["att"]["sig"].as_str().unwrap_or(""), &msg)) {
            Some(r) => ev["registrar"] = r.view(),
            None => return bad(ev, "no known registrar attests it"),
        }
        return ev;
    }
    // 1. Shape.
    if map["app"] != f.app {
        return bad(ev, format!("map.app is not \"{}\"", f.app));
    }
    if !["post", "comment", "quote", "edit", "keylink"].contains(&ty) {
        return bad(ev, "map.type is not a D:// inscription type");
    }
    if body["aip"]["alg"] != f.alg {
        return bad(ev, format!("aip.alg is not {}", f.alg));
    }
    // 2. The author's signature.
    if !verify_msg(f, &author, body["aip"]["sig"].as_str().unwrap_or(""), &signed_string(body)) {
        return bad(ev, "the author's signature does not verify");
    }
    // 3. The registrar's signature.
    let kid = body["att"]["kid"].as_str().unwrap_or("");
    let msg = att_message(body);
    let Some(reg) = regs.iter().find(|r| r.kid == kid && verify_msg(f, &r.address, body["att"]["sig"].as_str().unwrap_or(""), &msg)) else {
        return bad(ev, if kid.is_empty() { "no registrar stamp (att)".to_string() } else { format!("no known registrar {kid} attests it") });
    };
    ev["registrar"] = reg.view();
    // 4. The registrar's fee in the reveal.
    let outs = rec["outs"].as_array().cloned().unwrap_or_default();
    let fee = outs.iter().filter(|o| out_addr(o) == Some(reg.fee_address.as_str())).map(out_value).sum::<u64>();
    ev["fee"] = json!(fee);
    if fee < FEE {
        return bad(ev, format!("the reveal does not pay 0.1 {} to {}'s fee address", f.coin, reg.name));
    }
    // 5. The author payout for a comment or a quote.
    if ty == "comment" || ty == "quote" {
        let parent = map[if ty == "comment" { "reply" } else { "quote" }].as_str();
        let to = match (parent, map["pay"].as_str()) {
            (Some(p), _) => parent_author(rows, p),
            (None, Some(a)) => Some(a.to_string()),
            _ => None,
        };
        let Some(to) = to else { return bad(ev, format!("{ty} needs map.{} or map.pay", if ty == "comment" { "reply" } else { "quote" })) };
        let paid = outs.iter().filter(|o| out_addr(o) == Some(to.as_str())).map(out_value).sum::<u64>();
        ev["recipient"] = json!(to);
        ev["amount"] = json!(paid);
        if paid < DUST {
            return bad(ev, format!("the parent's author is not paid (at least 0.01 {})", f.coin));
        }
    }
    // An edit counts only from the original's author (or a key linked to it).
    if ty == "edit" {
        let orig = map["ref"].as_str().and_then(|r| parent_author(rows, r));
        let acct = account_of(rows, regs, &author, "post", rec);
        if orig.as_deref() != Some(author.as_str()) && orig.as_deref() != Some(acct.as_str()) {
            return bad(ev, "an edit by someone other than the post's author");
        }
    }
    // 6. Who it was sent to: the author, or a key linked to it.
    let op = if ty == "edit" || ty == "keylink" { "post" } else { ty };
    let acct = account_of(rows, regs, &author, op, rec);
    ev["account"] = json!(acct);
    ev["owner_ok"] = json!(rec["owner"].as_str() == Some(author.as_str()) || rec["owner"].as_str() == Some(acct.as_str()));
    ev
}

/// The author of an inscribed record named by its inscription id.
fn parent_author(rows: &Rows, iid: &str) -> Option<String> {
    let (t, i) = dp::parse_iid(iid)?;
    if i != 0 {
        return None;
    }
    let r = rows.by_txid(&hex::encode(t))?;
    r["body"]["aip"]["addr"].as_str().or(r["body"]["a"].as_str()).map(String::from)
}

fn judge_action(rows: &Rows, regs: &[Registrar], rec: &Value) -> Value {
    let data = hex::decode(rec["data"].as_str().unwrap_or("")).unwrap_or_default();
    let mut ev = json!({"kind": "action", "legacy": false, "valid": true});
    if data.len() != 80 {
        return bad(ev, "not an 80-byte D:// record");
    }
    let (ver, op) = (data[4] >> 4, data[4] & 0x0f);
    let ty = op_name(op).unwrap_or("reserved");
    ev["type"] = json!(ty);
    ev["id"] = rec["txid"].clone();
    if rec["returns"].as_u64() != Some(1) {
        return bad(ev, "more than one OP_RETURN");
    }
    if ver != 1 || op_name(op).is_none() {
        return bad(ev, format!("unknown version {ver} or op {op}"));
    }
    // 2. The author: input 0's address, every input from it.
    let ins = rec["in_addrs"].as_array().cloned().unwrap_or_default();
    let author = ins.first().and_then(|a| a.as_str()).unwrap_or("").to_string();
    ev["author"] = json!(author);
    ev["account"] = json!(author);
    if author.is_empty() || ins.iter().any(|a| a.as_str() != Some(author.as_str())) {
        return bad(ev, "its inputs are not all from one address");
    }
    let t11 = &data[5..16];
    let sig = &data[16..80];
    let outs = rec["outs"].as_array().cloned().unwrap_or_default();
    let outpoints: Vec<([u8; 32], u32)> = rec["ins"].as_array().into_iter().flatten().filter_map(|i| {
        let mut b = [0u8; 32];
        hex::decode_to_slice(i["t"].as_str()?, &mut b).ok()?;
        Some((b, i["v"].as_u64()? as u32))
    }).collect();
    // 3. The target: a post (earliest inscription with that txid prefix and index), an address, or a linked key.
    let mut candidates: Vec<(Vec<u8>, Option<String>, String)> = Vec::new(); // (full target, post id, paid address)
    match op {
        1 | 2 | 4 | 5 | 6 => {
            for p in rows.posts_with_prefix(&t11[..10]) {
                // The earliest matching inscription mined no later than the action's block. Inside that block the order
                // doesn't matter: an action spends nothing of the post, so a miner may place it first (DogeFeed counts those).
                if t11[10] != 0 || p["h"].as_u64() > rec["h"].as_u64()
                    || !matches!(p["body"]["map"]["type"].as_str(), Some("post" | "comment" | "quote")) {
                    continue;
                }
                let tid = p["txid"].as_str().unwrap_or("").to_string();
                let mut full = hex::decode(&tid).unwrap_or_default();
                full.reverse();
                full.extend_from_slice(&0u32.to_le_bytes());
                let to = p["body"]["aip"]["addr"].as_str().unwrap_or("").to_string();
                candidates.push((full, Some(format!("{tid}i0")), to));
            }
            if candidates.is_empty() {
                ev["target"] = json!(format!("{}…i{}", hex::encode(&t11[..10]), t11[10]));
                return bad(ev, if t11[10] != 0 {
                    format!("its target is not an inscribed D:// post (a post {} keeps off chain can't be checked here)", rows.f.name)
                } else {
                    "its target is not a D:// post here".to_string()
                });
            }
        }
        3 => {
            for o in &outs {
                if let Some(a) = out_addr(o) {
                    if let Some((_, h)) = arcade_ledger::address::decode_base58check(a) {
                        if h.get(..11) == Some(t11) {
                            candidates.push((h, None, a.to_string()));
                            break;
                        }
                    }
                }
            }
            if candidates.is_empty() {
                return bad(ev, "no output pays the followed address");
            }
        }
        _ => {
            // keyrevoke: a key this author linked.
            for a in rows.list(dp::BY_TARGET, &[&[b'k'][..], t11].concat(), None, 20) {
                if let Some(l) = rows.rec_at(&a) {
                    if l["body"]["aip"]["addr"] == author.as_str() {
                        if let Some((_, h)) = l["body"]["map"]["key"].as_str().and_then(arcade_ledger::address::decode_base58check) {
                            candidates.push((h, None, l["body"]["map"]["key"].as_str().unwrap_or("").into()));
                            break;
                        }
                    }
                }
            }
            if candidates.is_empty() {
                return bad(ev, "it revokes no key this author linked");
            }
        }
    }
    // 4-6. The outputs, their amounts, and the registrar's signature: the first candidate that verifies.
    let mut why = String::from("no known registrar signed it");
    for (full, post, to) in &candidates {
        ev["target"] = json!(post.clone().unwrap_or_else(|| to.clone()));
        if op == 6 && to != &author {
            why = "a delete of someone else's post".into();
            continue;
        }
        let recipient = if matches!(op, 6 | 7) { None } else { outs.iter().find(|o| out_addr(o) == Some(to.as_str())) };
        if !matches!(op, 6 | 7) && recipient.is_none() {
            why = "no output pays the author".into();
            continue;
        }
        for reg in regs {
            let Some(fee_o) = outs.iter().find(|o| out_addr(o) == Some(reg.fee_address.as_str())) else { continue };
            let fee = out_value(fee_o);
            let amount = recipient.map(out_value).unwrap_or(0);
            let amounts_ok = match op {
                1..=3 => fee >= FEE && amount >= DUST,
                4 | 5 => fee * 9 >= amount.saturating_sub(1) && fee * 9 <= amount + 1 && amount > 0,
                _ => fee >= FEE,
            };
            let rs = recipient.map(out_script);
            let digest = action_digest(data[4], full, &outpoints, recipient.map(|o| out_value(o)).zip(rs.as_deref()), (fee, &out_script(fee_o)));
            if !verify_digest(&reg.pubkey, &digest, sig) {
                continue;
            }
            ev["registrar"] = reg.view();
            ev["fee"] = json!(fee);
            ev["amount"] = json!(amount);
            ev["recipient"] = json!(if matches!(op, 6 | 7) { Value::Null } else { json!(to) });
            if !amounts_ok {
                let coin = rows.f.coin;
                return bad(ev, match op {
                    4 | 5 => "the split is not 90% to the author and 10% to the registrar".to_string(),
                    1..=3 => format!("it does not pay the registrar 0.1 {coin} and the author at least 0.01"),
                    _ => format!("it does not pay the registrar 0.1 {coin}"),
                });
            }
            let acct = account_of(rows, regs, &author, ty, rec);
            ev["account"] = json!(acct);
            if op == 6 && to != &acct && to != &author {
                return bad(ev, "a delete of someone else's post");
            }
            return ev;
        }
    }
    bad(ev, why)
}

// ---------------- handles ----------------

/// Every winning `.dogefeed` name (the names index's "spec" reading: the earliest valid name inscription wins) by
/// its holder now, read in one pass in the background ([`refresh_handles`]); lookups only read this map.
static HANDLES: Mutex<Option<HashMap<&'static str, HashMap<String, Vec<String>>>>> = Mutex::new(None);

/// One pass over a feed's chain's names index's winning claims: its handle names (`.dogefeed` on Dogecoin,
/// `.digifeed` on DigiByte) and who holds each now.
pub fn refresh_handles(node: &Node, f: &'static Feed) {
    let p = f.params();
    let c = p.chain_no;
    let suffix = format!(".{}", f.app);
    let mut wins: Vec<(String, String)> = Vec::new();
    let prefix = KeyBuf::new().u16(c).u8(0).done(); // reading 0: "spec"
    let _ = node.chain.store(c).read(|r| r.for_each_prefix(arcade_ledger::names::WIN, &prefix, |k, v| {
        if let Ok(name) = std::str::from_utf8(&k[prefix.len()..]) {
            if name.ends_with(&suffix) && name.len() > suffix.len() && v.len() == 44 {
                wins.push((name.to_string(), arcade_ledger::ord::iid_str(&v[8..])));
            }
        }
        Ok(true)
    }));
    let mut by_holder: HashMap<String, Vec<String>> = HashMap::new();
    for (name, iid) in wins {
        if let Some(owner) = arcade_ledger::ord::inscription(&node.chain, p, &iid).and_then(|m| m["owner"].as_str().map(String::from)) {
            by_holder.entry(owner).or_default().push(name);
        }
    }
    HANDLES.lock().unwrap().get_or_insert_with(HashMap::new).insert(f.key, by_holder);
}

/// An address's DogeFeed handle as the chain says it: the one winning `.dogefeed` name it holds. An address holding
/// several (a wallet keeping names for others) names none: nothing on chain says which is its own. Handles DogeFeed
/// keeps off chain aren't known here. Needs the ord and names indexes on Dogecoin; the map is rebuilt every half hour.
pub fn handle_of(_node: &Node, address: &str) -> Option<String> {
    handle_in(&FEEDS[0], address)
}

/// An address's handle on a feed (its one winning `.dogefeed` / `.digifeed` name).
pub fn handle_in(f: &Feed, address: &str) -> Option<String> {
    one_name(HANDLES.lock().unwrap().as_ref()?.get(f.key)?, address)
}

/// DogeFeed names holding `q`, with their holder's Dogecoin address (each holder's one name, as [`handle_of`]).
pub fn handles_matching(q: &str, most: usize) -> Vec<(String, String)> {
    let g = HANDLES.lock().unwrap();
    let Some(map) = g.as_ref().and_then(|m| m.get("doge")) else { return Vec::new() };
    map.iter().filter_map(|(a, names)| match names.as_slice() {
        [one] if one.contains(q) => Some((a.clone(), one.clone())),
        _ => None,
    }).take(most).collect()
}

/// The handle rule: exactly one winning name held.
fn one_name(by_holder: &HashMap<String, Vec<String>>, address: &str) -> Option<String> {
    match by_holder.get(address).map(|v| v.as_slice()) {
        Some([one]) => Some(one.clone()),
        _ => None,
    }
}

/// Handles beside the addresses a record names (author, account, recipient, a followed target).
fn with_handles(f: &Feed, ev: &mut Value) {
    for (k, h) in [("author", "handle"), ("account", "account_handle"), ("recipient", "recipient_handle")] {
        if let Some(a) = ev[k].as_str().map(String::from) {
            ev[h] = json!(handle_in(f, &a));
        }
    }
    if ev["type"] == "follow" {
        if let Some(a) = ev["target"].as_str().map(String::from) {
            ev["target_handle"] = json!(handle_in(f, &a));
        }
    }
}

// ---------------- the reads ----------------

fn types_of(req: &Value) -> Option<Vec<String>> {
    let t = req["type"].as_str().or(req["types"].as_str())?;
    Some(t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
}

fn cursor_of(req: &Value) -> Option<Vec<u8>> {
    let (h, p) = req["cursor"].as_str()?.split_once(':')?;
    Some(dp::at(h.parse().ok()?, p.parse().ok()?).to_vec())
}

fn page(node: &Node, rows: &Rows, table: &str, prefix: &[u8], req: &Value, keep: impl Fn(&Value) -> bool) -> Value {
    let want = types_of(req);
    let limit = req["limit"].as_u64().or(req["n"].as_u64()).unwrap_or(50).clamp(1, 200) as usize;
    let all = req["include_invalid"] == true;
    let mut after = cursor_of(req);
    let mut items = Vec::new();
    let mut scanned = 0;
    let mut next = None;
    'outer: while scanned < 5000 {
        let ats = rows.list(table, prefix, after.as_deref(), 200);
        if ats.is_empty() {
            break;
        }
        for a in ats {
            scanned += 1;
            after = Some(a.clone());
            let Some(rec) = rows.rec_at(&a) else { continue };
            let ev = judge(node, rows.f, &rec);
            if (all || ev["valid"] == true) && want.as_ref().is_none_or(|w| w.iter().any(|t| ev["type"] == t.as_str())) && keep(&ev) {
                let mut ev = ev;
                with_handles(rows.f, &mut ev);
                items.push(ev);
                if items.len() >= limit {
                    next = dp::at_of(&a).map(|(h, p)| format!("{h}:{p}"));
                    break 'outer;
                }
            }
        }
    }
    if items.len() < limit && scanned >= 5000 {
        next = after.as_deref().and_then(dp::at_of).map(|(h, p)| format!("{h}:{p}"));
    }
    json!({"items": items, "next": next, "tip": rows.tip()})
}

/// Counts for one inscription (the guide's per-inscription model), from everything that targets it.
fn counts(node: &Node, rows: &Rows, iid: &str) -> Value {
    let Some((t, i)) = dp::parse_iid(iid) else { return Value::Null };
    let prefix = [&[b'p'][..], &dp::post_target(&t, i)[..]].concat();
    let mut c = json!({"likes": 0, "branches": 0, "quotes": 0, "comments": 0, "tips": {"n": 0, "doge": "0", "coins": "0"},
                       "reveals": {"n": 0, "doge": "0", "coins": "0"}});
    let (mut tip_k, mut rev_k) = (0u64, 0u64);
    let mut deleted = false;
    let mut latest_edit: Option<Value> = None;
    let mut liked: std::collections::BTreeSet<(String, String)> = Default::default();
    let mut ats = rows.list(dp::BY_TARGET, &prefix, None, 5000);
    ats.reverse(); // oldest first
    for a in ats {
        let Some(rec) = rows.rec_at(&a) else { continue };
        let ev = judge(node, rows.f, &rec);
        if ev["valid"] != true || ev["target"].as_str() != Some(iid) {
            continue;
        }
        let ty = ev["type"].as_str().unwrap_or("").to_string();
        let who = ev["account"].as_str().unwrap_or("").to_string();
        match ty.as_str() {
            "like" | "branch" => {
                // Each like is an event; one account's likes show once.
                if liked.insert((ty.clone(), who)) {
                    let k = if ty == "like" { "likes" } else { "branches" };
                    c[k] = json!(c[k].as_u64().unwrap_or(0) + 1);
                }
            }
            "comment" => c["comments"] = json!(c["comments"].as_u64().unwrap_or(0) + 1),
            "quote" => c["quotes"] = json!(c["quotes"].as_u64().unwrap_or(0) + 1),
            "tip" => {
                c["tips"]["n"] = json!(c["tips"]["n"].as_u64().unwrap_or(0) + 1);
                tip_k += ev["amount"].as_u64().unwrap_or(0);
            }
            "reveal" => {
                c["reveals"]["n"] = json!(c["reveals"]["n"].as_u64().unwrap_or(0) + 1);
                rev_k += ev["amount"].as_u64().unwrap_or(0);
            }
            "delete" => deleted = true,
            "edit" => latest_edit = Some(ev["id"].clone()),
            _ => {}
        }
    }
    // "doge" as DogeFeed's readers name it; "coins" on every feed (DGB on DigiFeed).
    for (k, n) in [("tips", tip_k), ("reveals", rev_k)] {
        c[k]["doge"] = json!(koinu(n));
        c[k]["coins"] = json!(koinu(n));
    }
    json!({"counts": c, "deleted": deleted, "latestEdit": latest_edit})
}

fn koinu(k: u64) -> String {
    let s = format!("{}.{:08}", k / 100_000_000, k % 100_000_000);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The Explorer's reads (explorer.dogefeed*) on a feed's chain (Dogecoin or DigiByte) with the dogefeed index on.
pub fn answer(node: &Node, f: &'static Feed, cmd: &str, req: &Value) -> Result<Value, String> {
    let rows = Rows::new(node, f);
    match cmd {
        "explorer.dogefeed_keys" => {
            let regs = registrars(node, f);
            Ok(json!({"registrars": regs.iter().map(Registrar::view).collect::<Vec<_>>(), "fee": koinu(FEE),
                      "confirmations": CONFIRMED, "feed": f.name, "app": f.app, "coin": f.coin}))
        }
        "explorer.dogefeed" => {
            let mut v = page(node, &rows, dp::REC, &[], req, |_| true);
            for it in v["items"].as_array_mut().into_iter().flatten() {
                if it["kind"] == "inscription" && it["valid"] == true && matches!(it["type"].as_str(), Some("post" | "comment" | "quote")) {
                    let id = it["id"].as_str().unwrap_or("").to_string();
                    let c = counts(node, &rows, &id);
                    it["counts"] = c["counts"].clone();
                    it["deleted"] = c["deleted"].clone();
                    it["latestEdit"] = c["latestEdit"].clone();
                }
            }
            Ok(v)
        }
        "explorer.dogefeed_tx" => {
            let txid = req["txid"].as_str().ok_or("give a txid")?.trim().to_lowercase();
            let rec = rows.by_txid(&txid).ok_or("that transaction holds no D:// record")?;
            let mut v = judge(node, f, &rec);
            with_handles(f, &mut v);
            Ok(v)
        }
        "explorer.dogefeed_inscription" => {
            let id = req["id"].as_str().ok_or("give an inscription id")?.trim().to_lowercase();
            let (t, _) = dp::parse_iid(&id).ok_or("that is no inscription id")?;
            let rec = rows.by_txid(&hex::encode(t)).ok_or("that inscription is no D:// record")?;
            let mut v = judge(node, f, &rec);
            with_handles(f, &mut v);
            let c = counts(node, &rows, &id);
            v["counts"] = c["counts"].clone();
            v["deleted"] = c["deleted"].clone();
            v["latestEdit"] = c["latestEdit"].clone();
            if req["activity"] == true || req["type"].is_string() {
                let (t, i) = dp::parse_iid(&id).unwrap();
                let prefix = [&[b'p'][..], &dp::post_target(&t, i)[..]].concat();
                let idc = id.clone();
                v["activity"] = page(node, &rows, dp::BY_TARGET, &prefix, req, move |e| e["target"].as_str() == Some(idc.as_str()));
            }
            Ok(v)
        }
        "explorer.dogefeed_address" => {
            let a = req["address"].as_str().ok_or("give an address")?.trim().to_string();
            let dir = req["direction"].as_str().unwrap_or("out");
            let table = if dir == "in" { dp::BY_PAID } else { dp::BY_AUTHOR };
            let prefix = KeyBuf::new().var(a.as_bytes()).done();
            let mut v = json!({"address": a, "handle": handle_in(f, &a)});
            if req["counts"] != false {
                v["counts"] = address_counts(node, &rows, &a);
            }
            let ac = a.clone();
            let keep = move |e: &Value| if dir == "in" { e["author"].as_str() != Some(ac.as_str()) } else { true };
            v["activity"] = page(node, &rows, table, &prefix, req, keep);
            Ok(v)
        }
        _ => Err(format!("unknown command {cmd}")),
    }
}

/// The guide's per-address model: what an address wrote and received, its follows and linked keys.
fn address_counts(node: &Node, rows: &Rows, a: &str) -> Value {
    let mut c: Map<String, Value> = Map::new();
    let bump = |c: &mut Map<String, Value>, k: &str, by: u64| {
        let n = c.get(k).and_then(|v| v.as_u64()).unwrap_or(0) + by;
        c.insert(k.into(), json!(n));
    };
    let mut followers: std::collections::BTreeSet<String> = Default::default();
    let mut following: std::collections::BTreeSet<String> = Default::default();
    let mut keys: Vec<Value> = Vec::new();
    let prefix = KeyBuf::new().var(a.as_bytes()).done();
    for at in rows.list(dp::BY_AUTHOR, &prefix, None, 5000) {
        let Some(rec) = rows.rec_at(&at) else { continue };
        let ev = judge(node, rows.f, &rec);
        if ev["valid"] != true {
            continue;
        }
        match ev["type"].as_str().unwrap_or("") {
            "post" => bump(&mut c, "posts", 1),
            "comment" => bump(&mut c, "comments", 1),
            "quote" => bump(&mut c, "quotes", 1),
            "like" => bump(&mut c, "likes_given", 1),
            "branch" => bump(&mut c, "branches_given", 1),
            "follow" => { following.insert(ev["target"].as_str().unwrap_or("").into()); }
            "tip" => bump(&mut c, "tips_sent_koinu", ev["amount"].as_u64().unwrap_or(0)),
            "keylink" => keys.push(json!({"key": ev["target"], "label": ev["record"]["map"]["label"], "ops": ev["record"]["map"]["ops"], "inscription": ev["id"]})),
            _ => {}
        }
    }
    for at in rows.list(dp::BY_PAID, &prefix, None, 5000) {
        let Some(rec) = rows.rec_at(&at) else { continue };
        let ev = judge(node, rows.f, &rec);
        if ev["valid"] != true || ev["recipient"].as_str() != Some(a) {
            continue;
        }
        match ev["type"].as_str().unwrap_or("") {
            "like" => bump(&mut c, "likes_received", 1),
            "branch" => bump(&mut c, "branches_received", 1),
            "follow" => { followers.insert(ev["account"].as_str().unwrap_or("").into()); }
            "tip" => bump(&mut c, "tips_received_koinu", ev["amount"].as_u64().unwrap_or(0)),
            _ => {}
        }
    }
    c.insert("followers".into(), json!(followers.len()));
    c.insert("following".into(), json!(following.len()));
    for (k, d) in [("tips_sent_koinu", "tips_sent"), ("tips_received_koinu", "tips_received")] {
        let n = c.remove(k).and_then(|v| v.as_u64()).unwrap_or(0);
        c.insert(d.into(), json!(koinu(n)));
    }
    c.insert("linked_keys".into(), json!(keys));
    Value::Object(c)
}

/// /.well-known/dogefeed.json (DogeFeed's own format) or /.well-known/digifeed.json for this arcade: its registrar
/// key and fee address on that feed (DigiFeed's also names its testnet registrar).
pub fn well_known(node: &Node, f: &Feed) -> Value {
    let doc = |f: &Feed| {
        let me = own(node, f).ok().map(|(r, _)| r);
        json!({
            "protocol": "D://", "version": 1, "app": f.app, "chain": f.key,
            "registrar_keys": me.iter().map(|r| json!({"kid": r.kid, "pubkey": hex::encode(&r.pubkey), "address": r.address})).collect::<Vec<_>>(),
            "fee_address": me.as_ref().map(|r| r.fee_address.clone()),
        })
    };
    let name = own(node, f).ok().map(|(r, _)| r.name);
    if f.dogefeed {
        let mut d = doc(f);
        if let Some(o) = d.as_object_mut() {
            o.remove("chain");
        }
        return json!({
            "protocol": "dogefeed", "version": 2, "ops": ["TIP", "REVEAL"], "attestation_keys": [],
            "dproto": d,
            "arcade": {"node": node.id_hex(), "name": name},
        });
    }
    json!({
        "protocol": "digifeed", "dproto": doc(f),
        "testnet": FEEDS.iter().find(|t| t.key == "dgbtest").map(doc),
        "arcade": {"node": node.id_hex(), "name": name},
    })
}

/// `dogefeed.registrar {chain?, fee_address?}` (admin): this arcade's registrar on a feed, and where its fees go.
pub fn registrar(node: &Node, req: &Value) -> Result<Value, String> {
    let f = feed_of(req)?;
    if let Some(a) = req["fee_address"].as_str() {
        let a = a.trim();
        if !a.is_empty() && arcade_ledger::address::script_for_address(f.params(), a).is_none() {
            return Err(format!("{a} is not a {} address", f.chain_name));
        }
        meta_put(node, &f.meta_key(META_FEE_TO), a.as_bytes())?;
    }
    Ok(own(node, f)?.0.view())
}

/// `dogefeed.registrars_add {kid, pubkey, address, fee_address, name?}` / `dogefeed.registrars_remove {kid}` (admin):
/// other registrars (arcades) whose stamps count here.
pub fn registrars_edit(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    let f = feed_of(req)?;
    let mut list: Vec<Value> = meta_get(node, &f.meta_key(META_ADDED)).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default();
    let kid = req["kid"].as_str().ok_or("name the registrar's kid")?.trim().to_string();
    list.retain(|r| r["kid"] != kid.as_str());
    if cmd == "dogefeed.registrars_add" {
        let pubkey = hex::decode(req["pubkey"].as_str().ok_or("give its pubkey (hex)")?.trim()).map_err(|_| "its pubkey is hex")?;
        arcade_wallet::secp256k1::PublicKey::from_slice(&pubkey).map_err(|_| "that is not a public key")?;
        let addr = req["address"].as_str().ok_or("give its address")?.trim();
        let h = arcade_ledger::address::decode_base58check(addr).map(|(_, h)| h);
        if h.as_deref() != Some(&arcade_chain::hash::hash160(&pubkey)[..]) {
            return Err("that address is not the pubkey's".into());
        }
        let fee = req["fee_address"].as_str().ok_or("give its fee address")?.trim();
        if arcade_ledger::address::script_for_address(f.params(), fee).is_none() {
            return Err(format!("{fee} is not a {} address", f.chain_name));
        }
        if kid.is_empty() || kid.len() > 32 {
            return Err("a kid is 1 to 32 characters".into());
        }
        list.push(json!({"kid": kid, "pubkey": hex::encode(&pubkey), "address": addr, "fee_address": fee,
                         "name": req["name"].as_str().unwrap_or("")}));
    }
    meta_put(node, &f.meta_key(META_ADDED), Value::Array(list).to_string().as_bytes())?;
    Ok(json!({"registrars": registrars(node, f).iter().map(Registrar::view).collect::<Vec<_>>()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_author_independent_arcades_name() {
        let n = |a: &str, by: &str| (a.to_string(), by.to_string());
        // Nobody answered: not found.
        assert_eq!(author_verdict(&[]).unwrap(), None);
        // One arcade: yellow (paid, with a caution).
        assert_eq!(author_verdict(&[n("DAuthor", "n1")]).unwrap(), Some(("DAuthor".to_string(), Trust::Yellow)));
        // The same arcade twice is still one.
        assert_eq!(author_verdict(&[n("DAuthor", "n1"), n("DAuthor", "n1")]).unwrap().unwrap().1, Trust::Yellow);
        // Two agree: green.
        assert_eq!(author_verdict(&[n("DAuthor", "n1"), n("DAuthor", "n2")]).unwrap(), Some(("DAuthor".to_string(), Trust::Green)));
        // They name different authors: refused, both named.
        let e = author_verdict(&[n("DAuthor", "n1"), n("DOther", "n2"), n("DAuthor", "n3")]).unwrap_err();
        assert!(e.contains("different authors") && e.contains("DAuthor") && e.contains("DOther") && e.contains("nothing is paid"), "{e}");
    }

    #[test]
    fn a_tip_on_one_arcades_word_says_so() {
        let _t = crate::sitesvc::tests::setup();
        let c = author_caution(&FEEDS[0], "DAuthor", Trust::Yellow, "tipping").expect("a caution on one source");
        assert_eq!(c["level"], "yellow");
        assert_eq!(c["note"], "Only one arcade says DAuthor wrote this post. Double-check the recipient before tipping.");
        // This arcade's own index, or two arcades agreeing: nothing to say.
        assert!(author_caution(&FEEDS[0], "DAuthor", Trust::Green, "tipping").is_none());
    }

    #[test]
    fn the_guides_worked_like_digest() {
        // §11: made-up values, its preimage and digest given.
        let target = [[0x11u8; 32].as_slice(), &0u32.to_le_bytes()].concat();
        let rs = [&[0x76u8, 0xa9, 0x14][..], &[0x33; 20], &[0x88, 0xac]].concat();
        let fs = [&[0x76u8, 0xa9, 0x14][..], &[0x44; 20], &[0x88, 0xac]].concat();
        let d = action_digest(0x11, &target, &[([0x22; 32], 1)], Some((88_800_000, &rs)), (10_000_000, &fs));
        assert_eq!(hex::encode(d), "9fc73ab8c47a95d2bb2032179b374b7497f2e0ff35246390b01cc9156cd7191f");
    }

    fn fixture(kind: &str) -> (Value, arcade_chain::Tx) {
        let f: Value = serde_json::from_str(include_str!("../../arcade-ledger/testdata/dproto_mainnet.json")).unwrap();
        let tx = arcade_chain::Tx::parse(&hex::decode(f[kind]["hex"].as_str().unwrap()).unwrap()).unwrap();
        (f[kind].clone(), tx)
    }

    #[test]
    fn real_dogefeed_records_verify_with_the_guides_formulas() {
        for kind in ["post", "comment", "quote"] {
            let (_, tx) = fixture(kind);
            let (ct, body) = dp::envelope_body(&tx.inputs[0].script_sig).unwrap();
            let rec = dp::record_of(&ct, &body).unwrap();
            let author = rec["aip"]["addr"].as_str().unwrap();
            assert!(verify_msg(&FEEDS[0], author, rec["aip"]["sig"].as_str().unwrap(), &signed_string(&rec)), "{kind}: aip");
            assert!(verify_msg(&FEEDS[0], DFREG1_ADDR, rec["att"]["sig"].as_str().unwrap(), &att_message(&rec)), "{kind}: att");
            let mut forged = rec.clone();
            forged["b"]["text"] = json!("not what was signed");
            assert!(!verify_msg(&FEEDS[0], author, rec["aip"]["sig"].as_str().unwrap(), &signed_string(&forged)), "{kind}: a changed record fails");
        }
    }

    #[test]
    fn real_paid_actions_verify_against_dfreg1() {
        let dfreg1 = hex::decode(DFREG1_PUB).unwrap();
        for kind in ["like", "branch", "follow", "tip"] {
            let (f, tx) = fixture(kind);
            let data = tx.outputs.iter().find_map(|o| dp::action_data(&o.script_pubkey)).unwrap();
            let target = f["target"].as_str().unwrap();
            let full = match dp::parse_iid(target) {
                Some((t, i)) => { let mut v = t.to_vec(); v.reverse(); v.extend_from_slice(&i.to_le_bytes()); v }
                None => arcade_ledger::address::decode_base58check(target).unwrap().1,
            };
            let outpoints: Vec<([u8; 32], u32)> = tx.inputs.iter().map(|i| (i.prevout.txid.0, i.prevout.vout)).collect();
            let fee_script = arcade_ledger::address::script_for_address(doge(), DOGEFEED_FEE).unwrap();
            let fee = tx.outputs.iter().find(|o| o.script_pubkey == fee_script).unwrap();
            let recip = tx.outputs.iter().find(|o| o.script_pubkey != fee_script && o.script_pubkey.first() != Some(&0x6a)).unwrap();
            let d = action_digest(data[4], &full, &outpoints, Some((recip.value, &recip.script_pubkey)), (fee.value, &fee.script_pubkey));
            assert!(verify_digest(&dfreg1, &d, &data[16..80]), "{kind}");
            let wrong = action_digest(data[4], &full, &outpoints, Some((recip.value + 1, &recip.script_pubkey)), (fee.value, &fee.script_pubkey));
            assert!(!verify_digest(&dfreg1, &wrong, &data[16..80]), "{kind}: another amount fails");
        }
    }

    #[test]
    fn a_record_this_arcade_signs_and_stamps_passes_the_guides_checks() {
        let p = doge();
        let author = arcade_wallet::SecretKey::from_slice(&[11u8; 32]).unwrap();
        let apk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &author).serialize();
        let addr = arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&apk));
        let reg = arcade_wallet::SecretKey::from_slice(&[12u8; 32]).unwrap();
        let rpk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &reg).serialize();
        let raddr = arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&rpk));
        let mut rec = json!({"p": "D://", "v": 1, "b": {"mime": "text/markdown", "text": "gm from an arcade é"},
                             "map": {"app": "dogefeed", "type": "post", "ts": 1794600000000u64, "tags": ["gm"]},
                             "aip": {"alg": "DOGE_ECDSA", "addr": addr}});
        rec["aip"]["sig"] = json!(arcade_wallet::keys::signmessage(&author, MAGIC, &signed_string(&rec)));
        assert_eq!(shape_ok(&FEEDS[0], &rec).unwrap(), "post");
        rec["att"] = json!({"kid": kid_of(&rpk), "sig": arcade_wallet::keys::signmessage(&reg, MAGIC, &att_message(&rec))});
        assert!(verify_msg(&FEEDS[0], &addr, rec["aip"]["sig"].as_str().unwrap(), &signed_string(&rec)));
        assert!(verify_msg(&FEEDS[0], &raddr, rec["att"]["sig"].as_str().unwrap(), &att_message(&rec)));
        assert!(kid_of(&rpk).starts_with("arc-") && kid_of(&rpk).len() <= 32);
        // The body as inscribed reads back to the same record.
        let (_, body) = dp::envelope_body(&{
            let mut s = vec![3, b'o', b'r', b'd', 0x51, 16];
            s.extend_from_slice(b"application/json");
            s.push(0);
            for c in jcs(&rec).as_bytes().chunks(240) { s.push(0x4c); s.push(c.len() as u8); s.extend_from_slice(c); }
            s
        }).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), rec);
    }

    #[test]
    fn amounts_follow_the_guide() {
        assert!(amounts_ok(&FEEDS[0], 1, 88_000_000, FEE).is_ok());
        assert!(amounts_ok(&FEEDS[0], 1, 88_000_000, FEE - 1).is_err());
        assert!(amounts_ok(&FEEDS[0], 4, 90_000_000, 10_000_000).is_ok());
        assert!(amounts_ok(&FEEDS[0], 4, 80_000_000, 10_000_000).is_err());
        assert!(amounts_ok(&FEEDS[0], 6, 0, FEE).is_ok());
        // DigiFeed: the same amounts, said in DGB.
        assert!(amounts_ok(&FEEDS[1], 1, 88_000_000, FEE - 1).unwrap_err().contains("DGB"));
        assert_eq!(koinu_of("2.5"), Some(250_000_000));
        assert_eq!(koinu_of("0.00000001"), Some(1));
        assert_eq!(koinu_of("1.000000001"), None);
    }

    /// DogeFeed's real mainnet records (and the posts they point at) through the real dogefeed indexer into a chain
    /// store, then judged as the API judges them: every one valid, stamped by dfreg1; a changed amount is not.
    #[test]
    fn real_records_index_and_judge_valid_end_to_end() {
        use arcade_chaindb::indexer::{BlockCtx, Indexer, Prevout};
        let f: Value = serde_json::from_str(include_str!("../../arcade-ledger/testdata/dproto_mainnet.json")).unwrap();
        let p = doge();
        let dir = tempfile::tempdir().unwrap();
        let db = arcade_chaindb::ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        let store = db.wstore(p.chain_no).unwrap();
        db.add_indexer(p.chain_no, std::sync::Arc::new(dp::DprotoIndexer)).unwrap();
        let block_of = |txs: Vec<arcade_chain::Tx>| {
            let ids: Vec<_> = txs.iter().map(|t| t.txid).collect();
            let header = arcade_chain::Header { version: 1, prev: arcade_chain::Hash256::ZERO, merkle_root: arcade_chain::hash::merkle_root(&ids), time: 1, bits: 0x207fffff, nonce: 0 };
            let mut raw = header.encode().to_vec();
            arcade_chain::encode::write_varint(&mut raw, txs.len() as u64);
            for t in &txs {
                raw.extend_from_slice(&t.raw);
            }
            arcade_chain::Block::parse(&raw).unwrap()
        };
        // One block per call: `before` puts that many coinbase-like fillers ahead of the transaction (its position).
        let connect_at = |h: u32, hex_: &str, author: Option<&str>, before: usize| {
            let tx = arcade_chain::Tx::parse(&hex::decode(hex_).unwrap()).unwrap();
            let script = author.map(|a| arcade_ledger::address::script_for_address(p, a).unwrap()).unwrap_or_default();
            let mut txs = Vec::new();
            let mut pv = Vec::new();
            for _ in 0..before {
                txs.push(tx.clone());
                pv.push(Vec::new());
            }
            pv.push(tx.inputs.iter().map(|_| Prevout { value: 1, script: script.clone() }).collect::<Vec<_>>());
            txs.push(tx);
            let b = block_of(txs);
            store.write(|w| {
                let l = arcade_chaindb::undo::Logged::new(w);
                dp::DprotoIndexer.connect(&BlockCtx { l: &l, params: p, block: &b, height: h, prevouts: &pv })
            }).unwrap();
        };
        let connect = |h: u32, hex_: &str, author: Option<&str>| connect_at(h, hex_, author, 0);
        // The posts first (earlier blocks), then the records about them, each at its own height; but the liked post IN
        // the like's block, AFTER it (a miner may order them so): the like still finds it.
        let liked_txid = f["like"]["target"].as_str().unwrap()[..64].to_string();
        let like_h = f["like"]["height"].as_u64().unwrap() as u32;
        let mut h = 6_448_000;
        for (k, v) in f["_parents"].as_object().unwrap() {
            if *k == liked_txid {
                connect_at(like_h, v["hex"].as_str().unwrap(), None, 5); // position 5; the like sits at 0
            } else {
                connect(h, v["hex"].as_str().unwrap(), None);
            }
            h += 1;
        }
        let kinds = ["post", "comment", "quote", "like", "branch", "follow", "tip"];
        for k in kinds {
            connect(f[k]["height"].as_u64().unwrap() as u32, f[k]["hex"].as_str().unwrap(), f[k]["author"].as_str());
        }
        let rows = Rows::of(store.clone(), 6_456_200, &FEEDS[0]);
        let regs = vec![Registrar { kid: "dfreg1".into(), pubkey: hex::decode(DFREG1_PUB).unwrap(), address: DFREG1_ADDR.into(),
                                    fee_address: DOGEFEED_FEE.into(), name: "DogeFeed".into(), source: "dogefeed".into() }];
        for k in kinds {
            let rec = rows.by_txid(f[k]["txid"].as_str().unwrap()).unwrap_or_else(|| panic!("{k} indexed"));
            let ev = judge_with(&rows, &regs, &rec);
            assert_eq!(ev["valid"], true, "{k}: {}", ev["reason"]);
            assert_eq!(ev["type"], k, "{k}");
            assert_eq!(ev["registrar"]["kid"], "dfreg1", "{k}");
            if let Some(t) = f[k]["target"].as_str().filter(|t| dp::parse_iid(t).is_some() || k == "follow") {
                assert_eq!(ev["target"], t, "{k}: target resolved");
            }
        }
        // Counted: the like is found by the post it names (its 10-byte prefix and index).
        let liked = f["like"]["target"].as_str().unwrap();
        let (t, i) = dp::parse_iid(liked).unwrap();
        let prefix = [&[b'p'][..], &dp::post_target(&t, i)[..]].concat();
        assert!(rows.list(dp::BY_TARGET, &prefix, None, 10).iter().filter_map(|a| rows.rec_at(a)).any(|r| r["txid"] == f["like"]["txid"]));
        // A post inscribed in a LATER block than the like is no target for it.
        let later = rows.by_txid(f["like"]["txid"].as_str().unwrap()).unwrap();
        let mut early = later.clone();
        early["h"] = json!(like_h - 1);
        assert_eq!(judge_with(&rows, &regs, &early)["valid"], false, "a like before its post's block");
        // Without DogeFeed's key nothing is valid: a record counts only with a registrar known here.
        let rec = rows.by_txid(f["like"]["txid"].as_str().unwrap()).unwrap();
        assert_eq!(judge_with(&rows, &[], &rec)["valid"], false);
    }

    /// A transaction's bytes: version 1, inputs (prevout txid in wire order, vout, scriptSig), outputs, locktime 0.
    fn raw_tx(ins: &[([u8; 32], u32, Vec<u8>)], outs: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut r = 1u32.to_le_bytes().to_vec();
        arcade_chain::encode::write_varint(&mut r, ins.len() as u64);
        for (t, v, ss) in ins {
            r.extend_from_slice(t);
            r.extend_from_slice(&v.to_le_bytes());
            arcade_chain::encode::write_varint(&mut r, ss.len() as u64);
            r.extend_from_slice(ss);
            r.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        }
        arcade_chain::encode::write_varint(&mut r, outs.len() as u64);
        for (v, s) in outs {
            r.extend_from_slice(&v.to_le_bytes());
            arcade_chain::encode::write_varint(&mut r, s.len() as u64);
            r.extend_from_slice(s);
        }
        r.extend_from_slice(&0u32.to_le_bytes());
        r
    }

    /// The inscription script DogeFeed (and this arcade) writes: "ord", OP_1, the type, OP_0, then 240-byte chunks.
    fn envelope(body: &[u8]) -> Vec<u8> {
        let mut s = vec![3, b'o', b'r', b'd', 0x51, 16];
        s.extend_from_slice(b"application/json");
        s.push(0);
        for c in body.chunks(240) {
            s.push(0x4c);
            s.push(c.len() as u8);
            s.extend_from_slice(c);
        }
        s
    }

    /// A key and its legacy address on a chain.
    fn key_on(p: &ChainParams, b: u8) -> (arcade_wallet::SecretKey, Vec<u8>, String) {
        let sk = arcade_wallet::SecretKey::from_slice(&[b; 32]).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk).serialize().to_vec();
        let a = arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk));
        (sk, pk, a)
    }

    /// DigiFeed: a record signed as DigiByte signs messages and stamped by an arcade passes DigiFeed's checks; the
    /// same record does not pass as DogeFeed's (another app, alg and signing magic), and a DogeFeed record isn't
    /// DigiFeed's: no record counts on the other chain.
    #[test]
    fn a_digifeed_record_is_signed_and_checked_as_digibyte_signs() {
        let (dgb, doge_f) = (feed("dgb").unwrap(), feed("doge").unwrap());
        assert_eq!((dgb.app, dgb.alg, dgb.name, dgb.coin), ("digifeed", "DGB_ECDSA", "DigiFeed", "DGB"));
        assert!(feed("dgbtest").is_some() && feed("ltc").is_none() && feed("kot").is_none());
        let p = dgb.params();
        let (ask, _, addr) = key_on(p, 21);
        let (rsk, rpk, raddr) = key_on(p, 22);
        assert!(addr.starts_with('D'), "a DigiByte legacy address: {addr}");
        let mut rec = json!({"p": "D://", "v": 1, "b": {"mime": "text/markdown", "text": "gm DigiFeed"},
                             "map": {"app": "digifeed", "type": "post", "ts": 1796000000000u64},
                             "aip": {"alg": "DGB_ECDSA", "addr": addr}});
        rec["aip"]["sig"] = json!(arcade_wallet::keys::signmessage(&ask, dgb.magic, &signed_string(&rec)));
        assert_eq!(shape_ok(dgb, &rec).unwrap(), "post");
        assert!(shape_ok(doge_f, &rec).is_err(), "a DigiFeed record is not DogeFeed's shape");
        rec["att"] = json!({"kid": kid_of(&rpk), "sig": arcade_wallet::keys::signmessage(&rsk, dgb.magic, &att_message(&rec))});
        assert!(verify_msg(dgb, &addr, rec["aip"]["sig"].as_str().unwrap(), &signed_string(&rec)));
        assert!(verify_msg(dgb, &raddr, rec["att"]["sig"].as_str().unwrap(), &att_message(&rec)));
        // Signed as Dogecoin signs, it doesn't verify as DigiByte (and the other way round): no replay across chains.
        assert!(!verify_msg(doge_f, &addr, rec["aip"]["sig"].as_str().unwrap(), &signed_string(&rec)));
        let doge_sig = arcade_wallet::keys::signmessage(&ask, doge_f.magic, &signed_string(&rec));
        assert!(!verify_msg(dgb, &addr, &doge_sig, &signed_string(&rec)));
        // Requests name their feed by chain; Dogecoin when they name none; not other chains.
        assert_eq!(feed_of(&json!({})).unwrap().key, "doge");
        assert_eq!(feed_of(&json!({"chain": "DGB"})).unwrap().key, "dgb");
        let e = feed_of(&json!({"chain": "ltc"})).unwrap_err();
        assert!(e.contains("DigiFeed (dgb)") && e.contains("ShibaFeed (shic)"), "{e}");
    }

    /// The feeds arcades write on the other Doginals coins (2026-12-11): each its own app, alg and message magic, so a
    /// record signed for one coin is checked as no other coin's; every chain's index start is set; testnets are named
    /// "<name> testnet".
    #[test]
    fn every_feed_is_its_own_and_named_by_its_coin() {
        let names: Vec<&str> = FEEDS.iter().map(|f| f.name).collect();
        assert_eq!(names, ["DogeFeed", "DigiFeed", "DigiFeed testnet", "PepeFeed", "PepeFeed testnet", "FlopFeed", "WojakFeed", "ShibaFeed"]);
        for f in FEEDS.iter() {
            assert!(arcade_ledger::dproto::start_of(f.params().net).is_some(), "{}: index start", f.key);
            assert_eq!(f.key.ends_with("test"), f.name.ends_with(" testnet"), "{}", f.key);
        }
        let (pep, shic) = (feed("pep").unwrap(), feed("shic").unwrap());
        let (sk, _, addr) = key_on(pep.params(), 31);
        let mut rec = json!({"p": "D://", "v": 1, "b": {"mime": "text/markdown", "text": "gm PepeFeed"},
                             "map": {"app": "pepefeed", "type": "post", "ts": 1796000000000u64},
                             "aip": {"alg": "PEP_ECDSA", "addr": addr}});
        rec["aip"]["sig"] = json!(arcade_wallet::keys::signmessage(&sk, pep.magic, &signed_string(&rec)));
        assert_eq!(shape_ok(pep, &rec).unwrap(), "post");
        assert!(verify_msg(pep, &addr, rec["aip"]["sig"].as_str().unwrap(), &signed_string(&rec)));
        for other in FEEDS.iter().filter(|f| f.key != "pep" && f.key != "peptest") {
            assert!(shape_ok(other, &rec).is_err(), "a PepeFeed record is not {}'s", other.name);
        }
        let shic_sig = arcade_wallet::keys::signmessage(&sk, shic.magic, &signed_string(&rec));
        assert!(!verify_msg(pep, &addr, &shic_sig, &signed_string(&rec)), "a ShibaFeed signature doesn't count on PepeFeed");
    }

    /// DigiFeed end to end on a DigiByte chain store: a post inscribed (the record in input 0's script, the registrar
    /// paid 0.1 DGB) and a like of it (the 80-byte OP_RETURN signed by the registrar, 1 DGB in all) go through the
    /// real dogefeed indexer at DigiByte heights and are judged valid as the API judges them. Short fees, a DogeFeed
    /// record, an unknown registrar and Pepecoin are not.
    #[test]
    fn digifeed_posts_and_likes_index_and_judge_valid_on_digibyte() {
        use arcade_chaindb::indexer::{BlockCtx, Indexer, Prevout};
        let f = feed("dgb").unwrap();
        let p = f.params();
        let dir = tempfile::tempdir().unwrap();
        let db = arcade_chaindb::ChainDb::open(dir.path().join("chain.mdbx")).unwrap();
        let store = db.wstore(p.chain_no).unwrap();
        db.add_indexer(p.chain_no, std::sync::Arc::new(dp::DprotoIndexer)).unwrap();
        assert_eq!(dp::DprotoIndexer.start_height(p), dp::START_DGB);
        assert_eq!(dp::DprotoIndexer.start_height(by_key("pep").unwrap()), u32::MAX, "not on Pepecoin");
        let script = |a: &str| arcade_ledger::address::script_for_address(p, a).unwrap();
        let (ask, _, author) = key_on(p, 31);
        let (rsk, rpk, raddr) = key_on(p, 32);
        let (_, _, rfee) = key_on(p, 33);
        let (_, _, liker) = key_on(p, 34);
        let reg = Registrar { kid: kid_of(&rpk), pubkey: rpk.clone(), address: raddr.clone(), fee_address: rfee.clone(),
                              name: "test arcade".into(), source: "this arcade".into() };
        let connect = |h: u32, tx: &arcade_chain::Tx, prev_script: Vec<u8>| {
            let ids = vec![tx.txid];
            let header = arcade_chain::Header { version: 1, prev: arcade_chain::Hash256::ZERO, merkle_root: arcade_chain::hash::merkle_root(&ids), time: 1, bits: 0x207fffff, nonce: 0 };
            let mut raw = header.encode().to_vec();
            arcade_chain::encode::write_varint(&mut raw, 1);
            raw.extend_from_slice(&tx.raw);
            let b = arcade_chain::Block::parse(&raw).unwrap();
            let pv = vec![tx.inputs.iter().map(|_| Prevout { value: 200_000_000, script: prev_script.clone() }).collect::<Vec<_>>()];
            store.write(|w| {
                let l = arcade_chaindb::undo::Logged::new(w);
                dp::DprotoIndexer.connect(&BlockCtx { l: &l, params: p, block: &b, height: h, prevouts: &pv })
            }).unwrap();
        };
        // The post: signed by its author as DigiByte signs, stamped by the registrar, its reveal paying the fee.
        let post_of = |text: &str, fee: u64| {
            let mut rec = json!({"p": "D://", "v": 1, "b": {"mime": "text/markdown", "text": text},
                                 "map": {"app": "digifeed", "type": "post", "ts": 1796000000000u64},
                                 "aip": {"alg": "DGB_ECDSA", "addr": author}});
            rec["aip"]["sig"] = json!(arcade_wallet::keys::signmessage(&ask, f.magic, &signed_string(&rec)));
            rec["att"] = json!({"kid": reg.kid, "sig": arcade_wallet::keys::signmessage(&rsk, f.magic, &att_message(&rec))});
            let raw = raw_tx(&[([7u8; 32], 0, envelope(jcs(&rec).as_bytes()))], &[(POSTAGE, script(&author)), (fee, script(&rfee))]);
            arcade_chain::Tx::parse(&raw).unwrap()
        };
        let h0 = dp::START_DGB + 10;
        let post = post_of("first DigiFeed post", FEE);
        connect(h0, &post, Vec::new());
        let short = post_of("a reveal paying the registrar too little", FEE - 1);
        connect(h0 + 1, &short, Vec::new());
        // A like of the post from another address: 0.88 DGB to its author, 0.1 to the registrar, the signed record.
        let mut disp = post.txid.0;
        disp.reverse();
        let post_id = format!("{}i0", hex::encode(disp));
        let (full, t11) = full_target(f, 1, &post_id).unwrap();
        let funding = ([9u8; 32], 1u32);
        let (recip, fee_o) = ((88_000_000u64, script(&author)), (FEE, script(&rfee)));
        let d = action_digest(0x11, &full, &[funding], Some((recip.0, &recip.1)), (fee_o.0, &fee_o.1));
        let data = action_bytes(1, &t11, &sign_digest(&rsk, &d));
        let ret = [&[0x6a, 0x4c, 80][..], &data[..]].concat();
        let like = arcade_chain::Tx::parse(&raw_tx(&[(funding.0, funding.1, vec![])], &[recip.clone(), fee_o.clone(), (0, ret)])).unwrap();
        connect(h0 + 2, &like, script(&liker));

        let rows = Rows::of(store.clone(), h0 + 10, f);
        let regs = vec![reg.clone()];
        let ev = judge_with(&rows, &regs, &rows.by_txid(&hex::encode(disp)).expect("the post is indexed on DigiByte"));
        assert_eq!(ev["valid"], true, "post: {}", ev["reason"]);
        assert_eq!((ev["type"].as_str(), ev["author"].as_str()), (Some("post"), Some(author.as_str())));
        assert_eq!(ev["registrar"]["kid"], reg.kid.as_str());
        assert_eq!(ev["text"], "first DigiFeed post");
        let mut ld = like.txid.0;
        ld.reverse();
        let lev = judge_with(&rows, &regs, &rows.by_txid(&hex::encode(ld)).expect("the like is indexed"));
        assert_eq!(lev["valid"], true, "like: {}", lev["reason"]);
        assert_eq!((lev["type"].as_str(), lev["target"].as_str(), lev["author"].as_str()), (Some("like"), Some(post_id.as_str()), Some(liker.as_str())));
        // The like is found by the post it names.
        let prefix = [&[b'p'][..], &t11[..]].concat();
        assert!(rows.list(dp::BY_TARGET, &prefix, None, 10).iter().filter_map(|a| rows.rec_at(a)).any(|r| r["k"] == "act"));
        // Paying the registrar 0.1 DGB less one: not valid, said in DGB.
        let mut sd = short.txid.0;
        sd.reverse();
        let sev = judge_with(&rows, &regs, &rows.by_txid(&hex::encode(sd)).unwrap());
        assert_eq!(sev["valid"], false);
        assert!(sev["reason"].as_str().unwrap().contains("0.1 DGB"), "{}", sev["reason"]);
        // No registrar known here: nothing counts.
        assert_eq!(judge_with(&rows, &[], &rows.by_txid(&hex::encode(disp)).unwrap())["valid"], false);
        // The same post read as DogeFeed's (Dogecoin's app, alg and magic): not valid.
        let as_doge = Rows::of(store.clone(), h0 + 10, feed("doge").unwrap());
        let rec = rows.by_txid(&hex::encode(disp)).unwrap();
        assert_eq!(judge_with(&as_doge, &regs, &rec)["valid"], false);
        // A legacy v0.3 record is DogeFeed's alone.
        let mut legacy = rec.clone();
        legacy["k"] = json!("legacy");
        assert!(judge_with(&rows, &regs, &legacy)["reason"].as_str().unwrap().contains("DogeFeed's"));
    }

    #[test]
    fn a_handle_is_the_one_name_an_address_holds() {
        let mut m = HashMap::new();
        m.insert("DOne".to_string(), vec!["billy.dogefeed".to_string()]);
        m.insert("DMany".to_string(), vec!["a.dogefeed".to_string(), "b.dogefeed".to_string()]);
        let pick = |a: &str| one_name(&m, a);
        assert_eq!(pick("DOne").as_deref(), Some("billy.dogefeed"));
        assert_eq!(pick("DMany"), None, "a wallet keeping names for others names none");
        assert_eq!(pick("DNone"), None);
    }

    #[test]
    fn jcs_sorts_keys_without_spaces() {
        let v = json!({"b": 1, "a": {"z": "x\ny", "c": [1, "é"]}});
        assert_eq!(jcs(&v), r#"{"a":{"c":[1,"é"],"z":"x\ny"},"b":1}"#);
    }

    #[test]
    fn a_registrar_signature_verifies_and_another_key_does_not() {
        let sk = arcade_wallet::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk).serialize();
        let d = [9u8; 32];
        let s = sign_digest(&sk, &d);
        assert!(verify_digest(&pk, &d, &s));
        let other = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1,
            &arcade_wallet::SecretKey::from_slice(&[8u8; 32]).unwrap()).serialize();
        assert!(!verify_digest(&other, &d, &s));
    }
}

// ---------------- this arcade as a registrar: writing D:// ----------------

/// What every record's inscription carries to its author (DogeFeed's postage).
pub const POSTAGE: u64 = 100_000;
/// A like, branch, follow, comment or quote costs its author 1 DOGE in all: 0.1 to the registrar, the network fee,
/// and the rest to the author it is about.
pub const ONE_DOGE: u64 = 100_000_000;
const CTYPE: &str = "application/json";

/// "5", "2.5", "0.12345678" DOGE as koinu (exact, at most 8 decimals).
fn koinu_of(s: &str) -> Option<u64> {
    let s = s.trim();
    let (w, f) = s.split_once('.').unwrap_or((s, ""));
    if w.is_empty() && f.is_empty() || f.len() > 8 || !w.chars().chain(f.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let w: u64 = if w.is_empty() { 0 } else { w.parse().ok()? };
    let f: u64 = if f.is_empty() { 0 } else { format!("{f:0<8}").parse().ok()? };
    w.checked_mul(100_000_000)?.checked_add(f)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn script_of(f: &Feed, a: &str) -> Result<Vec<u8>, String> {
    arcade_ledger::address::script_for_address(f.params(), a).ok_or_else(|| format!("{a} is not a {} address", f.chain_name))
}

/// The guide's shape checks for a record a registrar is asked to stamp (before any signature).
fn shape_ok<'a>(f: &Feed, rec: &'a Value) -> Result<&'a str, String> {
    if rec["p"] != "D://" || rec["v"] != 1 || rec["map"]["app"] != f.app {
        return Err(format!("a {} record has p \"D://\", v 1 and map.app \"{}\"", f.name, f.app));
    }
    let ty = rec["map"]["type"].as_str().unwrap_or("");
    if !["post", "comment", "quote", "edit", "keylink"].contains(&ty) {
        return Err("map.type is post, comment, quote, edit or keylink".into());
    }
    if !rec["map"]["ts"].as_u64().is_some_and(|t| t > 0) {
        return Err("map.ts is a positive integer (milliseconds)".into());
    }
    let iid = |k: &str| rec["map"][k].as_str().is_some_and(|s| dp::parse_iid(s).is_some());
    match ty {
        "comment" if !iid("reply") && !rec["map"]["pay"].is_string() => return Err("a comment needs map.reply or map.pay".into()),
        "quote" if !iid("quote") && !rec["map"]["pay"].is_string() => return Err("a quote needs map.quote or map.pay".into()),
        "edit" if !iid("ref") => return Err("an edit needs map.ref".into()),
        "keylink" if !rec["map"]["key"].is_string() || !rec["map"]["ops"].is_array() => return Err("a keylink needs map.key and map.ops".into()),
        _ => {}
    }
    if let Some(t) = rec["map"]["tags"].as_array() {
        if t.len() > 10 || t.iter().any(|x| x.as_str().is_none_or(|s| s.len() > 50)) {
            return Err("map.tags is at most 10 short strings".into());
        }
    }
    if ty != "keylink" {
        if rec["b"]["mime"].as_str().is_some_and(|m| m != "text/markdown") {
            return Err("b.mime is text/markdown".into());
        }
        if rec["b"]["media"].as_array().is_some_and(|m| m.iter().any(|x| x.as_str().and_then(dp::parse_iid).is_none())) {
            return Err("b.media lists inscription ids".into());
        }
    }
    if rec["aip"]["alg"] != f.alg || !rec["aip"]["addr"].is_string() {
        return Err(format!("aip has alg {} and the author's addr", f.alg));
    }
    if jcs(rec).len() > dp::MAX_BODY {
        return Err("the record is over 4096 bytes".into());
    }
    Ok(ty)
}

/// `dogefeed.stamp {record, chain?}`: this arcade's registrar stamp (att) for a record its author signed: checked as
/// the guide checks it, then attested with this arcade's kid on that feed. For a website or app whose users sign in
/// their browsers.
pub fn stamp(node: &Node, req: &Value) -> Result<Value, String> {
    let f = feed_of(req)?;
    let mut rec = req["record"].clone();
    if rec.is_string() {
        rec = serde_json::from_str(rec.as_str().unwrap()).map_err(|_| "record is a JSON object")?;
    }
    shape_ok(f, &rec)?;
    let author = rec["aip"]["addr"].as_str().unwrap_or("").to_string();
    if !verify_msg(f, &author, rec["aip"]["sig"].as_str().unwrap_or(""), &signed_string(&rec)) {
        return Err("the author's signature (aip.sig) does not verify".into());
    }
    let (reg, rsk) = own(node, f)?;
    let sig = arcade_wallet::keys::signmessage(&rsk, f.magic, &att_message(&rec));
    rec["att"] = json!({"kid": reg.kid, "sig": sig});
    Ok(json!({"record": rec, "att": rec["att"], "fee_address": reg.fee_address, "fee": FEE, "postage": POSTAGE}))
}

/// The op number of an action name.
fn op_of(name: &str) -> Option<u8> {
    (1..=7).find(|o| op_name(*o) == Some(name))
}

/// The full target of an action (post: txid in wire order + index u32 LE; address: hash160) and its 11-byte form.
fn full_target(f: &Feed, op: u8, target: &str) -> Result<(Vec<u8>, [u8; 11]), String> {
    if matches!(op, 3 | 7) {
        let (_, h) = arcade_ledger::address::decode_base58check(target.trim()).ok_or_else(|| format!("the target is a {} address", f.chain_name))?;
        let mut t = [0u8; 11];
        t.copy_from_slice(&h[..11]);
        return Ok((h, t));
    }
    let (t, i) = dp::parse_iid(target.trim()).ok_or("the target is an inscription id (txid + i + index)")?;
    let mut full = t.to_vec();
    full.reverse();
    full.extend_from_slice(&i.to_le_bytes());
    Ok((full, dp::post_target(&t, i)))
}

/// The 80-byte OP_RETURN record: "D://", version 1 and op, the 11-byte target, the registrar's signature.
fn action_bytes(op: u8, t11: &[u8; 11], sig: &[u8; 64]) -> Vec<u8> {
    let mut d = b"D://".to_vec();
    d.push(0x10 | op);
    d.extend_from_slice(t11);
    d.extend_from_slice(sig);
    d
}

/// The amounts an action must carry (the guide, §3 step 5).
fn amounts_ok(f: &Feed, op: u8, recipient: u64, fee: u64) -> Result<(), String> {
    match op {
        1..=3 if fee < FEE || recipient < DUST => Err(format!("a like, branch or follow pays the registrar 0.1 {} and the author at least 0.01", f.coin)),
        4 | 5 if recipient == 0 || fee * 9 + 1 < recipient || fee * 9 > recipient + 1 => Err("a tip or reveal pays 90% to the author and 10% to the registrar".into()),
        6 | 7 if fee < FEE => Err(format!("a delete or keyrevoke pays the registrar 0.1 {}", f.coin)),
        _ => Ok(()),
    }
}

/// `dogefeed.sign_action {op, target, inputs: [{txid, vout}], recipient?: {address, value}, fee: {value}}`: this
/// arcade's registrar signature for a paid action a browser wallet builds: the fee output pays this arcade's fee
/// address. Answers the 80-byte OP_RETURN data (hex) to put in the transaction.
pub fn sign_action(node: &Node, req: &Value) -> Result<Value, String> {
    let f = feed_of(req)?;
    let op = op_of(req["op"].as_str().unwrap_or("")).ok_or("op is like, branch, follow, tip, reveal, delete or keyrevoke")?;
    let (full, t11) = full_target(f, op, req["target"].as_str().ok_or("give the target")?)?;
    let inputs: Vec<([u8; 32], u32)> = req["inputs"].as_array().ok_or("give the inputs [{txid, vout}]")?.iter().map(|i| {
        let mut b = [0u8; 32];
        hex::decode_to_slice(i["txid"].as_str().unwrap_or(""), &mut b).map_err(|_| "an input's txid is 64 hex")?;
        b.reverse();
        Ok((b, i["vout"].as_u64().ok_or("an input names its vout")? as u32))
    }).collect::<Result<_, String>>()?;
    if inputs.is_empty() || inputs.len() > 255 {
        return Err("1 to 255 inputs".into());
    }
    let (reg, rsk) = own(node, f)?;
    let fee_v = req["fee"]["value"].as_u64().ok_or("give the fee output's value")?;
    let recipient = if matches!(op, 6 | 7) { None } else {
        let a = req["recipient"]["address"].as_str().ok_or("give the recipient's address")?;
        Some((req["recipient"]["value"].as_u64().ok_or("give the recipient's value")?, script_of(f, a)?))
    };
    if op == 3 && recipient.as_ref().map(|(_, s)| arcade_ledger::address::address_of(s, f.params())).flatten()
        .and_then(|a| dp::h160_target(&a)) != Some(t11) {
        return Err("a follow pays the followed address".into());
    }
    amounts_ok(f, op, recipient.as_ref().map(|r| r.0).unwrap_or(0), fee_v)?;
    let fee_s = script_of(f, &reg.fee_address)?;
    let d = action_digest(0x10 | op, &full, &inputs, recipient.as_ref().map(|(v, s)| (*v, s.as_slice())), (fee_v, &fee_s));
    let sig = sign_digest(&rsk, &d);
    Ok(json!({"data": hex::encode(action_bytes(op, &t11, &sig)), "kid": reg.kid, "fee_address": reg.fee_address}))
}

/// This wallet's P2PKH coins and key on a feed's chain (every input of a D:// action comes from one address).
fn wallet(node: &Node, f: &Feed) -> Result<(arcade_wallet::SecretKey, arcade_wallet::secp256k1::PublicKey, String, Vec<arcade_wallet::tx::Utxo>), String> {
    let p = f.params();
    // Installed, or borrowed (borrowed = installed, batch 6): crate::swaps::coins reads a borrowed chain's coins from a
    // lender (each checked against its block) and crate::swaps::send sends through the lenders.
    if !crate::borrow::is_borrowed(p.key) && !crate::chains::kept(node, p) {
        return Err(format!("{} is neither installed nor borrowed here: a {} record spends this arcade's own {}", f.chain_name, f.name, f.coin));
    }
    let (sk, pk) = crate::swaps::wallet_key(node, p)?;
    let own = crate::swaps::p2pkh_of(&pk);
    let addr = arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize()));
    let coins = crate::swaps::coins(node, p, &pk).into_iter().filter(|c| c.script == own).collect();
    Ok((sk, pk, addr, coins))
}

/// `dogefeed.post {type?, text?, media?, reply?|quote?|pay?, ref?, tags?, mentions?, send?}`: a post, comment,
/// quote or edit from this arcade's own Dogecoin wallet, signed by it, stamped by this arcade's registrar key and
/// inscribed exactly as DogeFeed writes one. Without send: the record and what it costs.
pub fn post(node: &Node, req: &Value) -> Result<Value, String> {
    let f = feed_of(req)?;
    let p = f.params();
    let ty = req["type"].as_str().unwrap_or("post");
    let (sk, pk, author, coins) = wallet(node, f)?;
    let mut map = json!({"app": f.app, "type": ty, "ts": now_ms()});
    for k in ["reply", "quote", "ref", "pay"] {
        if let Some(v) = req[k].as_str().filter(|v| !v.trim().is_empty()) {
            map[k] = json!(v.trim().to_lowercase().replace(char::is_whitespace, ""));
            if k == "pay" {
                map[k] = json!(v.trim());
            }
        }
    }
    for k in ["tags", "mentions"] {
        if req[k].is_array() {
            map[k] = req[k].clone();
        }
    }
    let mut b = json!({"mime": "text/markdown"});
    if let Some(t) = req["text"].as_str() {
        b["text"] = json!(t);
    }
    if req["media"].is_array() {
        b["media"] = req["media"].clone();
    }
    let mut rec = json!({"p": "D://", "v": 1, "b": b, "map": map, "aip": {"alg": f.alg, "addr": author}});
    let sig = arcade_wallet::keys::signmessage(&sk, f.magic, &signed_string(&rec));
    rec["aip"]["sig"] = json!(sig);
    let stamped = stamp(node, &json!({"record": rec, "chain": f.key}))?;
    let rec = stamped["record"].clone();
    let body = jcs(&rec);
    // Who a comment or quote pays: the parent's author (from the index here, or the mesh), else map.pay.
    // (A parent's author named by one arcade only: yellow, said in the preview; arcades naming different authors:
    // refused.)
    let mut payee_by = Trust::Green;
    let payee = match ty {
        "comment" | "quote" => {
            let parent = rec["map"][if ty == "comment" { "reply" } else { "quote" }].as_str();
            let from_index = match parent {
                Some(id) => post_author(node, f, id)?,
                None => None,
            };
            if let Some((_, t)) = &from_index {
                payee_by = *t;
            }
            Some(from_index.map(|x| x.0).or_else(|| rec["map"]["pay"].as_str().map(String::from))
                .ok_or_else(|| format!("the post it answers isn't found on {} here: give pay (its author's address)", f.name))?)
        }
        _ => None,
    };
    let fee_s = script_of(f, stamped["fee_address"].as_str().unwrap_or(""))?;
    let own = crate::swaps::p2pkh_of(&pk);
    let per_kb = crate::claims::FEE_PER_KB;
    // The reveal: the inscription to the author, the registrar's fee, the payout; its own fee, with soft dust.
    let mut outs: Vec<(u64, Vec<u8>)> = vec![(POSTAGE, own.clone()), (FEE, fee_s)];
    if let Some(a) = &payee {
        outs.push((ONE_DOGE - FEE - POSTAGE, script_of(f, a)?)); // settled below, once the fees are known
    }
    let reveal_fee = |outs: &[(u64, Vec<u8>)]| arcade_wallet::tx::fee_for_size(p, arcade_wallet::ordwrite::chunked_reveal_size(CTYPE, body.as_bytes(), outs) as u64, per_kb)
        + outs.iter().filter(|(v, _)| *v < crate::swaps::SOFT_DUST).count() as u64 * crate::swaps::SOFT_DUST;
    let lock = arcade_wallet::ordwrite::chunked_lock(&pk, CTYPE, body.as_bytes());
    let commit_for = |outs: &[(u64, Vec<u8>)]| {
        let value = outs.iter().map(|o| o.0).sum::<u64>() + reveal_fee(outs);
        crate::swaps::build(node, p, &sk, vec![], coins.clone(), vec![arcade_wallet::tx::TxOutSpec { value, script: lock.clone() }], &own)
    };
    let have = |tx: &arcade_chain::Tx| tx.inputs.iter().filter_map(|i| coins.iter().find(|c| c.outpoint == i.prevout).map(|c| c.value)).sum::<u64>();
    let mut commit = commit_for(&outs)?;
    let mut commit_fee = have(&commit).saturating_sub(commit.outputs.iter().map(|o| o.value).sum());
    if payee.is_some() {
        // 1 DOGE in all: the payout is what is left after the registrar, the postage and both network fees.
        let rest = ONE_DOGE.saturating_sub(FEE + POSTAGE + reveal_fee(&outs) + commit_fee);
        if rest < DUST {
            return Err("the network fees leave nothing for the author".into());
        }
        outs[2].0 = rest;
        commit = commit_for(&outs)?;
        commit_fee = have(&commit).saturating_sub(commit.outputs.iter().map(|o| o.value).sum());
    }
    let vout = commit.outputs.iter().position(|o| o.script_pubkey == lock).ok_or("the commit doesn't pay the lock")? as u32;
    let reveal = arcade_wallet::ordwrite::reveal_chunked(p, &sk, arcade_chain::OutPoint { txid: commit.txid, vout }, CTYPE, body.as_bytes(), outs.clone(), arcade_app::now() as u32)?;
    let rtx = arcade_chain::Tx::parse_with(&reveal, &p.format).map_err(|e| e.to_string())?;
    let cost = outs.iter().filter(|(_, s)| *s != own).map(|o| o.0).sum::<u64>() + reveal_fee(&outs) + commit_fee;
    let mut v = json!({"record": rec, "bytes": body.len(), "author": author, "registrar": stamped["att"]["kid"],
                       "fee": FEE, "payout": payee.as_ref().map(|a| json!({"address": a, "value": outs[2].0})),
                       "network_fee": reveal_fee(&outs) + commit_fee, "cost": cost, "inscription": format!("{}i0", rtx.txid.to_hex())});
    let spent: Vec<arcade_chain::OutPoint> = commit.inputs.iter().map(|i| i.prevout).collect();
    v["caution"] = json!(crate::shares::worse_caution(payee.as_deref().and_then(|a| author_caution(f, a, payee_by, "paying")), crate::ordsafe::caution(node, p, &spent)));
    v["chain"] = json!(f.key);
    v["feed"] = json!(f.name);
    if req["send"] != true {
        return Ok(v);
    }
    crate::swaps::send(node, p, &commit)?;
    crate::swaps::send_raw(node, p, &reveal)?;
    let _ = node.app.event("dogefeed", &format!("{ty} inscribed on {} ({}i0)", f.name, rtx.txid.to_hex()));
    v["sent"] = json!(true);
    v["commit"] = json!(commit.txid.to_hex());
    Ok(v)
}

/// Who wrote post `id`, and how well that is backed: this arcade's own dogefeed index (green), else the arcades
/// keeping it, asked at once (crate::shares::ask_explorer_each; see [`author_verdict`]). None: not found.
fn post_author(node: &Node, f: &Feed, id: &str) -> Result<Option<(String, Trust)>, String> {
    let q = json!({"chain": f.key, "id": id});
    let Ok(v) = crate::explorer::handle(node, "explorer.dogefeed_inscription", &q) else { return Ok(None) };
    if v["_mesh"].is_null() {
        return Ok(v["author"].as_str().map(|a| (a.to_string(), Trust::Green)));
    }
    let answers = crate::shares::ask_explorer_each(node, f.params(), "dogefeed", "explorer.dogefeed_inscription", &q, 3, 6000);
    let mut names: Vec<(String, String)> = answers.iter().filter_map(|(a, by)| a["author"].as_str().map(|s| (s.to_string(), by.clone()))).collect();
    if names.is_empty() {
        // None answered again in time: the one answer already heard.
        names.extend(v["author"].as_str().map(|a| (a.to_string(), v["_mesh"]["node"].as_str().unwrap_or("").to_string())));
    }
    author_verdict(&names)
}

/// The author independent arcades name (author, node id): green when two or more name the same one, yellow for one;
/// refused when they name different ones (paying either could pay the wrong person).
pub fn author_verdict(names: &[(String, String)]) -> Result<Option<(String, Trust)>, String> {
    let mut seen = std::collections::HashSet::new();
    let mut authors: Vec<&str> = Vec::new();
    for (a, by) in names {
        if seen.insert(by.as_str()) {
            authors.push(a);
        }
    }
    let Some(first) = authors.first() else { return Ok(None) };
    if authors.iter().any(|a| a != first) {
        let mut d = authors.clone();
        d.sort();
        d.dedup();
        return Err(format!("arcades on the mesh name different authors for this post ({}); nothing is paid. Check the post on an arcade you trust, or keep the dogefeed index here.", d.join(", ")));
    }
    Ok(Some((first.to_string(), Trust::of_sources(authors.len()))))
}

/// The caution for paying a post's author whose address is backed only so well (`doing`: "tipping", "paying").
fn author_caution(f: &Feed, address: &str, t: Trust, doing: &str) -> Option<Value> {
    let who = match handle_in(f, address) {
        Some(h) => format!("@{h} / {address}"),
        None => address.to_string(),
    };
    match t {
        Trust::Yellow => Some(crate::shares::caution(t, &format!("Only one arcade says {who} wrote this post. Double-check the recipient before {doing}."))),
        _ => None,
    }
}

/// `dogefeed.act {op, target, amount?, send?}`: a like, branch, follow, tip, reveal, delete or keyrevoke from this
/// arcade's own Dogecoin wallet, signed by this arcade's registrar, built exactly as the guide says (all inputs
/// from one address, the recipient and the registrar's fee outputs, the 80-byte OP_RETURN). amount (tips and
/// reveals) in DOGE: 90% to the author, 10% to the registrar.
pub fn act(node: &Node, req: &Value) -> Result<Value, String> {
    let f = feed_of(req)?;
    let p = f.params();
    let name = req["op"].as_str().unwrap_or("");
    let op = op_of(name).ok_or("op is like, branch, follow, tip, reveal, delete or keyrevoke")?;
    let target = req["target"].as_str().ok_or("give the target: an inscription id, or an address to follow")?.trim().to_string();
    let (full, t11) = full_target(f, op, &target)?;
    let (sk, pk, author, coins) = wallet(node, f)?;
    let (reg, rsk) = own(node, f)?;
    // Who is paid: the post's author (from the index here, or the arcades on the mesh keeping it), or the
    // followed address.
    let (to, by): (Option<String>, Trust) = match op {
        3 => (Some(target.clone()), Trust::Green),
        6 | 7 => (None, Trust::Green),
        _ => {
            let (a, t) = post_author(node, f, &target)?.ok_or_else(|| format!("that post isn't found on {} (the dogefeed index on {}, here or on the mesh)", f.name, f.chain_name))?;
            (Some(a), t)
        }
    };
    if op == 6 && to.is_none() {
        let post = crate::explorer::handle(node, "explorer.dogefeed_inscription", &json!({"chain": f.key, "id": target}))?;
        if post["author"] != author.as_str() {
            return Err("you can only delete your own post".into());
        }
    }
    let (rec_v, fee_v) = match op {
        4 | 5 => {
            let a = req["amount"].as_str().map(String::from).or_else(|| req["amount"].as_f64().map(|f| f.to_string())).ok_or("give the amount in DOGE")?;
            let k = koinu_of(&a).filter(|k| *k >= DUST * 10).ok_or_else(|| format!("the amount is in {}, at least 0.1, for example 5", f.coin))?;
            let fee = k / 10;
            (fee * 9, fee)
        }
        6 | 7 => (0, FEE),
        _ => (ONE_DOGE - FEE, FEE), // settled below: 1 DOGE in all, network fee included
    };
    let fee_s = script_of(f, &reg.fee_address)?;
    let own_s = crate::swaps::p2pkh_of(&pk);
    let mut recipient = to.as_ref().map(|a| script_of(f, a)).transpose()?.map(|s| (rec_v, s));
    let outs = |recipient: &Option<(u64, Vec<u8>)>, data: Vec<u8>| {
        let mut o = Vec::new();
        if let Some((v, s)) = recipient {
            o.push(arcade_wallet::tx::TxOutSpec { value: *v, script: s.clone() });
        }
        o.push(arcade_wallet::tx::TxOutSpec { value: fee_v, script: fee_s.clone() });
        o.push(arcade_wallet::tx::TxOutSpec { value: 0, script: arcade_wallet::tx::op_return(&data) });
        o
    };
    // Pass 1 picks the coins (the OP_RETURN's size is fixed); the network fee then settles a 1 DOGE action's payout.
    let draft = crate::swaps::build(node, p, &sk, vec![], coins.clone(), outs(&recipient, vec![0; 80]), &own_s)?;
    let used: Vec<arcade_wallet::tx::Utxo> = draft.inputs.iter().filter_map(|i| coins.iter().find(|c| c.outpoint == i.prevout).cloned()).collect();
    let in_sum: u64 = used.iter().map(|u| u.value).sum();
    let net_fee = in_sum.saturating_sub(draft.outputs.iter().map(|o| o.value).sum());
    if matches!(op, 1..=3) {
        if let Some(r) = recipient.as_mut() {
            r.0 = (ONE_DOGE - FEE).saturating_sub(net_fee);
        }
    }
    amounts_ok(f, op, recipient.as_ref().map(|r| r.0).unwrap_or(0), fee_v)?;
    let outpoints: Vec<([u8; 32], u32)> = used.iter().map(|u| (u.outpoint.txid.0, u.outpoint.vout)).collect();
    let d = action_digest(0x10 | op, &full, &outpoints, recipient.as_ref().map(|(v, s)| (*v, s.as_slice())), (fee_v, &fee_s));
    let data = action_bytes(op, &t11, &sign_digest(&rsk, &d));
    let tx = crate::swaps::build(node, p, &sk, used.clone(), vec![], outs(&recipient, data.clone()), &own_s)?;
    if tx.inputs.iter().map(|i| (i.prevout.txid.0, i.prevout.vout)).collect::<Vec<_>>() != outpoints {
        return Err("the coins changed while building; try again".into());
    }
    let mut v = json!({"op": name, "target": target, "author": author, "registrar": reg.kid, "fee": fee_v,
                       "recipient": recipient.as_ref().map(|(val, _)| json!({"address": to, "value": val})),
                       "network_fee": in_sum.saturating_sub(tx.outputs.iter().map(|o| o.value).sum()),
                       "data": hex::encode(&data), "txid": tx.txid.to_hex()});
    let spent: Vec<arcade_chain::OutPoint> = tx.inputs.iter().map(|i| i.prevout).collect();
    v["caution"] = json!(crate::shares::worse_caution(to.as_deref().and_then(|a| author_caution(f, a, by, if matches!(op, 4 | 5) { "tipping" } else { "paying" })), crate::ordsafe::caution(node, p, &spent)));
    v["chain"] = json!(f.key);
    v["feed"] = json!(f.name);
    if req["send"] != true {
        return Ok(v);
    }
    crate::swaps::send(node, p, &tx)?;
    let _ = node.app.event("dogefeed", &format!("{name} on {} ({})", f.name, tx.txid.to_hex()));
    v["sent"] = json!(true);
    Ok(v)
}
