//! Ord inscriptions of any size on the scriptSig ord chains (Doginals: Dogecoin, Pepecoin, DigiByte, Flopcoin,
//! Wojakcoin, Shibacoin: every chain the ord index reads the scriptSig way, arcade_ledger::ord `dialect`).
//!
//! arcade_wallet::ordwrite::doginal signs the whole inscription at once: a commit from this wallet's coins (kept free
//! of inscriptions by crate::ordsafe, as every send), then reveals of 240-byte pieces, each spending the one before.
//! Every signed transaction is written down before the first is broadcast (`dogiraw:`), and the journal (`dogij:`)
//! keeps how many went out. They go out in order as far as the mempool chain allows (crate::chainlimit, 25 waiting in
//! a row), and a background pass sends the rest as blocks take the earlier ones, after a restart too. Nothing is
//! signed again: the same bytes, type, chain and address asked again finish the same inscription and never pay twice.
//!
//! The inscription lands on the last reveal's output (`postage`, to this wallet or `to`); its id is the first
//! reveal's txid with "i0", as the ord index and every Doginals explorer show it.
//!
//! Litecoin (and its testnet) is the Taproot ord kind (arcade_wallet::ordtap, as ord-litecoin and chikun.market
//! write it): one commit to a Taproot lock and one reveal carrying the whole body in its witness, up to Litecoin's
//! 400,000 weight units (about 397 kB); postage 3,000 litoshis, the fee by vsize. Journal, sending, Stop and
//! resume are the same; Stop before the reveal brings the commit's coin back by the key path.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_chain::Tx;
use arcade_wallet::tx::Utxo;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const JOURNAL: &str = "dogij:";
/// What `ord.inscribe` sends before it answers: the commit (which has to go at once, its coins still look free until
/// then) and the first reveal. The rest goes from the background pass ([`run`]), as a borrowed chain's lender is a
/// round trip per transaction (25 of them held the answer for minutes).
const FIRST: usize = 2;
const RAWS: &str = "dogiraw:";
/// The largest body inscribed here on every chain but Dogecoin: about 280 reveals, 12 rounds of 25.
pub const MAX_BYTES: usize = 400_000;
/// The largest body inscribed here on Dogecoin and its testnet (issue #162): about 3,500 reveals of ~1,440 bytes, 140
/// rounds of 25, as many blocks (about two and a half hours at Dogecoin's minute). The journal keeps every signed
/// transaction and the background pass sends them as blocks take the earlier ones, after a restart too. The testnet
/// follows so a job that long can be tried there before real coins pay for it.
pub const DOGE_MAX_BYTES: usize = 5_000_000;

/// The largest body one inscription carries on `p`: [`DOGE_MAX_BYTES`] on Dogecoin and its testnet, [`MAX_BYTES`]
/// everywhere else.
pub fn max_bytes(p: &ChainParams) -> usize {
    if matches!(p.key, "doge" | "dogetest") { DOGE_MAX_BYTES } else { MAX_BYTES }
}

/// What `p` takes, for a window before it has a file: {chain, unit, format, max_file_bytes}.
fn limits(p: &ChainParams) -> Value {
    json!({"chain": p.key, "unit": crate::explorer::unit(p), "format": if taproot(p) { "ord" } else { "doginals" }, "max_file_bytes": max_bytes(p)})
}

/// A body over `p`'s [`max_bytes`] is refused before anything is built or signed.
fn size_ok(p: &ChainParams, body: &[u8]) -> Result<(), String> {
    let most = max_bytes(p);
    if body.len() > most {
        return Err(format!("at most {most} bytes are inscribed at once on {} here (this is {})", p.name, body.len()));
    }
    Ok(())
}

static GATE: Mutex<()> = Mutex::new(());

fn locked<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

fn get(node: &Node, k: &str) -> Option<Vec<u8>> {
    node.app.store.read(|r| r.get(arcade_app::META, k.as_bytes())).ok().flatten()
}

fn put(node: &Node, k: &str, v: &[u8]) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, k.as_bytes(), v)).map_err(|e| format!("the inscription couldn't be written down ({e}); nothing more was sent"))
}

fn journal(node: &Node, key: &str) -> Option<Value> {
    get(node, &format!("{JOURNAL}{key}")).and_then(|v| serde_json::from_slice(&v).ok())
}

fn save(node: &Node, j: &Value) -> Result<(), String> {
    put(node, &format!("{JOURNAL}{}", j["key"].as_str().unwrap_or("")), j.to_string().as_bytes())
}

fn journals(node: &Node) -> Vec<Value> {
    let mut all: Vec<Value> = node
        .app
        .store
        .read(|r| r.scan_prefix(arcade_app::META, JOURNAL.as_bytes()))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, v)| serde_json::from_slice(&v).ok())
        .collect();
    all.sort_by_key(|j| j["at"].as_u64().unwrap_or(0));
    all
}

/// The signed transactions, commit first: each as a u32 length (little-endian) and its bytes.
fn pack(txs: &[Vec<u8>]) -> Vec<u8> {
    let mut v = Vec::new();
    for t in txs {
        v.extend_from_slice(&(t.len() as u32).to_le_bytes());
        v.extend_from_slice(t);
    }
    v
}

fn unpack(b: &[u8]) -> Option<Vec<Vec<u8>>> {
    let (mut i, mut out) = (0, Vec::new());
    while i < b.len() {
        let n = u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize;
        out.push(b.get(i + 4..i + 4 + n)?.to_vec());
        i += 4 + n;
    }
    Some(out)
}

/// Whether `p` takes Taproot ord inscriptions (Litecoin), rather than Doginals.
pub fn taproot(p: &ChainParams) -> bool {
    arcade_ledger::ord::dialect(p) == arcade_ledger::ord::Dialect::Ord && p.format.segwit
}

/// The Taproot (Ord dialect) chains inscriptions are written to from here: Litecoin (its main net, testnet and the
/// tests' regtest), Bitcoin testnet4 (Martin, 2026-12-08), Junkcoin (Junkinals: ord's Taproot envelope, as
/// junk-inscriber writes it) and Bitcoin itself, with ord's own 10,000-sat postage and Bitcoin's dust rule
/// (arcade_wallet::ordtap::postage_on; review of PR 120, M5, asked for Bitcoin's own numbers before it was allowed).
pub const TAPROOT_WRITES: &[&str] = &["ltc", "ltctest", "ltcreg", "btctest", "btc", "jkc"];

/// Whether `p` takes ord inscriptions from here: a scriptSig ord chain (Doginals), or a Taproot chain of
/// [`TAPROOT_WRITES`].
fn writable(p: &ChainParams) -> Result<(), String> {
    if arcade_ledger::ord::ord_start(p).is_none() || (arcade_ledger::ord::dialect(p) == arcade_ledger::ord::Dialect::Ord && !taproot(p)) {
        return Err(format!("{} has no ord inscriptions written here (Doginals chains, Litecoin, Bitcoin and Junkcoin)", p.name));
    }
    if arcade_ledger::ord::dialect(p) == arcade_ledger::ord::Dialect::Ord && !TAPROOT_WRITES.contains(&p.net) {
        return Err(format!(
            "{} inscriptions aren't written here: only Doginals chains, Litecoin, Bitcoin and Junkcoin",
            p.name
        ));
    }
    Ok(())
}

/// The chain an inscription is written to: a scriptSig ord chain or Litecoin, installed or borrowed here.
pub fn chain(node: &Node, key: &str) -> Result<&'static ChainParams, String> {
    let p = crate::chains::find(key.trim()).ok_or_else(|| format!("unknown chain {key}"))?;
    writable(p)?;
    if !crate::borrow::is_borrowed(p.key) && !crate::chains::kept(node, p) {
        return Err(format!("{} is neither installed nor borrowed here: inscribing spends this arcade's own coins of it", p.name));
    }
    Ok(p)
}

/// The fee rate and the change's dust limit an inscription is written at on `p` (Litecoin: never under 1 litoshi a
/// vbyte, chikun.market's lowest).
fn rates(p: &ChainParams) -> (u64, u64) {
    let fp = crate::coinsend::fee_policy(p);
    let rate = fp.fallback_per_kb.max(fp.floor_per_kb);
    (if taproot(p) { rate.max(arcade_wallet::ordtap::MIN_PER_KB) } else { rate }, fp.dust)
}

/// [`rates`], except that a Taproot chain (Litecoin, Bitcoin, Junkcoin) pays what the network asks now, never under 1
/// satoshi a vbyte: borrowed, what its lenders estimate (as a send does, and as chikun.market takes the network's
/// recommended rate); installed, what this arcade's own pool of that chain says (crate::coinsend::pool_rate), the
/// chain's fallback rate only when the pool gives no estimate (review of #137: Bitcoin paid a fixed 20 sat/vB).
fn rates_at(node: &Node, p: &ChainParams) -> (u64, u64) {
    let (rate, dust) = rates(p);
    if taproot(p) && crate::borrow::is_borrowed(p.key) {
        return (crate::borrow::fee_rate(node, p).max(arcade_wallet::ordtap::MIN_PER_KB), dust);
    }
    if taproot(p) {
        if let Some(r) = crate::coinsend::pool_rate(node, p) {
            return (r.max(arcade_wallet::ordtap::MIN_PER_KB), dust);
        }
    }
    (rate, dust)
}

/// An envelope's optional fields, Litecoin only: metadata (ord tag 5, CBOR) and a metaprotocol (tag 7).
#[derive(Clone, Debug, Default)]
pub struct Extra {
    pub metadata: Option<Vec<u8>>,
    pub metaprotocol: Option<String>,
    /// The parent's id (tag 3): an inscription this wallet holds, whose coin the reveal spends and gives back.
    pub parent: Option<String>,
    /// A payment the last reveal makes too, in its output 1: (address, amount). A launch's priced mint on a coin
    /// chain pays the price in the transaction that finishes it (arcade_ledger::ordlaunch). Doginals chains only.
    pub pay: Option<(String, u64)>,
    /// A caller's own mark for one inscription of many alike (a "Mint N" batch item): it goes into the journal key
    /// only, never on chain, so N identical bodies to one address are N inscriptions, and the same mark asked again
    /// finishes the one it started. None: identical requests are one inscription, as before.
    pub nonce: Option<String>,
    /// Coin control (`ord.inscribe` coins): the commit spends exactly these of the wallet's free coins and no other.
    pub coins: Option<Vec<arcade_chain::OutPoint>>,
    /// A mint job's own coin (crate::mintjob): the commit spends exactly it (a confirmed coin of the job, or the change
    /// of the job's last commit, still waiting), change back to the same address. Never from a request.
    pub utxos: Option<Vec<Utxo>>,
}

impl Extra {
    /// From a request: `metadata` (any JSON, written as CBOR, as chikun.market does) and `metaprotocol` (text).
    pub fn of(req: &Value) -> Extra {
        Extra {
            metadata: Some(&req["metadata"]).filter(|v| !v.is_null()).map(cbor),
            metaprotocol: req["metaprotocol"].as_str().map(str::trim).filter(|m| !m.is_empty()).map(String::from),
            parent: req["parent"].as_str().map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty()),
            pay: None,
            nonce: req["nonce"].as_str().map(str::trim).filter(|n| !n.is_empty()).map(String::from),
            coins: None,
            utxos: None,
        }
    }

    /// With a payment in the last reveal (a priced mint).
    pub fn paying(mut self, to: &str, amount: u64) -> Extra {
        self.pay = (amount > 0).then(|| (to.to_string(), amount));
        self
    }

    fn is_empty(&self) -> bool {
        self.metadata.is_none() && self.metaprotocol.is_none() && self.parent.is_none()
    }

    /// The envelope's fields; `parent` is [`Extra::parent_field`]'s.
    fn fields<'a>(&'a self, ctype: &'a str, parent: Option<&'a [u8]>) -> arcade_wallet::ordtap::Fields<'a> {
        arcade_wallet::ordtap::Fields { content_type: ctype.as_bytes(), metadata: self.metadata.as_deref(), metaprotocol: self.metaprotocol.as_deref().map(str::as_bytes), parent }
    }

    fn parent_field(&self) -> Result<Option<Vec<u8>>, String> {
        let Some(id) = &self.parent else { return Ok(None) };
        arcade_ledger::sites::is_inscription_id(id).then(|| arcade_wallet::ordtap::id_field(id)).flatten().map(Some).ok_or_else(|| "parent: give an inscription id (<txid>i<n>)".into())
    }
}

/// JSON as CBOR (RFC 8949): null, booleans, integers, floats (64-bit), text, arrays and maps with text keys.
pub fn cbor(v: &Value) -> Vec<u8> {
    fn head(o: &mut Vec<u8>, major: u8, n: u64) {
        let m = major << 5;
        match n {
            0..=23 => o.push(m | n as u8),
            24..=0xff => o.extend_from_slice(&[m | 24, n as u8]),
            0x100..=0xffff => {
                o.push(m | 25);
                o.extend_from_slice(&(n as u16).to_be_bytes());
            }
            0x1_0000..=0xffff_ffff => {
                o.push(m | 26);
                o.extend_from_slice(&(n as u32).to_be_bytes());
            }
            _ => {
                o.push(m | 27);
                o.extend_from_slice(&n.to_be_bytes());
            }
        }
    }
    fn put(o: &mut Vec<u8>, v: &Value) {
        match v {
            Value::Null => o.push(0xf6),
            Value::Bool(b) => o.push(if *b { 0xf5 } else { 0xf4 }),
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    head(o, 0, u);
                } else if let Some(i) = n.as_i64() {
                    head(o, 1, (-1 - i) as u64);
                } else {
                    o.push(0xfb);
                    o.extend_from_slice(&n.as_f64().unwrap_or(0.0).to_be_bytes());
                }
            }
            Value::String(t) => {
                head(o, 3, t.len() as u64);
                o.extend_from_slice(t.as_bytes());
            }
            Value::Array(a) => {
                head(o, 4, a.len() as u64);
                a.iter().for_each(|x| put(o, x));
            }
            Value::Object(m) => {
                head(o, 5, m.len() as u64);
                for (k, x) in m {
                    head(o, 3, k.len() as u64);
                    o.extend_from_slice(k.as_bytes());
                    put(o, x);
                }
            }
        }
    }
    let mut o = Vec::new();
    put(&mut o, v);
    o
}

/// What inscribing `body` costs on `p`: reveals and transactions, every fee, the inscription's coin (postage) and
/// the total; how many blocks the reveals wait for at most (25 go out at a time).
pub fn quote(p: &ChainParams, ctype: &str, body: &[u8], x: &Extra) -> Result<Value, String> {
    quote_at(p, ctype, body, x, rates(p).0)
}

/// [`quote`] at fee rate `per_kb`.
fn quote_at(p: &ChainParams, ctype: &str, body: &[u8], x: &Extra, per_kb: u64) -> Result<Value, String> {
    size_ok(p, body)?;
    if taproot(p) {
        return quote_tap(p, ctype, body, x, per_kb);
    }
    if !x.is_empty() {
        return Err("metadata, a metaprotocol and a parent are written on Litecoin, Bitcoin and Junkcoin only: a Doginal carries its content type alone".into());
    }
    let postage = crate::swaps::POSTAGE;
    let fees = arcade_wallet::ordwrite::doginal_fees(p, ctype, body, postage, per_kb)?;
    // The commit: one or two coins in, the lock and the change out.
    let commit = arcade_wallet::tx::fee_for_size(p, 10 + 2 * 148 + 2 * 34, per_kb);
    let price = x.pay.as_ref().map(|(_, v)| *v).unwrap_or(0);
    // A price the network would never relay is refused here, where a mint is quoted and reviewed, before any commit.
    price_ok(p, x)?;
    // A priced mint's last reveal has a second output (on the Dogecoin family 0.01 more when it is under 0.01).
    let fee = commit + fees.iter().sum::<u64>() + if price > 0 { arcade_wallet::tx::fee_for_size(p, 34, per_kb) + arcade_wallet::ordwrite::soft_dust_fee(p, price) } else { 0 };
    let txs = fees.len() + 1;
    Ok(json!({
        "chain": p.key,
        "unit": crate::explorer::unit(p),
        "bytes": body.len(),
        "content_type": ctype,
        "pieces": body.len().div_ceil(arcade_wallet::ordwrite::PIECE),
        "reveals": fees.len(),
        "transactions": txs,
        "fee": fee,
        "postage": postage,
        "total": fee + postage + price,
        "price": price,
        "fee_per_kb": per_kb,
        "rounds": txs.div_ceil(crate::chainlimit::LIMIT),
        "format": "doginals",
        "max_file_bytes": max_bytes(p),
    }))
}

/// A Legacy (P2PKH) address's output script, for sizes.
const LEGACY: [u8; 25] = [0x76, 0xa9, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x88, 0xac];

/// A Litecoin quote: one commit and one reveal, the reveal's fee by its vsize (to a P2TR address, the longest usual
/// output), the commit's for two inputs; the most one reveal takes (`max_bytes`, Litecoin's 400,000 weight units).
fn quote_tap(p: &ChainParams, ctype: &str, body: &[u8], x: &Extra, per_kb: u64) -> Result<Value, String> {
    use arcade_wallet::ordtap;
    let parent = x.parent_field()?;
    let f = x.fields(ctype, parent.as_deref());
    // Under a parent: its coin's and the fee coin's scripts at their largest (Legacy).
    let (reveal, weight) = match parent {
        Some(_) => ordtap::reveal_fee_under(p, &f, body, 34, &[0; 25], &[0; 25], per_kb).map(|(fee, w)| (fee.max(ordtap::dust_on(p, &LEGACY)), w))?,
        None => ordtap::reveal_fee(p, &f, body, 34, per_kb)?,
    };
    // The commit: two coins in (Legacy at their largest), the lock (P2TR) and the change out.
    let commit = arcade_wallet::tx::fee_for_size(p, 10 + 2 * 148 + 43 + 34, per_kb);
    let fee = commit + reveal;
    // To this wallet's Legacy address unless asked otherwise: the chain's postage there (ord's 10,000 sats on Bitcoin; on
    // Litecoin and Junkcoin their dust limit, 5,460).
    let postage = ordtap::postage_on(p, &LEGACY);
    Ok(json!({
        "chain": p.key,
        "unit": crate::explorer::unit(p),
        "bytes": body.len(),
        "content_type": ctype,
        "pieces": body.len().div_ceil(ordtap::PUSH),
        "reveals": 1,
        "transactions": 2,
        "fee": fee,
        "postage": postage,
        "total": fee + postage,
        "fee_per_kb": per_kb,
        "fee_per_vbyte": per_kb as f64 / 1000.0,
        "weight": weight,
        "vsize": ordtap::vsize(weight),
        "max_bytes": ordtap::max_body(p, &f),
        "rounds": 1,
        "format": "ord",
        "max_file_bytes": max_bytes(p),
    }))
}

/// A payment in the last reveal must be an output the chain relays (at least its dust limit): the commit goes out
/// first, and a reveal refused for a dust output leaves the postage, the price and the fees locked (review of PR 115,
/// 2026-12-07).
fn price_ok(p: &ChainParams, x: &Extra) -> Result<(), String> {
    arcade_wallet::ordwrite::pay_output_ok(x.pay.as_ref().map(|(_, v)| *v), rates(p).1)
        .map_err(|e| format!("{e} (on {}: the launch's price is too small to be paid there)", p.name))
}

/// The smallest price a launch on `p` can ask and still be paid: the chain's dust limit.
pub fn least_price(p: &ChainParams) -> u64 {
    rates(p).1
}

/// The quote for a request: {chain, data, encoding?, contenttype, metadata?, metaprotocol?}. With no data, only what
/// the chain takes: {chain, unit, format, max_file_bytes}, so a window learns the most one file inscribes at on that
/// chain before it reads (or sends) one.
pub fn estimate(node: &Node, chain_key: &str, ctype: &str, body: &[u8], x: &Extra) -> Result<Value, String> {
    let p = crate::chains::find(chain_key.trim()).ok_or_else(|| format!("unknown chain {chain_key}"))?;
    writable(p)?;
    if body.is_empty() {
        return Ok(limits(p));
    }
    quote_at(p, ctype, body, x, rates_at(node, p).0)
}

fn journal_key(sha: &str, chain: &str, ctype: &str, to: &str, x: &Extra) -> String {
    let mut m = format!("{ctype}\n{to}");
    // Metadata and a metaprotocol make another inscription (none: the key as before).
    if !x.is_empty() {
        m.push_str(&format!("\n{}\n{}", hex::encode(x.metadata.as_deref().unwrap_or_default()), x.metaprotocol.as_deref().unwrap_or("")));
    }
    if let Some(id) = &x.parent {
        m.push_str(&format!("\nparent {id}"));
    }
    if let Some((a, v)) = &x.pay {
        m.push_str(&format!("\npay {a} {v}"));
    }
    if let Some(n) = &x.nonce {
        m.push_str(&format!("\nnonce {n}"));
    }
    let mix = hex::encode(&Sha256::digest(m.as_bytes())[..8]);
    format!("{sha}:{chain}:{mix}")
}

/// Inscribe `body` (`ctype`) on `chain_key`, to `to` (an address of that chain; none: this wallet's own).
/// `name`: the file's name, kept here for the Inscribe tab's list only (never on chain).
pub fn inscribe(node: &Node, chain_key: &str, ctype: &str, body: &[u8], to: Option<&str>, name: Option<&str>, x: &Extra) -> Result<Value, String> {
    let p = chain(node, chain_key)?;
    size_ok(p, body)?;
    if !taproot(p) && !x.is_empty() {
        return Err("metadata, a metaprotocol and a parent are written on Litecoin, Bitcoin and Junkcoin only: a Doginal carries its content type alone".into());
    }
    if taproot(p) && x.pay.is_some() {
        return Err(format!("a priced mint isn't built for {} here yet (Doginals chains only)", p.name));
    }
    price_ok(p, x)?;
    if let Some(n) = &x.nonce {
        if n.len() > 128 || !n.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("nonce: 1 to 128 printable characters, no spaces".into());
        }
    }
    let pay_to = match &x.pay {
        Some((a, v)) => Some((*v, crate::coinsend::pay_script(p, a).map_err(|e| format!("the payee: {e}"))?)),
        None => None,
    };
    let to = to.map(str::trim).filter(|t| !t.is_empty());
    locked(|| {
        let (sk, pk) = crate::swaps::wallet_key(node, p)?;
        let own = crate::swaps::p2pkh_of(&pk);
        let to_script = match to {
            Some(a) => crate::coinsend::pay_script(p, a)?,
            None => own.clone(),
        };
        let to_text = to.map(str::to_string).unwrap_or_else(|| arcade_ledger::address::base58check(p.p2pkh_version, &arcade_ledger::address::hash160(&pk.serialize())));
        let sha = hex::encode(Sha256::digest(body));
        let key = journal_key(&sha, p.key, ctype, &to_text, x);
        if let Some(mut j) = journal(node, &key) {
            // A commit that never went out (refused) whose coin is gone since: nothing of it is anywhere; void it.
            if j["void"] != true && j["sent"].as_u64().unwrap_or(0) == 0 && !j["error"].is_null() {
                let dead = get(node, &format!("{RAWS}{key}")).and_then(|b| unpack(&b)).and_then(|r| r.first().and_then(|c| Tx::parse_with(c, &p.format).ok())).is_some_and(|c| dead_commit(node, p, &c));
                if dead {
                    j["void"] = json!(true);
                    j["stopped"] = json!(true);
                    j["done"] = json!(true);
                }
            }
            if !set_aside(node, &mut j)? {
                return advance(node, &mut j, FIRST);
            }
        }
        let (per_kb, dust) = rates_at(node, p);
        // The parent's coin, before anything is built: "parent: ..." says nothing was sent or paid.
        let parent_id = x.parent_field()?;
        let parent = match &x.parent {
            Some(id) => {
                if !crate::coinsend::own_scripts(node, p)?.iter().any(|(_, s)| *s == to_script) {
                    return Err("parent: a child is inscribed to this wallet's own address (send it on afterwards)".into());
                }
                Some(crate::ordsend::parent_coin(node, p, id).map_err(|e| format!("parent: {e}"))?)
            }
            None => None,
        };
        let (keys, change, coins) = match (&x.utxos, &x.coins) {
            // A mint job's coin: its own key's address, change back there for the job's next mint.
            (Some(u), _) => (vec![sk], own.clone(), u.clone()),
            // Coin control: exactly the coins asked, each a free coin of this wallet (none frozen, none holding an
            // inscription, tokens or dunes, none a mint job's).
            (None, Some(ops)) => {
                let (keys, change, free) = wallet_coins(node, p)?;
                let mut picked = Vec::with_capacity(ops.len());
                for op in ops {
                    let c = free.iter().find(|c| c.outpoint == *op).ok_or_else(|| format!("coin {}:{} can't be spent here: not this wallet's, spent, frozen, held for a job or holding an inscription, tokens or dunes", op.txid.to_hex(), op.vout))?;
                    picked.push(c.clone());
                }
                if picked.is_empty() {
                    return Err("coins: give at least one".into());
                }
                (keys, change, picked)
            }
            _ => {
                let (keys, change, mut free) = wallet_coins(node, p)?;
                let waiting = waiting_change(node, p, &change);
                // Enough for this one (its quote, and a margin for a rate that rose): only it, so the files of a run
                // are one row in the order sent. Otherwise every coin, that change too.
                let need = quote_at(p, ctype, body, x, per_kb).ok().and_then(|q| q["total"].as_u64()).map(|t| t + t / 4 + 1_000_000);
                match (need, waiting.last()) {
                    (Some(n), Some(c)) if c.value >= n => (keys, change, vec![c.clone()]),
                    _ => {
                        free.extend(waiting);
                        (keys, change, free)
                    }
                }
            }
        };
        let now = arcade_app::now() as u32;
        // (commit, reveals, their txids, what the reveals pay, postage, format)
        let (commit, reveals, rtxids, rfees, postage, format) = if taproot(p) {
            let postage = arcade_wallet::ordtap::postage_on(p, &to_script);
            let f = x.fields(ctype, parent_id.as_deref());
            let g = match &parent {
                Some((coin, held_by)) => {
                    let keys: Vec<_> = keys.iter().chain(held_by).copied().collect();
                    arcade_wallet::ordtap::inscribe_under(p, &sk, &keys, &coins, &change, &f, body, &to_script, postage, coin, per_kb, dust, now)?
                }
                None => arcade_wallet::ordtap::inscribe(p, &sk, &keys, &coins, &change, &f, body, &to_script, postage, per_kb, dust, now)?,
            };
            (g.commit, vec![g.reveal], vec![g.txid], g.reveal_fee, postage, "ord")
        } else {
            let pay = pay_to.as_ref().map(|(v, s)| (*v, s.as_slice()));
            let g = arcade_wallet::ordwrite::doginal_paying(p, &sk, &keys, &coins, &change, ctype, body, &to_script, crate::swaps::POSTAGE, pay, per_kb, dust, now)?;
            let fees = g.fees.iter().sum::<u64>();
            (g.commit, g.reveals, g.txids, fees, crate::swaps::POSTAGE, "doginals")
        };
        // The commit goes first and must go now: until it is out, the coins it spends are still the wallet's.
        let row = crate::msgsvc::projected_row(node, p, &commit);
        if !crate::chainlimit::fits(row) {
            return Err(format!("{} of this wallet's transactions are waiting in a row on {}; inscribe again after the next block", row.saturating_sub(1), p.name));
        }
        let commit_in: u64 = commit.inputs.iter().filter_map(|x| coins.iter().find(|c| c.outpoint == x.prevout).map(|c| c.value)).sum();
        let commit_fee = commit_in.saturating_sub(commit.outputs.iter().map(|o| o.value).sum());
        let mut raws = vec![commit.raw.clone()];
        raws.extend(reveals.iter().cloned());
        put(node, &format!("{RAWS}{key}"), &pack(&raws))?;
        let mut txids = vec![commit.txid.to_hex()];
        txids.extend(rtxids.iter().map(|t| t.to_hex()));
        let mut j = json!({
            "key": key, "chain": p.key, "content_type": ctype, "sha256": sha, "bytes": body.len(), "to": to_text,
            "id": format!("{}i0", rtxids[0].to_hex()), "txids": txids, "total": raws.len(), "sent": 0, "waiting": 0,
            "fee": commit_fee + rfees, "postage": postage, "done": false, "error": Value::Null,
            "at": arcade_app::now(), "name": name.map(|n| n.chars().take(120).collect::<String>()), "format": format,
            "metaprotocol": x.metaprotocol, "parent": x.parent, "metadata_bytes": x.metadata.as_ref().map(Vec::len),
            // Whose key locks and signs it: a Stop's refund is that account's, whichever is in use by then.
            "account": node.app.active_account(),
        });
        // The commit's change (what a mint job spends next, crate::mintjob): its output to the change address, after the
        // lock and, under a parent, the coin that is the reveal's fee.
        if let Some(v) = commit.outputs.iter().enumerate().skip(if parent.is_some() { 2 } else { 1 }).find(|(_, o)| o.script_pubkey == change).map(|(i, _)| i) {
            j["change"] = json!(format!("{}:{v}", commit.txid.to_hex()));
            j["change_value"] = json!(commit.outputs[v].value);
        }
        save(node, &j)?;
        advance(node, &mut j, FIRST)
    })
}

/// This arcade's own inscriptions on `p` to address `to` that are on their way: asked for here, not stopped or void,
/// and not yet seen whole in a block. Each as (inscription id, its body when one reveal carries all of it). For
/// counting a wallet's own mints of a launch that no block has taken yet (crate::arcnamesvc::coin_mints_mine).
pub fn own_waiting(node: &Node, p: &ChainParams, to: &str) -> Vec<(String, Vec<u8>)> {
    journals(node).into_iter().filter(|j| j["chain"] == p.key && j["to"] == to && j["void"] != true && j["stopped"] != true && j["confirmed"] != true).filter_map(|j| {
        let id = j["id"].as_str()?.to_string();
        let raws = get(node, &format!("{RAWS}{}", j["key"].as_str()?)).and_then(|b| unpack(&b))?;
        // Commit, then the reveals: a body in one reveal is read from it as the index will read it.
        let body = match raws.as_slice() {
            [_, reveal] => Tx::parse_with(reveal, &p.format).ok().and_then(|tx| match arcade_ledger::ord::dialect(p) {
                arcade_ledger::ord::Dialect::Ord => arcade_ledger::ordwit::envelopes(&tx).into_iter().next().and_then(|e| e.body),
                d => arcade_ledger::ord::start(&tx.inputs.first()?.script_sig, d).map(|(_, _, r)| r.body),
            }),
            _ => None,
        };
        Some((id, body.unwrap_or_default()))
    }).collect()
}

/// Whether an inscription asked again is written anew: a void one (never confirmed: its coin was spent first), or one
/// stopped before it was all out (never inscribed). Such a journal is kept in the list under a key of its own, with
/// its signed transactions (a pending sweep can still be sent from it), and `true` is returned: sign it anew. Any
/// other is finished from where it is (`false`).
fn set_aside(node: &Node, j: &mut Value) -> Result<bool, String> {
    let label = if j["void"] == true {
        "void"
    } else if j["stopped"] == true && j["confirmed"] != true {
        "stopped"
    } else {
        return Ok(false);
    };
    let key = j["key"].as_str().unwrap_or("").to_string();
    let old = format!("{key}~{label}~{}", j["at"].as_u64().unwrap_or(0));
    if let Some(r) = get(node, &format!("{RAWS}{key}")) {
        put(node, &format!("{RAWS}{old}"), &r)?;
    }
    j["key"] = json!(old);
    save(node, j)?;
    Ok(true)
}

/// The commit's coins as wallet.send finds them (crate::coinsend::own_spend): every address kind of the wallet's key
/// with the most to spend, each kind's own key, change to its preferred kind's address; coins carrying an inscription
/// left out (crate::ordsafe). Borrowed chains from the lenders (crate::borrow::spendable), installed ones from here:
/// not spent by a waiting transaction and not an immature coinbase.
fn wallet_coins(node: &Node, p: &'static ChainParams) -> Result<(Vec<arcade_wallet::SecretKey>, Vec<u8>, Vec<Utxo>), String> {
    let own = if crate::borrow::is_borrowed(p.key) && !crate::arcsvc::runs(p) {
        crate::coinsend::own_spend(node, p, None, None, true, |sc| Ok(crate::borrow::spendable(node, p, sc)))?
    } else {
        let tip = node.chain.tip(p.chain_no).map_err(|e| e.to_string())?.map(|t| t.height).unwrap_or(0);
        let arc = crate::arcsvc::runs(p);
        crate::coinsend::own_spend(node, p, None, None, true, |sc: &[u8]| -> Result<Vec<Utxo>, String> {
            let mut out = Vec::new();
            for (op, value, _) in node.chain.coins_for_script(p, sc).map_err(|e| e.to_string())? {
                let waiting = if arc { crate::arcsvc::spender(&op).is_some() || !crate::arcsvc::unspent(&op) } else { node.chain.mempool_spender(p.chain_no, &op).map_err(|e| e.to_string())?.is_some() };
                if waiting || node.pending_spent.lock().unwrap().contains(&op) {
                    continue;
                }
                if node.chain.coin(p, &op).map_err(|e| e.to_string())?.is_some_and(|c| c.coinbase && c.height + p.coinbase_maturity > tip) {
                    continue;
                }
                out.push(Utxo { outpoint: op, value, script: sc.to_vec() });
            }
            Ok(out)
        })?
    };
    let o = own.ok_or("this wallet has no address on that chain")?;
    // A borrowed chain's lenders can list a coin a block after it was spent: never one an inscription sent from here
    // already spends (its commit), or the new commit spends a coin that is gone and never confirms.
    let used = own_spent(node, p);
    let void = void_txids(node, p);
    let coins = o.coins.into_iter().filter(|c| !used.contains(&c.outpoint) && !void.contains(&c.outpoint.txid)).collect();
    // Frozen coins and those a mint job holds (crate::coinctl::frozen) stay out, as from every send.
    let coins = crate::coinctl::unfrozen(node, p, coins, |c: &Utxo| c.outpoint);
    Ok((o.keys, o.change.1, crate::ordsafe::keep_free(node, p, coins)))
}

/// The change of this arcade's inscription commits on `p` that are waiting for a block (in the pool, nothing spending
/// them), oldest first: a run's next file pays from the last one, so the files go out as one row (the row's limit,
/// crate::chainlimit, holds the rest for the next block). Never a coin another commit of ours spends, one frozen by hand
/// or held by a mint job (crate::coinctl::frozen: that change is the job's next mint), nor change to another address
/// than `change` (made under another account or address type: this wallet's keys in use don't sign for it).
fn waiting_change(node: &Node, p: &ChainParams, change: &[u8]) -> Vec<Utxo> {
    if crate::arcsvc::own(p) {
        return Vec::new();
    }
    let borrowed = crate::borrow::is_borrowed(p.key);
    let used = own_spent(node, p);
    let spent = if borrowed { crate::borrow::waiting_spent(p.key) } else { Default::default() };
    let pool = if borrowed { crate::borrow::pool_txs(p) } else { Vec::new() };
    let frozen = crate::coinctl::frozen(node, p);
    let mut out = Vec::new();
    for j in journals(node).into_iter().filter(|j| j["chain"] == p.key && j["void"] != true && j["stopped"] != true && j["sent"].as_u64().unwrap_or(0) > 0) {
        let Some((txid, vout)) = j["change"].as_str().and_then(|c| c.split_once(':')) else { continue };
        let (Ok(txid), Ok(vout)) = (arcade_chain::Hash256::from_hex(txid), vout.parse::<u32>()) else { continue };
        let op = arcade_chain::OutPoint { txid, vout };
        let commit = if borrowed {
            pool.iter().find(|t| t.txid == txid).cloned()
        } else {
            node.chain.mempool_tx(p.chain_no, &txid).ok().flatten().and_then(|raw| Tx::parse_with(&raw, &p.format).ok())
        };
        let Some(coin) = commit.and_then(|t| t.outputs.get(vout as usize).cloned()).filter(|o| o.script_pubkey == change) else { continue };
        let free = if borrowed { !spent.contains(&op) } else { node.chain.mempool_spender(p.chain_no, &op).ok().flatten().is_none() };
        if free && !used.contains(&op) && !frozen.contains(&op) && !node.pending_spent.lock().unwrap().contains(&op) {
            out.push(Utxo { outpoint: op, value: coin.value, script: coin.script_pubkey });
        }
    }
    out
}

/// The coins the commits of this arcade's inscriptions on `p` spend, for every one that went out (void ones too: their
/// coin was spent by another transaction).
fn own_spent(node: &Node, p: &ChainParams) -> std::collections::HashSet<arcade_chain::OutPoint> {
    let mut out = std::collections::HashSet::new();
    for j in journals(node).into_iter().filter(|j| j["chain"] == p.key && (j["sent"].as_u64().unwrap_or(0) > 0 || j["void"] == true)) {
        let Some(raws) = get(node, &format!("{RAWS}{}", j["key"].as_str().unwrap_or(""))).and_then(|b| unpack(&b)) else { continue };
        if let Some(tx) = raws.first().and_then(|r| Tx::parse_with(r, &p.format).ok()) {
            out.extend(tx.inputs.iter().map(|i| i.prevout));
        }
    }
    out
}

/// The transactions of this arcade's void inscriptions on `p`: never on the chain, so a pool that took one (a lender
/// still installing, say) may list its outputs, which are no coins at all.
fn void_txids(node: &Node, p: &ChainParams) -> std::collections::HashSet<arcade_chain::Hash256> {
    journals(node)
        .into_iter()
        .filter(|j| j["chain"] == p.key && j["void"] == true)
        // Those a block holds (`mined`, counted in order) are on the chain; a Litecoin stop after a refused reveal
        // names its void ones (the reveal only).
        .flat_map(|j| match j["void_txids"].as_array() {
            Some(v) => v.clone(),
            None => j["txids"].as_array().map(|t| t.iter().skip(j["mined"].as_u64().unwrap_or(0) as usize).cloned().collect()).unwrap_or_default(),
        })
        .filter_map(|t| t.as_str().and_then(|t| arcade_chain::Hash256::from_hex(t).ok()))
        .collect()
}

/// Whether commit `tx` can never confirm: a coin it spends was spent by another transaction in a block, or is an
/// output of a void inscription's transaction.
fn dead_commit(node: &Node, p: &ChainParams, tx: &Tx) -> bool {
    let void = void_txids(node, p);
    tx.inputs.iter().any(|i| void.contains(&i.prevout.txid)) || spent_elsewhere(node, p, tx)
}

/// Whether a coin the commit `tx` spends is spent by another transaction in a block (the Explorer's lookup: a
/// lender's, on a borrowed chain). Such a commit never confirms.
fn spent_elsewhere(node: &Node, p: &ChainParams, tx: &Tx) -> bool {
    tx.inputs.iter().any(|i| {
        crate::explorer::handle(node, "explorer.tx", &json!({"chain": p.key, "txid": i.prevout.txid.to_hex()})).ok().is_some_and(|v| {
            v["outputs"].as_array().and_then(|o| o.iter().find(|o| o["vout"].as_u64() == Some(i.prevout.vout as u64))).is_some_and(|o| {
                o["spent_by"]["txid"].as_str().is_some_and(|t| t != tx.txid.to_hex())
            })
        })
    })
}

/// What the inscriber asks of the network, behind one seam so the journal's steps are tested without one.
trait Net {
    /// Whether `tx` is in a pool or a block, as far as this arcade knows cheaply (no Explorer round trip).
    fn known(&self, p: &'static ChainParams, tx: &Tx) -> bool;
    /// [`Net::known`], or a block holds it by the Explorer's lookup (a lender's, on a borrowed chain): for a Stop,
    /// which must not give up on a transaction that is out.
    fn seen(&self, p: &'static ChainParams, tx: &Tx) -> bool;
    /// One of the inscription's transactions out (a borrowed chain: back once one lender takes it).
    fn relay(&self, p: &'static ChainParams, tx: &Tx) -> Result<(), String>;
    /// Where `tx` would stand in this wallet's row of waiting transactions (crate::chainlimit).
    fn row(&self, p: &'static ChainParams, tx: &Tx) -> usize;
    /// Whether commit `tx` can never confirm ([`dead_commit`]).
    fn dead(&self, p: &'static ChainParams, tx: &Tx) -> bool;
    /// The signed sweep of the coin `raws[sent - 1]` locked for job `j`'s `raws[sent]`, back to the account whose key
    /// locked it (crate::jobkey), and its fee. Err, with nothing signed, when that account is not here.
    fn sweep(&self, p: &'static ChainParams, j: &Value, raws: &[Vec<u8>], sent: usize) -> Result<(Vec<u8>, u64), String>;
    /// Whether that locked coin is still there: Some(true) no block spends it, Some(false) a block read here shows what
    /// did, None can't tell now (nobody's word alone ends a refund).
    fn locked(&self, p: &'static ChainParams, j: &Value, raws: &[Vec<u8>], sent: usize) -> Option<bool>;
    /// A sweep out, as any send of this wallet.
    fn send_sweep(&self, p: &'static ChainParams, tx: &Tx) -> Result<(), String>;
}

/// The network as it is.
struct Live<'a>(&'a Node);

impl Net for Live<'_> {
    fn known(&self, p: &'static ChainParams, tx: &Tx) -> bool {
        crate::ownwait::where_is(self.0, p, tx) != crate::ownwait::Where::Neither
    }

    fn seen(&self, p: &'static ChainParams, tx: &Tx) -> bool {
        self.known(p, tx)
            || (crate::borrow::is_borrowed(p.key)
                && crate::explorer::handle(self.0, "explorer.tx", &json!({"chain": p.key, "txid": tx.txid.to_hex()})).ok().is_some_and(|v| v["height"].as_u64().is_some_and(|h| h > 0)))
    }

    fn relay(&self, p: &'static ChainParams, tx: &Tx) -> Result<(), String> {
        crate::msgsvc::relay_tx_first(self.0, p, tx).map(|_| ())
    }

    fn row(&self, p: &'static ChainParams, tx: &Tx) -> usize {
        crate::msgsvc::projected_row(self.0, p, tx)
    }

    fn dead(&self, p: &'static ChainParams, tx: &Tx) -> bool {
        dead_commit(self.0, p, tx)
    }

    fn sweep(&self, p: &'static ChainParams, j: &Value, raws: &[Vec<u8>], sent: usize) -> Result<(Vec<u8>, u64), String> {
        let node = self.0;
        let (per_kb, _) = rates_at(node, p);
        // The key the job was started with, whichever account or path scheme is in use now; the coins go to that
        // account's address of today.
        let first = j["account"].as_str();
        if j["format"] == "ord" {
            // Litecoin: the commit is out, the reveal isn't; the commit's coin back by the key path.
            let (id, sk) = crate::jobkey::find(node, p, first, |k| arcade_wallet::ordtap::holds(p, k, &raws[sent - 1], &raws[sent])).ok_or_else(|| crate::jobkey::missing(first))?;
            let (_, to) = crate::swaps::account_key(node, p, &id)?;
            return arcade_wallet::ordtap::sweep(p, &sk, &raws[sent - 1], &raws[sent], &crate::swaps::p2pkh_of(&to), per_kb);
        }
        let l = lock_after(p, raws, sent)?;
        let want = arcade_wallet::ordwrite::lock_key(&l.redeem).ok_or("the lock's key can't be read")?;
        let (id, sk) = crate::jobkey::find_pub(node, p, first, want).ok_or_else(|| crate::jobkey::missing(first))?;
        let (_, to) = crate::swaps::account_key(node, p, &id)?;
        arcade_wallet::ordwrite::sweep_lock(p, &sk, l.coin, l.value, &l.redeem, l.drops, &crate::swaps::p2pkh_of(&to), per_kb, arcade_app::now() as u32)
    }

    fn locked(&self, p: &'static ChainParams, j: &Value, raws: &[Vec<u8>], sent: usize) -> Option<bool> {
        let coin = locked_coin(p, j, raws, sent)?;
        if crate::borrow::is_borrowed(p.key) {
            let mined = |t: &arcade_chain::Hash256| crate::borrow::depth(self.0, p, t) > 0;
            let refund = j["refund"].as_str().and_then(|h| hex::decode(h).ok()).and_then(|b| Tx::parse_with(&b, &p.format).ok());
            if refund.is_some_and(|t| mined(&t.txid)) {
                return Some(false);
            }
            let spender = crate::borrow::spender_of(self.0, p, &coin);
            return lock_state(p, &spender, mined, || crate::borrow::unspent_in_blocks(self.0, p, &coin));
        }
        let v = crate::explorer::handle(self.0, "explorer.tx", &json!({"chain": p.key, "txid": coin.txid.to_hex()})).ok()?;
        v["height"].as_u64().filter(|h| *h > 0)?;
        let out = v["outputs"].as_array()?.iter().find(|o| o["vout"].as_u64() == Some(coin.vout as u64))?;
        Some(out["spent_by"].is_null())
    }

    fn send_sweep(&self, p: &'static ChainParams, tx: &Tx) -> Result<(), String> {
        let node = self.0;
        if !crate::borrow::is_borrowed(p.key) {
            // A refund signed with another key than the lock's may wait in this arcade's own pool: it makes way for the
            // right one.
            for i in &tx.inputs {
                let Some(id) = node.chain.mempool_spender(p.chain_no, &i.prevout).ok().flatten().filter(|t| *t != tx.txid) else { continue };
                let waiting = node.chain.mempool_tx(p.chain_no, &id).ok().flatten().and_then(|raw| Tx::parse_with(&raw, &p.format).ok());
                if waiting.is_some_and(|t| !arcade_wallet::ordwrite::lock_signed(p, &t)) {
                    let _ = node.chain.mempool_remove(p, &id);
                }
            }
        }
        crate::msgsvc::relay_tx(node, p, tx).map(|_| ())
    }
}

/// [`Net::locked`] on a borrowed chain, from what spends the coin as crate::borrow::spender_of answers. A lender's "spent"
/// counts what waits in its pool too: only a spender in a block (`mined`) is the end.
/// Otherwise the refund is tried again while a lender says no block spends the coin (`in_blocks`).
fn lock_state(p: &ChainParams, spender: &Result<Option<Tx>, String>, mined: impl Fn(&arcade_chain::Hash256) -> bool, in_blocks: impl Fn() -> Option<bool>) -> Option<bool> {
    match spender {
        Ok(None) => Some(true),
        Ok(Some(t)) if mined(&t.txid) => Some(false),
        // Waiting from here: the right one is let be, one signed with another key is made anew.
        Ok(Some(t)) => (!arcade_wallet::ordwrite::lock_signed(p, t)).then_some(true),
        Err(_) => in_blocks().filter(|unspent| *unspent),
    }
}

/// The coin a Doginal's last sent transaction locked for the next one, and the redeem script that spends it (in the
/// next, unsent reveal).
struct Locked {
    coin: arcade_chain::OutPoint,
    value: u64,
    redeem: Vec<u8>,
    drops: usize,
}

fn lock_after(p: &ChainParams, raws: &[Vec<u8>], sent: usize) -> Result<Locked, String> {
    let (Some(last), Some(next)) = (sent.checked_sub(1).and_then(|i| raws.get(i)), raws.get(sent)) else {
        return Err("the inscription's signed transactions are no longer kept".into());
    };
    let last = Tx::parse_with(last, &p.format).map_err(|e| e.to_string())?;
    let (redeem, drops) = arcade_wallet::ordwrite::redeem_of(p, next).ok_or("the next reveal's redeem script can't be read")?;
    let lock = arcade_ledger::address::p2sh_script(&arcade_ledger::address::hash160(&redeem));
    let vout = last.outputs.iter().position(|o| o.script_pubkey == lock).ok_or("the last sent transaction doesn't pay that lock")?;
    Ok(Locked { coin: arcade_chain::OutPoint { txid: last.txid, vout: vout as u32 }, value: last.outputs[vout].value, redeem, drops })
}

/// The coin job `j`'s `raws[sent - 1]` locked for `raws[sent]`: a Doginal's as [`lock_after`] finds it, Litecoin's the one
/// its reveal spends.
fn locked_coin(p: &ChainParams, j: &Value, raws: &[Vec<u8>], sent: usize) -> Option<arcade_chain::OutPoint> {
    if j["format"] != "ord" {
        return lock_after(p, raws, sent).ok().map(|l| l.coin);
    }
    Some(Tx::parse_with(raws.get(sent)?, &p.format).ok()?.inputs.first()?.prevout)
}

/// A refusal that sending the same bytes again never gets past: consensus and script checks, standardness (dust, a
/// fee under the relay minimum, size), or a conflict with another waiting transaction. Anything else (a lender
/// unreachable or timing out, a parent not there yet, a full pool) is tried again.
fn final_refusal(e: &str) -> bool {
    let l = e.to_ascii_lowercase();
    let bad_txns = l.contains("bad-txns-") && !l.contains("missingorspent") && !l.contains("nonfinal") && !l.contains("premature");
    bad_txns
        || [
            "mandatory-script-verify-flag", "script-verify-flag", "dust", "min relay fee not met", "scriptsig-size", "scriptsig-not-pushonly",
            "scriptpubkey", "bare-multisig", "multi-op-return", "tx-size", "absurdly-high-fee", "max-fee-exceeded", "tx decode failed",
            "txn-mempool-conflict", "spent by another waiting transaction",
        ]
        .iter()
        .any(|k| l.contains(k))
}

/// A coin the transaction spends isn't there (yet): its parent still on its way to that node, or spent by another.
fn missing_inputs(e: &str) -> bool {
    let l = e.to_ascii_lowercase();
    ["missingorspent", "missing-inputs", "missing inputs", "missing_coin"].iter().any(|k| l.contains(k))
}

/// How long a job waits after its `tries`-th failed try before the background pass tries again: 30 s, doubling, at
/// most 10 minutes.
fn backoff(tries: u64) -> u64 {
    (15u64 << tries.min(6)).min(HEAL_AFTER)
}

/// Whether the background pass sends more of `j` now: unfinished, not refused for good, and not waiting out a
/// backoff after a failed try.
fn due(j: &Value, now: u64) -> bool {
    j["done"] != true && j["error"].is_null() && j["retry_at"].as_u64().unwrap_or(0) <= now
}

fn clear_retry(j: &mut Value) {
    if let Some(o) = j.as_object_mut() {
        for k in ["last_error", "tries", "retry_at"] {
            o.remove(k);
        }
    }
}

/// Send what fits, in order, from the first not yet out: at most `max` this call (the rest by [`run`]).
fn advance(node: &Node, j: &mut Value, max: usize) -> Result<Value, String> {
    advance_with(node, &Live(node), j, max)
}

fn advance_with(node: &Node, net: &dyn Net, j: &mut Value, max: usize) -> Result<Value, String> {
    if j["done"] == true {
        let mut v = view(node, j);
        v["note"] = json!("already inscribed: nothing was sent again");
        return Ok(v);
    }
    let key = j["key"].as_str().unwrap_or("").to_string();
    let p = crate::chains::find(j["chain"].as_str().unwrap_or("")).ok_or("the inscription's chain isn't known here")?;
    let raws = get(node, &format!("{RAWS}{key}")).and_then(|b| unpack(&b)).ok_or("the inscription's signed transactions are no longer kept")?;
    let mut sent = j["sent"].as_u64().unwrap_or(0) as usize;
    let before = sent;
    let now = arcade_app::now();
    while sent < raws.len() && sent - before < max {
        let tx = Tx::parse_with(&raws[sent], &p.format).map_err(|e| format!("a saved transaction doesn't parse ({e})"))?;
        // Already out (a restart between a send and its journal line): asked only for the first one this pass, as
        // asking a borrowed chain's lenders is a round trip each; a later one's send says so if it is.
        if sent == before && net.known(p, &tx) {
            sent += 1;
            continue;
        }
        let row = net.row(p, &tx);
        if !crate::chainlimit::fits(row) {
            j["waiting"] = json!(row.saturating_sub(1));
            break;
        }
        match net.relay(p, &tx) {
            Ok(()) => {
                sent += 1;
                j["relayed_at"] = json!(now);
            }
            // A node that already holds it says so; any other refusal ("already spent", say) counts only if it is
            // out after all.
            Err(e) if crate::receipts::already_held(&e) || net.known(p, &tx) => sent += 1,
            Err(e) if crate::chainlimit::is_refusal(&e) => {
                j["waiting"] = json!(crate::chainlimit::LIMIT);
                break;
            }
            Err(e) => {
                j["sent"] = json!(sent);
                // The commit's coin spent by another transaction in a block: it never confirms either.
                if final_refusal(&e) || (sent == 0 && missing_inputs(&e) && net.dead(p, &tx)) {
                    j["error"] = json!(format!("transaction {} of {} was refused: {e}", sent + 1, raws.len()));
                    clear_retry(j);
                    save(node, j)?;
                    return Err(j["error"].as_str().unwrap_or("").to_string());
                }
                // Tried again by the background pass, later each time; Stop stays open meanwhile.
                let tries = j["tries"].as_u64().unwrap_or(0) + 1;
                j["tries"] = json!(tries);
                j["last_error"] = json!(format!("transaction {} of {}: {e}", sent + 1, raws.len()));
                j["retry_at"] = json!(now + backoff(tries));
                j["error"] = Value::Null;
                save(node, j)?;
                return Ok(view(node, j));
            }
        }
    }
    j["sent"] = json!(sent);
    j["error"] = Value::Null;
    clear_retry(j);
    if sent == raws.len() {
        j["done"] = json!(true);
        j["waiting"] = json!(0);
        let _ = node.app.event("wallet", &format!("inscribed {} bytes of {} on {} ({}, {} transactions)", j["bytes"], j["content_type"].as_str().unwrap_or(""), p.name, j["id"].as_str().unwrap_or(""), raws.len()));
    } else if sent > before {
        let _ = node.app.event("wallet", &format!("inscription {} on {}: {sent} of {} transactions out, the rest as blocks take them", j["id"].as_str().unwrap_or(""), p.name, raws.len()));
    }
    save(node, j)?;
    Ok(view(node, j))
}

/// A small text inscription's text (a name, a token operation), from its signed transactions: what the Inscribe tab
/// sorts My inscriptions by without reading each from the chain. Read once, then kept while the arcade runs.
fn small_text(node: &Node, j: &Value) -> Option<String> {
    static KEPT: std::sync::Mutex<std::collections::BTreeMap<String, Option<String>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let ct = j["content_type"].as_str().unwrap_or("").to_ascii_lowercase();
    if !(ct.starts_with("text/plain") || ct.starts_with("application/json")) || j["bytes"].as_u64().unwrap_or(u64::MAX) > SMALL_TEXT {
        return None;
    }
    let key = j["key"].as_str()?;
    if let Some(t) = KEPT.lock().unwrap().get(key) {
        return t.clone();
    }
    let read = || {
        let p = crate::chains::find(j["chain"].as_str()?)?;
        let raws = unpack(&get(node, &format!("{RAWS}{key}"))?)?;
        let tx = Tx::parse_with(raws.get(1)?, &p.format).ok()?;
        let body = if j["format"] == "ord" {
            arcade_ledger::ordwit::envelopes(&tx).into_iter().next()?.body?
        } else {
            arcade_ledger::dproto::envelope_body(&tx.inputs.first()?.script_sig)?.1
        };
        // (A text in more than one piece isn't a name or a token operation.)
        (body.len() as u64 == j["bytes"].as_u64()?).then(|| String::from_utf8(body).ok()).flatten()
    };
    let t = read();
    KEPT.lock().unwrap().insert(key.to_string(), t.clone());
    t
}

/// The longest text `view` gives whole (common.js tokenOfText reads no longer one either).
const SMALL_TEXT: u64 = 1000;

/// The run a job belongs to (crate::api ord.inscribe `run`): kept with its journal, shown by ord.inscribe_list.
/// Under the jobs' lock: the background pass saves what it sent to the same journal.
pub fn set_run(node: &Node, r: &Value, run: &str, name: Option<&str>, n: Option<u64>) {
    let Some(key) = r["key"].as_str() else { return };
    let _ = locked(|| {
        if let Some(mut j) = journal(node, key).filter(|j| j["run"].is_null()) {
            j["run"] = json!(run);
            j["run_name"] = json!(name.map(|n| n.chars().take(120).collect::<String>()));
            j["run_n"] = json!(n);
            save(node, &j)?;
        }
        Ok(())
    });
}

fn view(node: &Node, j: &Value) -> Value {
    let (sent, total) = (j["sent"].as_u64().unwrap_or(0) as usize, j["total"].as_u64().unwrap_or(0) as usize);
    let done = j["done"] == true;
    let unit = crate::chains::find(j["chain"].as_str().unwrap_or("")).map(|p| crate::explorer::unit(p).to_string()).unwrap_or_default();
    let mined = j["mined"].as_u64().unwrap_or(0);
    let note = if j["void"] == true {
        j["error"].as_str().unwrap_or("Not inscribed.").to_string()
    } else if j["stopped"] == true {
        if sent == 0 { "Stopped before anything went out: not inscribed.".to_string() } else { format!("Stopped after {sent} transactions: not inscribed.") }
    } else if j["confirmed"] == true {
        format!("Inscribed: all {total} transactions are in blocks.")
    } else if done && mined > 0 {
        format!("All sent; {mined} of {total} in blocks so far.")
    } else if done {
        "Inscribed. It shows once its transactions are in blocks.".to_string()
    } else if !j["error"].is_null() {
        let back = if sent > 0 { " Stop it to bring its locked coins back to your wallet." } else { " Stop it to set it aside." };
        format!("{}{back}", j["error"].as_str().unwrap_or(""))
    } else if let Some(e) = j["last_error"].as_str() {
        format!("{sent} of {total} sent. The last try didn't go through ({e}); trying again on its own.")
    } else {
        crate::chainlimit::note(sent, total, j["waiting"].as_u64().unwrap_or(0) as usize)
    };
    // waiting: going out; retrying: the last try failed and is tried again; refused: refused for good, Stop it.
    let state = if j["stopped"] == true {
        "stopped"
    } else if j["confirmed"] == true {
        "confirmed"
    } else if done {
        "sent"
    } else if !j["error"].is_null() {
        "refused"
    } else if j["last_error"].is_string() {
        "retrying"
    } else {
        "waiting"
    };
    json!({
        "id": j["id"], "key": j["key"], "chain": j["chain"], "name": j["name"], "at": j["at"], "unit": unit, "content_type": j["content_type"], "bytes": j["bytes"],
        "to": j["to"], "txids": j["txids"], "sent": sent, "total": total, "transactions": total, "fee": j["fee"], "postage": j["postage"],
        "state": state, "note": note, "format": j["format"].as_str().unwrap_or("doginals"),
        "in_blocks": j["mined"].as_u64().unwrap_or(0), "retry_at": j["retry_at"], "settled": j["settled"] == true,
        "change": j["change"], "change_value": j["change_value"], "text": small_text(node, j),
        "run": j["run"], "run_name": j["run_name"], "run_n": j["run_n"],
    })
}

fn find(node: &Node, id: &str) -> Option<Value> {
    journals(node).into_iter().find(|j| j["key"] == id || j["id"] == id || j["txids"].as_array().is_some_and(|a| a.iter().any(|t| t == id)))
}

/// One inscription (its id "<txid>i0", journal key, or any of its txids), or every unfinished one.
/// The ids of this arcade's inscriptions whose every transaction a block holds: one read of the journal (for a mint
/// job's count in blocks, crate::mintjob).
pub fn confirmed_ids(node: &Node) -> std::collections::HashSet<String> {
    journals(node).into_iter().filter(|j| j["confirmed"] == true && j["stopped"] != true).filter_map(|j| j["id"].as_str().map(str::to_string)).collect()
}

pub fn status(node: &Node, id: Option<&str>) -> Result<Value, String> {
    match id.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(json!({"jobs": journals(node).iter().filter(|j| j["done"] != true).map(|j| view(node, j)).collect::<Vec<_>>()})),
        Some(id) => find(node, id).map(|j| view(node, &j)).ok_or_else(|| "no such inscription is being sent from here".into()),
    }
}

/// Every inscription made here, newest first (at most `limit`, after `offset`; only chain `chain` when named): the
/// Inscribe tab's list, and its Jobs → Completed pages (every one ever made stays listed).
pub fn list(node: &Node, limit: Option<u64>, offset: Option<u64>, chain: Option<&str>) -> Value {
    let mut all = journals(node);
    all.reverse();
    if let Some(c) = chain.filter(|c| !c.is_empty()) {
        all.retain(|j| j["chain"].as_str() == Some(c));
    }
    let n = limit.unwrap_or(100).clamp(1, 500) as usize;
    let off = offset.unwrap_or(0) as usize;
    json!({"inscriptions": all.iter().skip(off).take(n).map(|j| view(node, j)).collect::<Vec<_>>(), "total": all.len(), "offset": off})
}

/// Stop an inscription that isn't all out: nothing more of it is sent and the coin its last sent transaction locked
/// (the rest of its fees and the postage) is swept back to this wallet. What is already out still confirms; the
/// inscription stays unfinished (no index shows it), and asking for it again writes it anew. The journal's count is
/// checked against the network first (a transaction already out is never given up on), and the signed transactions
/// are kept: the stop point is `sent`.
pub fn cancel(node: &Node, id: &str) -> Result<Value, String> {
    locked(|| cancel_with(node, &Live(node), id))
}

fn cancel_with(node: &Node, net: &dyn Net, id: &str) -> Result<Value, String> {
    let mut j = find(node, id).ok_or("no such inscription is being sent from here")?;
    let p = crate::chains::find(j["chain"].as_str().unwrap_or("")).ok_or("the inscription's chain isn't known here")?;
    // Stopped already: its locked coin's refund once more, while that coin is still there (looked at again each time).
    if j["sweep"].is_string() || j["stopped"] == true {
        return refund_again(node, net, p, &mut j)?.ok_or_else(|| "it is already stopped: inscribe it again to write it anew".into());
    }
    let now = arcade_app::now();
    let key = j["key"].as_str().unwrap_or("").to_string();
    let raws = get(node, &format!("{RAWS}{key}")).and_then(|b| unpack(&b)).ok_or("the inscription's signed transactions are no longer kept")?;
    // Litecoin: a reveal the network refused (dust, a fee too low) leaves the commit's coin locked. One that has been
    // in no pool and no block for 10 minutes since it last went out (or was last seen) can still be stopped, its
    // commit's coin swept back by the key path.
    let refused_reveal = j["format"] == "ord" && j["done"] == true && j["confirmed"] != true && j["stopped"] != true && raws.len() == 2;
    if j["done"] == true && !refused_reveal {
        return Err("every transaction of it is already out: it can't be stopped now".into());
    }
    let sent = if refused_reveal {
        let last = ["at", "relayed_at", "seen_at"].iter().filter_map(|k| j[*k].as_u64()).max().unwrap_or(0);
        if now.saturating_sub(last) < HEAL_AFTER {
            return Err(format!("its reveal went out {} seconds ago: it can be stopped once it has been in no pool or block for {} minutes", now.saturating_sub(last), HEAL_AFTER / 60));
        }
        let reveal = Tx::parse_with(&raws[1], &p.format).map_err(|e| e.to_string())?;
        if net.seen(p, &reveal) {
            j["seen_at"] = json!(now);
            save(node, &j)?;
            return Err("its reveal is waiting on the network or in a block: it can't be stopped now".into());
        }
        1
    } else {
        // What the journal counts as sent may be behind the network (a restart between a send and its journal line,
        // a lender that took it while answering an error): every one already out is counted, never swept away.
        let mut sent = (j["sent"].as_u64().unwrap_or(0) as usize).min(raws.len());
        while sent < raws.len() && Tx::parse_with(&raws[sent], &p.format).ok().is_some_and(|tx| net.seen(p, &tx)) {
            sent += 1;
        }
        if sent == raws.len() {
            j["sent"] = json!(sent);
            j["done"] = json!(true);
            j["waiting"] = json!(0);
            j["error"] = Value::Null;
            clear_retry(&mut j);
            save(node, &j)?;
            return Err("every transaction of it is already out: it can't be stopped now, and it finishes on its own".into());
        }
        sent
    };
    let mut v = json!({"id": j["id"], "chain": p.key, "sent": sent, "total": raws.len()});
    if sent > 0 {
        let (raw, fee) = net.sweep(p, &j, &raws, sent)?;
        let tx = Tx::parse_with(&raw, &p.format).map_err(|e| e.to_string())?;
        match net.send_sweep(p, &tx) {
            Ok(()) => {
                j["refund"] = json!(hex::encode(&raw));
                v["swept"] = json!({"txid": tx.txid.to_hex(), "back": tx.outputs[0].value, "fee": fee});
            }
            Err(e) => {
                // Kept: the sweep is sent again ([`refunds`], or ord.inscribe_cancel) once the network takes it.
                j["sweep"] = json!(hex::encode(&raw));
                v["sweep_waits"] = json!(e);
            }
        }
    }
    // The signed transactions stay as they are (the redeem scripts in them): `sent` is where it stopped.
    j["sent"] = json!(sent);
    j["stop_at"] = json!(sent);
    j["done"] = json!(true);
    j["stopped"] = json!(true);
    if refused_reveal {
        // Nothing was inscribed (the reveal never made a block): asking again writes it anew. The commit is on the
        // chain (its change is a coin); only the reveal is void.
        j["void"] = json!(true);
        j["void_txids"] = json!(j["txids"].as_array().map(|t| t[sent.min(t.len())..].to_vec()).unwrap_or_default());
    }
    j["waiting"] = json!(0);
    j["error"] = if refused_reveal { json!("Not inscribed: the network refused its reveal; the commit's coin is on its way back. Inscribe it again to write it anew.") } else { Value::Null };
    clear_retry(&mut j);
    save(node, &j)?;
    let _ = node.app.event("wallet", &format!("inscription {} on {} stopped after {sent} transactions", j["id"].as_str().unwrap_or(""), p.name));
    v["note"] = json!(match (&v["swept"], &v["sweep_waits"]) {
        (Value::Object(_), _) => "Stopped. What's already out still confirms; its locked coins come back to your wallet.".to_string(),
        (_, Value::String(e)) => format!("Stopped. The locked coins couldn't be sent back yet ({e})."),
        _ => "Stopped before anything went out.".to_string(),
    });
    Ok(v)
}

/// The refund of a stopped job's locked coin once more: one the network hasn't taken yet (`sweep`), or one said to be
/// on its way (`refund`) while the coin is still there. One signed with another key than the lock's (the account in use,
/// not the one that locked it) is never sent again, but signed anew with the right key. Ok(None): nothing
/// to refund (the coin is gone from the lock, nothing was out, or the chain can't say now).
fn refund_again(node: &Node, net: &dyn Net, p: &'static ChainParams, j: &mut Value) -> Result<Option<Value>, String> {
    let raws = get(node, &format!("{RAWS}{}", j["key"].as_str().unwrap_or(""))).and_then(|b| unpack(&b)).unwrap_or_default();
    let sent = j["stop_at"].as_u64().or(j["sent"].as_u64()).unwrap_or(0) as usize;
    let within = sent > 0 && sent < raws.len();
    if !j["sweep"].is_string() {
        match if within { net.locked(p, j, &raws, sent) } else { None } {
            Some(true) => j["refunded"] = Value::Null,
            Some(false) => {
                j["refunded"] = json!(true);
                save(node, j)?;
                return Ok(None);
            }
            None => return Ok(None),
        }
    }
    let kept = j["sweep"].as_str().or(j["refund"].as_str()).and_then(|h| hex::decode(h).ok()).and_then(|b| Tx::parse_with(&b, &p.format).ok());
    // (Litecoin's is signed only by the key its commit pays: always right.)
    let tx = match kept.filter(|t| j["format"] == "ord" || arcade_wallet::ordwrite::lock_signed(p, t)) {
        Some(t) => t,
        None if within => Tx::parse_with(&net.sweep(p, j, &raws, sent)?.0, &p.format).map_err(|e| e.to_string())?,
        None => return Err("the inscription's signed transactions are no longer kept".into()),
    };
    match net.send_sweep(p, &tx) {
        Err(e) if !crate::receipts::already_held(&e) => {
            j["sweep"] = json!(hex::encode(&tx.raw));
            save(node, j)?;
            return Err(e);
        }
        _ => {}
    }
    j["sweep"] = Value::Null;
    j["refund"] = json!(hex::encode(&tx.raw));
    save(node, j)?;
    Ok(Some(json!({"id": j["id"], "swept": {"txid": tx.txid.to_hex(), "back": tx.outputs[0].value}, "note": "The locked coins are on their way back to your wallet."})))
}

/// Whether a stopped job's refund is looked at now ([`refunds`]): not known to be over, and not waiting out its last
/// look (10 minutes, doubling up to about two days).
fn refund_due(j: &Value, now: u64) -> bool {
    let wait = HEAL_AFTER << j["refund_tries"].as_u64().unwrap_or(0).min(8);
    j["stopped"] == true
        && j["refunded"] != true
        && (j["sweep"].is_string()
            || if j["format"] == "ord" { j["refund"].is_string() } else { j["void"] != true && j["sent"].as_u64().unwrap_or(0) > 0 })
        && j["refund_at"].as_u64().unwrap_or(0) + wait <= now
}

/// Stopped jobs whose locked coin hasn't come back: its refund again, a few jobs a turn.
fn refunds(node: &Node, net: &dyn Net, now: u64) {
    for mut j in journals(node).into_iter().filter(|j| refund_due(j, now)).take(5) {
        let Some(p) = crate::chains::find(j["chain"].as_str().unwrap_or("")) else { continue };
        j["refund_tries"] = json!(j["refund_tries"].as_u64().unwrap_or(0) + 1);
        j["refund_at"] = json!(now);
        if save(node, &j).is_ok() {
            let _ = refund_again(node, net, p, &mut j);
        }
    }
}

/// Send what fits of one inscription, or of every unfinished one.
pub fn resume(node: &Node, id: Option<&str>) -> Result<Value, String> {
    locked(|| match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => advance(node, &mut find(node, id).ok_or("no such inscription is being sent from here")?, usize::MAX),
        None => {
            let mut jobs = Vec::new();
            for mut j in journals(node).into_iter().filter(|j| j["done"] != true) {
                jobs.push(advance(node, &mut j, usize::MAX).unwrap_or_else(|e| json!({"id": j["id"], "state": "stopped", "note": e})));
            }
            Ok(json!({"jobs": jobs}))
        }
    })
}

/// From the first transaction out until every one is in a block: count the ones a block holds, in order, and send
/// the first that isn't (and the ones after it that are out, in order) again when it has waited [`HEAL_AFTER`]
/// seconds. While the rest is still going out too: a long Dogecoin inscription sends 25 at a time for hours, and a
/// piece the coin's peers dropped (sent before its parent reached them) held the whole job (2026-12-15: 1,779
/// pieces, stopped at 97 for 45 blocks, then again at 147). A borrowed
/// chain's lenders keep a transaction only in their own pools, and nothing here sent one twice before.
const HEAL_AFTER: u64 = 600;

fn heal(node: &Node, j: &mut Value) -> Result<(), String> {
    let key = j["key"].as_str().unwrap_or("").to_string();
    let p = crate::chains::find(j["chain"].as_str().unwrap_or("")).ok_or("the inscription's chain isn't known here")?;
    let raws = get(node, &format!("{RAWS}{key}")).and_then(|b| unpack(&b)).ok_or("the inscription's signed transactions are no longer kept")?;
    // Still going out: only what is out so far.
    let out = if j["done"] == true { raws.len() } else { (j["sent"].as_u64().unwrap_or(0) as usize).min(raws.len()) };
    let mut mined = (j["mined"].as_u64().unwrap_or(0) as usize).min(out);
    let start = mined;
    // A borrowed chain's lookups are a lender round trip each: 25 a pass there. An installed chain's are local and cheap:
    // all of them, so a 5 MB Dogecoin inscription (about 3,500 transactions, issue #162) is counted in one pass rather
    // than 25 every 2 minutes (nearly five hours behind the blocks).
    let most = if crate::borrow::is_borrowed(p.key) { crate::chainlimit::LIMIT } else { raws.len() };
    while mined < out && mined < start + most {
        let tx = Tx::parse_with(&raws[mined], &p.format).map_err(|e| e.to_string())?;
        // A borrowed chain's own record of what was sent here (borrow::pool_txs) can outlast the block that took
        // it: asked of the lenders' blocks directly.
        // borrow::mined knows only the coins followed here (this wallet's), not the reveals' P2SH links: the
        // Explorer's transaction lookup (a lender's, on a borrowed chain) says whether a block holds it.
        let in_block = if crate::borrow::is_borrowed(p.key) {
            crate::explorer::handle(node, "explorer.tx", &json!({"chain": p.key, "txid": tx.txid.to_hex()})).ok().is_some_and(|v| v["height"].as_u64().is_some_and(|h| h > 0))
        } else {
            crate::ownwait::where_is(node, p, &tx) == crate::ownwait::Where::Block
        };
        if !in_block {
            break;
        }
        mined += 1;
    }
    let now = arcade_app::now();
    if mined > start {
        j["mined"] = json!(mined);
        j["mined_at"] = json!(now);
    }
    if mined == raws.len() {
        j["confirmed"] = json!(true);
        j["gone"] = Value::Null;
    } else if mined == 0
        && now.saturating_sub(j["at"].as_u64().unwrap_or(now)) >= HEAL_AFTER
        && Tx::parse_with(&raws[0], &p.format).ok().is_some_and(|c| dead_commit(node, p, &c))
    {
        // The commit spends a coin another transaction in a block spent first (a lender listed it after it was gone):
        // none of it can confirm. Nothing of it is on the chain; asking again signs it anew.
        j["void"] = json!(true);
        j["stopped"] = json!(true);
        j["error"] = json!("Not inscribed: the coin its first transaction spent was spent by another transaction first. Inscribe it again to write it anew.");
        let _ = node.app.event("wallet", &format!("inscription {} on {}: its commit spends a coin already spent; not inscribed", j["id"].as_str().unwrap_or(""), p.name));
    } else if now.saturating_sub(j["mined_at"].as_u64().unwrap_or(j["at"].as_u64().unwrap_or(now))) >= HEAL_AFTER
        && now.saturating_sub(j["healed_at"].as_u64().unwrap_or(0)) >= HEAL_AFTER
    {
        let mut again = 0;
        for raw in raws[..out].iter().skip(mined).take(crate::chainlimit::LIMIT) {
            let tx = Tx::parse_with(raw, &p.format).map_err(|e| e.to_string())?;
            if crate::msgsvc::relay_tx_first(node, p, &tx).is_ok() {
                again += 1;
            }
        }
        j["healed_at"] = json!(now);
        if again > 0 {
            j["relayed_at"] = json!(now);
        }
        let _ = node.app.event("wallet", &format!("inscription {} on {}: {} of {} in blocks; sent the next {again} again", j["id"].as_str().unwrap_or(""), p.name, mined, raws.len()));
    }
    save(node, j)
}

/// How deep its last transaction must be before a confirmed inscription is settled. Until then it is looked at again:
/// a reorg, or a lender on a short fork, can take a piece counted as in a block back out (a Shibacoin GIF's last
/// piece was counted, then left the chain, and the job said "confirmed" for good).
const SETTLE_DEPTH: u64 = 6;

/// Where a transaction stands, by the Explorer's lookup (a lender's, on a borrowed chain).
#[derive(Debug, PartialEq)]
enum Seen {
    /// In a block, this many deep (1 = in the tip).
    Deep(u64),
    /// Known, in no block: waiting in a pool.
    Waiting,
    /// In no block and no pool.
    Gone,
    /// The chain can't say now (no lender, not caught up).
    Unknown,
}

fn seen_of(answer: Result<Value, String>) -> Seen {
    match answer {
        Ok(v) if v["height"].as_u64().is_some_and(|h| h > 0) => Seen::Deep(v["confirmations"].as_u64().unwrap_or(1).max(1)),
        Ok(_) => Seen::Waiting,
        Err(e) if e.starts_with("no transaction ") => Seen::Gone,
        Err(_) => Seen::Unknown,
    }
}

/// A confirmed inscription not settled yet: its last transaction is looked up again. It spends the one before it, and so
/// on back to the commit, so it stands for them all. [`SETTLE_DEPTH`] deep: settled, and not looked at again. Gone on two
/// looks in a row: counted again from the first, and [`heal`] sends the missing ones again from the signed bytes kept here.
fn recheck(node: &Node, j: &mut Value) -> Result<(), String> {
    let p = crate::chains::find(j["chain"].as_str().unwrap_or("")).ok_or("the inscription's chain isn't known here")?;
    let Some(last) = j["txids"].as_array().and_then(|t| t.last()).and_then(Value::as_str).map(str::to_string) else {
        return Ok(());
    };
    let seen = seen_of(crate::explorer::handle(node, "explorer.tx", &json!({"chain": p.key, "txid": last})));
    if !back_out(j, &seen) {
        return Ok(());
    }
    if j["confirmed"] != true {
        let _ = node.app.event("wallet", &format!("inscription {} on {}: its last transaction left the chain; the missing ones are sent again", j["id"].as_str().unwrap_or(""), p.name));
    }
    save(node, j)
}

/// What one look at a confirmed inscription's last transaction changes in its journal; true when something did.
fn back_out(j: &mut Value, seen: &Seen) -> bool {
    match seen {
        Seen::Deep(d) if *d >= SETTLE_DEPTH => {
            j["settled"] = json!(true);
            j["gone"] = Value::Null;
            true
        }
        Seen::Deep(_) | Seen::Waiting => !std::mem::take(&mut j["gone"]).is_null(),
        Seen::Unknown => false,
        Seen::Gone if j["gone"].as_u64().unwrap_or(0) == 0 => {
            j["gone"] = json!(1);
            true
        }
        Seen::Gone => {
            for k in ["confirmed", "gone", "mined_at", "healed_at"] {
                j[k] = Value::Null;
            }
            j["mined"] = json!(0);
            true
        }
    }
}

/// Every 15 seconds while the arcade runs: each unfinished inscription goes as far as the mempool chain allows.
pub fn run(node: Arc<Node>) {
    let mut tick: u64 = 0;
    loop {
        tick += 1;
        for _ in 0..15 {
            if crate::STOP_ASKED.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        if node.app.has_wallet().ok() != Some(true) {
            continue;
        }
        let _ = locked(|| {
            let now = arcade_app::now();
            for mut j in journals(&node).into_iter().filter(|j| due(j, now)) {
                // A few at a time, so an ord.inscribe or a Stop waits for one short turn of the lock at most.
                let _ = advance(&node, &mut j, 5);
            }
            // Sent, not all in blocks: every 2 minutes (a lender round trip per transaction counted).
            if tick % 8 == 0 {
                for mut j in journals(&node).into_iter().filter(|j| (j["done"] == true || j["sent"].as_u64().unwrap_or(0) > 0) && j["confirmed"] != true && j["stopped"] != true) {
                    let _ = heal(&node, &mut j);
                }
                // Confirmed, not settled: ten a turn (one lookup each), so a wallet with many older ones settles them over a few turns.
                for mut j in journals(&node).into_iter().filter(|j| j["confirmed"] == true && j["settled"] != true && j["stopped"] != true).take(10) {
                    let _ = recheck(&node, &mut j);
                }
                refunds(&node, &Live(&node), now);
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Explorer's answers as the re-check reads them: a lender's "no transaction" is gone, any other error unknown.
    #[test]
    fn the_explorers_answers() {
        assert_eq!(seen_of(Ok(json!({"height": 979346, "confirmations": 4701}))), Seen::Deep(4701));
        assert_eq!(seen_of(Ok(json!({"height": 984042}))), Seen::Deep(1));
        assert_eq!(seen_of(Ok(json!({"height": null, "seen": 1796415673}))), Seen::Waiting);
        assert_eq!(seen_of(Err("no transaction 1410… on Shibacoin (lender: [-5,\"No such mempool or blockchain transaction\"])".into())), Seen::Gone);
        assert_eq!(seen_of(Err("Shibacoin is borrowed and no lender answers".into())), Seen::Unknown);
    }

    /// A confirmed inscription whose last piece left the chain: one look that can't find it only marks it, a second in a
    /// row counts it again from the first (so healing sends the missing pieces again); one deep enough settles it.
    #[test]
    fn a_confirmed_inscription_backs_out_when_its_last_piece_leaves_the_chain() {
        let mut j = json!({"confirmed": true, "mined": 3, "mined_at": 1, "healed_at": 2, "done": true});
        assert!(!back_out(&mut j, &Seen::Unknown), "a lookup that can't answer changes nothing");
        assert!(!back_out(&mut j, &Seen::Deep(2)), "in a block, not deep yet: nothing to change");
        assert!(back_out(&mut j, &Seen::Gone));
        assert_eq!((j["confirmed"].clone(), j["gone"].clone()), (json!(true), json!(1)), "one miss only marks it");
        assert!(back_out(&mut j, &Seen::Waiting), "found again: the mark goes");
        assert!(j["gone"].is_null() && j["confirmed"] == true);
        assert!(back_out(&mut j, &Seen::Gone) && back_out(&mut j, &Seen::Gone));
        assert!(j["confirmed"].is_null() && j["mined_at"].is_null() && j["healed_at"].is_null() && j["gone"].is_null());
        assert_eq!((j["mined"].clone(), j["done"].clone()), (json!(0), json!(true)), "counted again by heal; still all sent");

        let mut k = json!({"confirmed": true, "mined": 2, "gone": 1});
        assert!(back_out(&mut k, &Seen::Deep(SETTLE_DEPTH)));
        assert_eq!((k["settled"].clone(), k["gone"].clone(), k["confirmed"].clone()), (json!(true), Value::Null, json!(true)));
    }

    #[test]
    fn raws_pack_and_unpack() {
        let txs = vec![vec![1, 2, 3], vec![], vec![9; 1700]];
        assert_eq!(unpack(&pack(&txs)).unwrap(), txs);
        assert!(unpack(&[5, 0, 0, 0, 1]).is_none());
    }

    /// A "Mint N" batch: N identical bodies to one address are N journal keys when each carries its own nonce, the
    /// same nonce asked again is the same key (a retry finishes its inscription), and no nonce keeps the key as before.
    #[test]
    fn a_nonce_makes_identical_inscriptions_distinct() {
        let none = Extra::default();
        let n = |s: &str| Extra::of(&json!({ "nonce": s }));
        let k = |x: &Extra| journal_key("ab", "doge", "text/plain;charset=utf-8", "DX", x);
        assert_ne!(k(&n("b1-0")), k(&n("b1-1")));
        assert_ne!(k(&n("b1-0")), k(&none));
        assert_eq!(k(&n("b1-0")), k(&n("b1-0")));
        assert_eq!(k(&Extra::of(&json!({}))), k(&none));
        assert_eq!(k(&Extra::of(&json!({ "nonce": "  " }))), k(&none));
        // The key without a nonce is the one written before nonces were taken (journals already on disk still match).
        let mix = hex::encode(&Sha256::digest(b"text/plain;charset=utf-8\nDX")[..8]);
        assert_eq!(k(&none), format!("ab:doge:{mix}"));
    }

    /// The quote counts reveals as the writer builds them, and refuses the Taproot ord chains and oversize bodies.
    #[test]
    fn the_quote_follows_the_writer() {
        let p = arcade_chain::params::by_key("peptest").unwrap();
        let body = vec![7u8; 5_000];
        let q = quote(p, "image/webp", &body, &Extra::default()).unwrap();
        let fees = arcade_wallet::ordwrite::doginal_fees(p, "image/webp", &body, crate::swaps::POSTAGE, 1_000_000).unwrap();
        assert_eq!(q["reveals"].as_u64().unwrap() as usize, fees.len());
        assert_eq!(q["transactions"].as_u64().unwrap() as usize, fees.len() + 1);
        assert_eq!(q["pieces"], 21);
        assert!(q["fee"].as_u64().unwrap() > fees.iter().sum::<u64>());
        assert!(quote(p, "image/webp", &vec![0; MAX_BYTES + 1], &Extra::default()).is_err());
        let none = Extra::default();
        assert_ne!(journal_key("ab", "peptest", "image/png", "nX", &none), journal_key("ab", "peptest", "image/png", "nY", &none));
        let meta = Extra { metadata: None, metaprotocol: Some("brc-20".into()), ..Default::default() };
        assert_ne!(journal_key("ab", "ltc", "image/png", "nX", &none), journal_key("ab", "ltc", "image/png", "nX", &meta));
        assert!(quote(p, "image/webp", &body, &meta).is_err(), "no tags beyond the content type on a Doginal");
    }

    /// Litecoin's quote: one commit and one reveal, postage at Litecoin's dust limit for a Legacy address (5,460), the reveal's fee by vsize at the chain's
    /// rate; a body over one reveal's 400,000 weight units is refused with the most it takes.
    #[test]
    fn the_litecoin_quote() {
        for k in ["ltc", "ltctest"] {
            let p = arcade_chain::params::by_key(k).unwrap();
            assert!(taproot(p) && writable(p).is_ok());
            let body = vec![3u8; 50_000];
            let x = Extra::of(&json!({"metadata": {"name": "fox", "n": 1}, "metaprotocol": "brc-20"}));
            let q = quote(p, "image/png", &body, &x).unwrap();
            assert_eq!((q["transactions"].as_u64(), q["reveals"].as_u64(), q["postage"].as_u64(), q["format"].as_str()), (Some(2), Some(1), Some(5_460), Some("ord")));
            let (per_kb, _) = rates(p);
            assert!(per_kb >= 1_000);
            let (reveal, w) = arcade_wallet::ordtap::reveal_fee(p, &x.fields("image/png", None), &body, 34, per_kb).unwrap();
            assert_eq!(q["weight"].as_u64(), Some(w));
            assert_eq!(q["fee"].as_u64().unwrap(), reveal + arcade_wallet::tx::fee_for_size(p, 10 + 2 * 148 + 43 + 34, per_kb));
            assert_eq!(q["total"].as_u64().unwrap(), q["fee"].as_u64().unwrap() + 5_460);
            let most = q["max_bytes"].as_u64().unwrap() as usize;
            println!("{k}: one reveal takes at most {most} bytes with these fields");
            assert!(most > 390_000 && most < MAX_BYTES);
            let e = quote(p, "image/png", &vec![0; most + 1], &x).unwrap_err();
            assert!(e.contains("400000") && e.contains("at most about"), "{e}");
        }
        assert!(writable(arcade_chain::params::by_key("doge").unwrap()).is_ok());
    }

    /// ord.inscribe writes Taproot inscriptions on Litecoin, Bitcoin (main net with ord's postage) and its testnet4, and
    /// Junkcoin; Bitcoin's regtest is refused with a reason. Bellscoin, Luckycoin and Dogecoin testnet take Doginals.
    /// Kotia has no inscriptions at all (no envelope standard anyone writes or reads there).
    #[test]
    fn which_chains_take_inscriptions_and_which_way() {
        let by = |k: &str| arcade_chain::params::by_key(k).unwrap();
        for k in ["btc", "btctest", "ltc", "ltctest", "jkc"] {
            assert!(writable(by(k)).is_ok() && taproot(by(k)), "{k}: Taproot");
        }
        for k in ["doge", "dogetest", "pep", "peptest", "dgb", "dgbtest", "flop", "wjk", "shic", "bel", "lky"] {
            assert!(writable(by(k)).is_ok() && !taproot(by(k)), "{k}: Doginals");
        }
        let e = writable(by("kot")).unwrap_err();
        assert!(e.contains("no ord inscriptions"), "{e}");
        let mut reg = by("btc").clone();
        reg.net = "btcreg";
        let reg: &'static ChainParams = Box::leak(Box::new(reg));
        let e = writable(reg).unwrap_err();
        assert!(e.contains("aren't written here"), "{e}");
        let mut lreg = by("ltc").clone();
        lreg.net = "ltcreg";
        assert!(writable(Box::leak(Box::new(lreg))).is_ok(), "ltcreg");
        // Bitcoin's quote pays ord's 10,000 sats of postage; Litecoin's and Junkcoin's its dust limit (5,460).
        let x = Extra::default();
        let q = |k: &str| quote_at(by(k), "text/plain", b"hi", &x, 1_000).unwrap()["postage"].as_u64().unwrap();
        assert_eq!((q("btc"), q("ltc"), q("jkc")), (10_000, 5_460, 5_460));
    }

    /// JSON metadata as CBOR, byte for byte (RFC 8949 appendix A examples).
    #[test]
    fn metadata_as_cbor() {
        assert_eq!(cbor(&json!(0)), [0x00]);
        assert_eq!(cbor(&json!(24)), [0x18, 0x18]);
        assert_eq!(cbor(&json!(1000)), [0x19, 0x03, 0xe8]);
        assert_eq!(cbor(&json!(-1)), [0x20]);
        assert_eq!(cbor(&json!(-1000)), [0x39, 0x03, 0xe7]);
        assert_eq!(cbor(&json!(1.1)), [0xfb, 0x3f, 0xf1, 0x99, 0x99, 0x99, 0x99, 0x99, 0x9a]);
        assert_eq!(cbor(&json!(null)), [0xf6]);
        assert_eq!(cbor(&json!(true)), [0xf5]);
        assert_eq!(cbor(&json!("IETF")), [0x64, 0x49, 0x45, 0x54, 0x46]);
        assert_eq!(cbor(&json!([1, [2, 3]])), [0x82, 0x01, 0x82, 0x02, 0x03]);
        assert_eq!(cbor(&json!({"a": 1, "b": [2, 3]})), [0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x82, 0x02, 0x03]);
        assert!(Extra::of(&json!({})).is_empty());
    }

    /// A made-up network for the journal's steps: which txids it holds, and what each relay answers (Ok when none
    /// is queued).
    #[derive(Default)]
    struct Fake {
        held: std::cell::RefCell<std::collections::HashSet<arcade_chain::Hash256>>,
        answers: std::cell::RefCell<std::collections::VecDeque<Result<(), String>>>,
        relayed: std::cell::RefCell<Vec<arcade_chain::Hash256>>,
        swept: std::cell::RefCell<Vec<usize>>,
        /// Whether rows count: each relayed transaction waits in a row until [`Fake::block`] (else every row is 1).
        rows: std::cell::Cell<bool>,
        waiting: std::cell::Cell<usize>,
    }

    impl Fake {
        /// A block takes every waiting transaction.
        fn block(&self) {
            self.waiting.set(0);
        }
    }

    impl Net for Fake {
        fn known(&self, _: &'static ChainParams, tx: &Tx) -> bool {
            self.held.borrow().contains(&tx.txid)
        }
        fn seen(&self, p: &'static ChainParams, tx: &Tx) -> bool {
            self.known(p, tx)
        }
        fn relay(&self, _: &'static ChainParams, tx: &Tx) -> Result<(), String> {
            let a = self.answers.borrow_mut().pop_front().unwrap_or(Ok(()));
            if a.is_ok() {
                self.held.borrow_mut().insert(tx.txid);
                self.relayed.borrow_mut().push(tx.txid);
                self.waiting.set(self.waiting.get() + 1);
            }
            a
        }
        fn row(&self, _: &'static ChainParams, _: &Tx) -> usize {
            if self.rows.get() { self.waiting.get() + 1 } else { 1 }
        }
        fn dead(&self, _: &'static ChainParams, _: &Tx) -> bool {
            false
        }
        fn locked(&self, _: &'static ChainParams, _: &Value, _: &[Vec<u8>], _: usize) -> Option<bool> {
            None
        }
        fn sweep(&self, _: &'static ChainParams, _: &Value, _: &[Vec<u8>], sent: usize) -> Result<(Vec<u8>, u64), String> {
            self.swept.borrow_mut().push(sent);
            let t = crate::sitesvc::tests::tx(&[(arcade_chain::Hash256([0xee; 32]), sent as u32)], &[(1_000, crate::sitesvc::tests::p2pkh(1))], 7);
            Ok((t.raw.clone(), 100))
        }
        fn send_sweep(&self, _: &'static ChainParams, _: &Tx) -> Result<(), String> {
            Ok(())
        }
    }

    /// A journal of `n` made-up transactions on Pepecoin testnet (or Litecoin testnet, `ord`) with `sent` out, under a
    /// key of the test's own in the shared test arcade; its transactions.
    fn job(node: &Node, name: &str, n: usize, sent: usize, ord: bool) -> (Value, Vec<Tx>) {
        let txs: Vec<Tx> = (0..n)
            .map(|i| crate::sitesvc::tests::tx(&[(arcade_chain::Hash256([name.len() as u8; 32]), i as u32)], &[(10_000, crate::sitesvc::tests::p2pkh(2))], name.bytes().map(u32::from).sum::<u32>() * 100 + i as u32))
            .collect();
        let key = format!("test-{name}");
        put(node, &format!("{RAWS}{key}"), &pack(&txs.iter().map(|t| t.raw.clone()).collect::<Vec<_>>())).unwrap();
        let txids: Vec<String> = txs.iter().map(|t| t.txid.to_hex()).collect();
        let j = json!({"key": key, "chain": if ord { "ltctest" } else { "peptest" }, "content_type": "text/plain", "bytes": 10, "id": format!("{}i0", txids[1.min(n - 1)]),
            "txids": txids, "total": n, "sent": sent, "waiting": 0, "done": false, "error": null, "at": arcade_app::now(), "format": if ord { "ord" } else { "doginals" }});
        save(node, &j).unwrap();
        (j, txs)
    }

    fn kept(node: &Node, j: &Value) -> Value {
        journal(node, j["key"].as_str().unwrap()).unwrap()
    }

    /// A job still going out is healed too, over what is out only (2026-12-15: a 1,779-piece Dogecoin inscription held
    /// at piece 97 for 45 blocks, as heal looked only at jobs with everything out).
    #[test]
    fn a_job_still_going_out_is_healed_over_what_is_out() {
        let node = &crate::sitesvc::tests::shared().node;
        let (mut j, _) = job(node, "heal-while-sending", 6, 3, false);
        j["at"] = json!(arcade_app::now() - HEAL_AFTER - 1);
        heal(node, &mut j).unwrap();
        let k = kept(node, &j);
        assert!(k["healed_at"].as_u64().is_some(), "looked at and sent again: {k}");
        assert_ne!(k["confirmed"], true, "none in a block");
        assert!(k["mined"].as_u64().unwrap_or(0) <= 3);
        // Nothing out: nothing to heal, and nothing counted.
        let (mut none, _) = job(node, "heal-nothing-out", 4, 0, false);
        none["at"] = json!(arcade_app::now() - HEAL_AFTER - 1);
        heal(node, &mut none).unwrap();
        assert_ne!(kept(node, &none)["confirmed"], true);
    }

    /// Stop with nothing counted out while the commit is already out: the commit is counted, its lock swept back,
    /// and every signed transaction kept.
    #[test]
    fn stop_counts_a_commit_already_out() {
        let node = &crate::sitesvc::tests::shared().node;
        let (j, txs) = job(node, "stop-commit-out", 4, 0, false);
        let net = Fake::default();
        net.held.borrow_mut().insert(txs[0].txid);
        let v = cancel_with(node, &net, j["key"].as_str().unwrap()).unwrap();
        assert_eq!(v["sent"], 1);
        assert!(v["swept"].is_object(), "{v}");
        assert_eq!(*net.swept.borrow(), vec![1]);
        let k = kept(node, &j);
        assert_eq!((k["sent"].as_u64(), k["stop_at"].as_u64(), k["stopped"].as_bool()), (Some(1), Some(1), Some(true)));
        assert_eq!(get(node, &format!("{RAWS}{}", j["key"].as_str().unwrap())).and_then(|b| unpack(&b)).unwrap().len(), 4, "signed transactions kept");
        assert_eq!(view(node, &k)["state"], "stopped");
    }

    /// A network that signs refunds as the live one does, and says of the locked coin what the test says.
    struct Signs<'a> {
        node: &'a Node,
        locked: Option<bool>,
        out: std::cell::RefCell<Vec<Tx>>,
    }

    impl Net for Signs<'_> {
        fn known(&self, _: &'static ChainParams, _: &Tx) -> bool {
            false
        }
        fn seen(&self, _: &'static ChainParams, _: &Tx) -> bool {
            false
        }
        fn relay(&self, _: &'static ChainParams, _: &Tx) -> Result<(), String> {
            Err("not asked in these tests".into())
        }
        fn row(&self, _: &'static ChainParams, _: &Tx) -> usize {
            1
        }
        fn dead(&self, _: &'static ChainParams, _: &Tx) -> bool {
            false
        }
        fn sweep(&self, p: &'static ChainParams, j: &Value, raws: &[Vec<u8>], sent: usize) -> Result<(Vec<u8>, u64), String> {
            Live(self.node).sweep(p, j, raws, sent)
        }
        fn locked(&self, _: &'static ChainParams, _: &Value, _: &[Vec<u8>], _: usize) -> Option<bool> {
            self.locked
        }
        fn send_sweep(&self, _: &'static ChainParams, tx: &Tx) -> Result<(), String> {
            self.out.borrow_mut().push(tx.clone());
            Ok(())
        }
    }

    const B_WORDS: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

    /// This arcade's own wallet ("") and account "b", the own wallet in use; a real Doginal of several reveals signed by
    /// the own wallet, its journal as an earlier version wrote it (no account), the commit and one reveal out.
    fn real_job(node: &Node) -> (&'static ChainParams, Value, Vec<Vec<u8>>, Vec<u8>) {
        let app = &node.app;
        app.create_wallet(None).unwrap();
        app.set_active_account("b").unwrap();
        app.create_wallet(Some(B_WORDS)).unwrap();
        app.set_active_account("").unwrap();
        app.store.write(|w| w.put(arcade_app::META, b"accounts", json!([{"id": "b"}]).to_string().as_bytes())).unwrap();
        let p = crate::chains::find("peptest").unwrap();
        let (sk, pk) = crate::swaps::wallet_key(node, p).unwrap();
        let own = crate::swaps::p2pkh_of(&pk);
        let coins = [Utxo { outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256([5; 32]), vout: 0 }, value: 100_000_000_000, script: own.clone() }];
        let g = arcade_wallet::ordwrite::doginal(p, &sk, &coins, "image/png", &[0x33; 6_000], &own, 100_000, 1_000_000, 1_000_000, 0).unwrap();
        let mut raws = vec![g.commit.raw.clone()];
        raws.extend(g.reveals);
        put(node, &format!("{RAWS}real"), &pack(&raws)).unwrap();
        let j = json!({"key": "real", "chain": p.key, "id": "real", "total": raws.len(), "sent": 2, "done": false, "error": null, "at": 1, "format": "doginals"});
        save(node, &j).unwrap();
        (p, j, raws, own)
    }

    /// Stop after a switch of account: the refund is signed with the key the lock names and goes to the account that
    /// started the inscription. With no account here that has the key, nothing is signed and the job stays.
    #[test]
    fn a_stop_after_a_switch_signs_with_the_locks_own_key() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        let (p, j, raws, own) = real_job(node);
        node.app.set_active_account("b").unwrap();
        let net = Signs { node, locked: None, out: Default::default() };
        let v = cancel_with(node, &net, "real").unwrap();
        assert!(v["swept"].is_object(), "{v}");
        let tx = net.out.borrow()[0].clone();
        assert!(arcade_wallet::ordwrite::lock_signed(p, &tx), "a signature the network takes");
        assert_eq!(tx.outputs[0].script_pubkey, own, "back to the account that paid");
        assert_eq!(kept(node, &j)["refund"], hex::encode(&tx.raw));
        // A lock of nobody here: refused, and the job as it was.
        let stranger = arcade_wallet::SecretKey::from_slice(&[9; 32]).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &stranger);
        let theirs = crate::swaps::p2pkh_of(&pk);
        let coins = [Utxo { outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256([6; 32]), vout: 0 }, value: 100_000_000_000, script: theirs.clone() }];
        let g = arcade_wallet::ordwrite::doginal(p, &stranger, &coins, "image/png", &[0x33; 6_000], &theirs, 100_000, 1_000_000, 1_000_000, 0).unwrap();
        put(node, &format!("{RAWS}real"), &pack(&[vec![g.commit.raw.clone()], g.reveals].concat())).unwrap();
        save(node, &j).unwrap();
        assert!(cancel_with(node, &net, "real").unwrap_err().contains("not on this arcade"), "said, nothing signed");
        assert_eq!((net.out.borrow().len(), kept(node, &j)), (1, j), "the job is kept as it was");
        assert!(raws.len() > 3);
    }

    /// The same words on the other path scheme: the lock's key is found there, and the refund goes to the address in use.
    #[test]
    fn a_stop_after_a_change_of_address_type_finds_the_key() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        node.app.create_wallet(Some(B_WORDS)).unwrap();
        let p = crate::chains::find("ltc").unwrap();
        let (_, old) = crate::swaps::wallet_key(node, p).unwrap();
        node.app.set_paths(arcade_wallet::keys::Paths::Standard).unwrap();
        let (_, now) = crate::swaps::wallet_key(node, p).unwrap();
        assert_ne!(old, now);
        let (id, sk) = crate::jobkey::find_pub(node, p, None, &old.serialize()).unwrap();
        assert_eq!((id.as_str(), arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk)), ("", old));
    }

    /// A stopped job whose refund has another account's signature: that refund is never sent again. While the coin is still
    /// in its lock a right one is made, on Stop or by the background pass, and one that is over is left alone.
    #[test]
    fn a_refund_signed_with_another_key_is_made_again() {
        let t = crate::sitesvc::tests::setup();
        let node = &t.node;
        let (p, mut j, raws, own) = real_job(node);
        // One signed with another key: the sweep's shape, another signature.
        let l = lock_after(p, &raws, 2).unwrap();
        let mut bad = Tx::parse_with(&Live(node).sweep(p, &j, &raws, 2).unwrap().0, &p.format).unwrap().raw;
        let sig_at = bad.windows(2).position(|w| w == [0x30, 0x44] || w == [0x30, 0x45]).unwrap();
        bad[sig_at + 10] ^= 1;
        let bad = Tx::parse_with(&bad, &p.format).unwrap();
        assert!(!arcade_wallet::ordwrite::lock_signed(p, &bad));
        j["stopped"] = json!(true);
        j["done"] = json!(true);
        j["stop_at"] = json!(2);
        // Refused by the lenders and kept: signed anew.
        j["sweep"] = json!(hex::encode(&bad.raw));
        save(node, &j).unwrap();
        let net = Signs { node, locked: Some(true), out: Default::default() };
        cancel_with(node, &net, "real").unwrap();
        // Said to be on its way, nothing kept of it: the coin is still in the lock.
        j.as_object_mut().unwrap().remove("sweep");
        save(node, &j).unwrap();
        refunds(node, &net, arcade_app::now());
        refunds(node, &net, arcade_app::now());
        assert_eq!(net.out.borrow().len(), 2, "one look, then a wait");
        for tx in net.out.borrow().iter() {
            assert!(arcade_wallet::ordwrite::lock_signed(p, tx));
            assert_eq!((tx.inputs[0].prevout, &tx.outputs[0].script_pubkey), (l.coin, &own));
        }
        // The coin has left the lock: over, and Stop says so.
        save(node, &j).unwrap();
        let net = Signs { node, locked: Some(false), out: Default::default() };
        assert!(cancel_with(node, &net, "real").unwrap_err().contains("already stopped"));
        assert!(net.out.borrow().is_empty() && kept(node, &j)["refunded"] == true);
        // That block gave way since: Stop looks again and sends it.
        let net = Signs { node, locked: Some(true), out: Default::default() };
        cancel_with(node, &net, "real").unwrap();
        assert!(net.out.borrow().len() == 1 && kept(node, &j)["refunded"].is_null());
        // On a borrowed chain only a block ends it: not a lender's pool, nor its word that a block somewhere spent it.
        let good = Tx::parse_with(&Live(node).sweep(p, &j, &raws, 2).unwrap().0, &p.format).unwrap();
        let state = |s: Result<Option<Tx>, String>, mined: bool, in_blocks: Option<bool>| lock_state(p, &s, |_| mined, || in_blocks);
        let said_spent = || Err("spent at the lenders".to_string());
        assert_eq!(state(said_spent(), false, Some(true)), Some(true), "it only waits in a pool: sent again");
        assert_eq!((state(said_spent(), false, Some(false)), state(said_spent(), false, None)), (None, None), "looked at again later");
        assert_eq!((state(Ok(Some(good.clone())), true, None), state(Ok(Some(good)), false, None)), (Some(false), None));
        assert_eq!((state(Ok(Some(bad.clone())), false, None), state(Ok(None), false, None)), (Some(true), Some(true)));
        // On an installed chain the bad one waits in this arcade's own pool: it makes way.
        assert!(crate::mempoolshare::add(node, t.p, &bad));
        let good = Tx::parse_with(&Live(node).sweep(p, &j, &raws, 2).unwrap().0, &p.format).unwrap();
        Live(node).send_sweep(t.p, &good).unwrap();
        assert_eq!(node.chain.mempool_spender(t.p.chain_no, &l.coin).unwrap(), Some(good.txid));
    }

    /// Stop with some counted out while later ones are out too: every one out is counted before the sweep.
    #[test]
    fn stop_counts_reveals_already_out() {
        let node = &crate::sitesvc::tests::shared().node;
        let (j, txs) = job(node, "stop-reveals-out", 5, 1, false);
        let net = Fake::default();
        for t in &txs[..3] {
            net.held.borrow_mut().insert(t.txid);
        }
        let v = cancel_with(node, &net, j["key"].as_str().unwrap()).unwrap();
        assert_eq!(v["sent"], 3);
        assert_eq!(*net.swept.borrow(), vec![3]);
        // Nothing to sweep and nothing given up on when the network has every one.
        let (j, txs) = job(node, "stop-all-out", 3, 1, false);
        let net = Fake::default();
        txs.iter().for_each(|t| {
            net.held.borrow_mut().insert(t.txid);
        });
        assert!(cancel_with(node, &net, j["key"].as_str().unwrap()).unwrap_err().contains("already out"));
        let k = kept(node, &j);
        assert_eq!((k["sent"].as_u64(), k["done"].as_bool(), k["stopped"].as_bool()), (Some(3), Some(true), None));
        assert!(net.swept.borrow().is_empty());
        // Nothing out at all: stopped, nothing swept.
        let (j, _) = job(node, "stop-nothing-out", 3, 0, false);
        let net = Fake::default();
        let v = cancel_with(node, &net, j["key"].as_str().unwrap()).unwrap();
        assert_eq!((v["sent"].as_u64(), v["swept"].is_null()), (Some(0), true));
        assert!(cancel_with(node, &net, j["key"].as_str().unwrap()).unwrap_err().contains("already stopped"));
    }

    /// A transient failure (an unreachable lender) leaves the job retrying, later each time, and the next pass sends it.
    #[test]
    fn a_transient_failure_is_tried_again() {
        let node = &crate::sitesvc::tests::shared().node;
        let (mut j, _) = job(node, "transient", 3, 0, false);
        let net = Fake::default();
        net.answers.borrow_mut().push_back(Ok(()));
        net.answers.borrow_mut().push_back(Err("no lender took the transaction: unreachable: timed out".into()));
        let v = advance_with(node, &net, &mut j, usize::MAX).unwrap();
        assert_eq!((v["state"].as_str(), v["sent"].as_u64()), (Some("retrying"), Some(1)));
        let k = kept(node, &j);
        assert!(k["error"].is_null() && k["last_error"].is_string() && k["tries"] == 1);
        let now = arcade_app::now();
        assert!(!due(&k, now) && due(&k, now + backoff(1)), "waits out its backoff, then is due");
        assert!(backoff(2) > backoff(1) && backoff(50) == HEAL_AFTER);
        let v = advance_with(node, &net, &mut j, usize::MAX).unwrap();
        assert_eq!((v["state"].as_str(), v["sent"].as_u64()), (Some("sent"), Some(3)));
        let k = kept(node, &j);
        assert!(k["last_error"].is_null() && k["retry_at"].is_null());
    }

    /// A refusal for good (a script check) stops the background pass and offers Stop; "already spent" is no proof
    /// the transaction is out, while a node that already holds it is.
    #[test]
    fn refusals_for_good_and_already() {
        let node = &crate::sitesvc::tests::shared().node;
        let (mut j, _) = job(node, "refused", 3, 1, false);
        let net = Fake::default();
        net.answers.borrow_mut().push_back(Err("mandatory-script-verify-flag-failed (Script evaluated without error but finished with a false/empty top stack element)".into()));
        assert!(advance_with(node, &net, &mut j, usize::MAX).is_err());
        let k = kept(node, &j);
        assert!(!due(&k, u64::MAX));
        let v = view(node, &k);
        assert_eq!(v["state"], "refused");
        assert!(v["note"].as_str().unwrap().contains("Stop it"));

        let (mut j, _) = job(node, "already-spent", 3, 1, false);
        let net = Fake::default();
        net.answers.borrow_mut().push_back(Err("bad-txns-inputs-missingorspent: already spent".into()));
        let v = advance_with(node, &net, &mut j, usize::MAX).unwrap();
        assert_eq!((v["state"].as_str(), v["sent"].as_u64()), (Some("retrying"), Some(1)), "not counted as sent");

        let (mut j, _) = job(node, "already-held", 3, 1, false);
        let net = Fake::default();
        net.answers.borrow_mut().push_back(Err("txn-already-in-mempool".into()));
        let v = advance_with(node, &net, &mut j, usize::MAX).unwrap();
        assert_eq!(v["sent"], 3);
        assert!(crate::receipts::already_held("Transaction already in block chain") && !crate::receipts::already_held("already spent"));
        assert!(final_refusal("dust") && !final_refusal("unreachable: timed out") && !final_refusal("bad-txns-inputs-missingorspent"));
    }

    /// A stopped inscription that never got all out is asked again: set aside under a key of its own (its signed
    /// transactions with it), so it is signed anew; a finished one is not.
    #[test]
    fn a_stopped_inscription_can_be_asked_again() {
        let node = &crate::sitesvc::tests::shared().node;
        let (j, _) = job(node, "ask-again", 3, 1, false);
        let net = Fake::default();
        cancel_with(node, &net, j["key"].as_str().unwrap()).unwrap();
        let mut k = kept(node, &j);
        assert!(set_aside(node, &mut k).unwrap());
        let old = k["key"].as_str().unwrap().to_string();
        assert!(old.starts_with("test-ask-again~stopped~"));
        assert_eq!(kept(node, &k)["stopped"], true);
        assert_eq!(get(node, &format!("{RAWS}{old}")).and_then(|b| unpack(&b)).unwrap().len(), 3);
        let (mut j, _) = job(node, "ask-again-done", 2, 0, false);
        advance_with(node, &Fake::default(), &mut j, usize::MAX).unwrap();
        let mut k = kept(node, &j);
        assert!(!set_aside(node, &mut k).unwrap());
    }

    /// Litecoin's refused reveal: stopped only once 10 minutes passed since it last went out and it is in no pool or
    /// block; then void (asked again, it is written anew) and the commit's coin swept back.
    #[test]
    fn a_litecoin_refused_reveal() {
        let node = &crate::sitesvc::tests::shared().node;
        let (mut j, txs) = job(node, "ltc-reveal", 2, 2, true);
        let long_ago = arcade_app::now() - 2 * HEAL_AFTER;
        j["done"] = json!(true);
        j["at"] = json!(long_ago);
        j["relayed_at"] = json!(arcade_app::now());
        save(node, &j).unwrap();
        let net = Fake::default();
        let key = &j["key"].as_str().unwrap().to_string();
        assert!(cancel_with(node, &net, key).unwrap_err().contains("seconds ago"), "counted from its last send, not its signing");
        j["relayed_at"] = json!(long_ago);
        save(node, &j).unwrap();
        net.held.borrow_mut().insert(txs[1].txid);
        assert!(cancel_with(node, &net, key).unwrap_err().contains("waiting on the network"));
        assert!(kept(node, &j)["seen_at"].as_u64().is_some());
        let mut k = kept(node, &j);
        k["seen_at"] = json!(long_ago);
        save(node, &k).unwrap();
        net.held.borrow_mut().clear();
        let v = cancel_with(node, &net, key).unwrap();
        assert!(v["swept"].is_object());
        let k = kept(node, &j);
        assert_eq!((k["void"].as_bool(), k["void_txids"].as_array().map(Vec::len)), (Some(true), Some(1)));
    }

    /// A stopped Litecoin inscription's refund is looked after like a Doginal's: the coin its reveal would have spent is the
    /// one looked at, and while that is still there the same refund goes out again.
    #[test]
    fn a_litecoin_refund_is_sent_until_its_coin_is_gone() {
        struct Left(Option<bool>, std::cell::Cell<usize>);
        impl Net for Left {
            fn known(&self, _: &'static ChainParams, _: &Tx) -> bool { false }
            fn seen(&self, _: &'static ChainParams, _: &Tx) -> bool { false }
            fn relay(&self, _: &'static ChainParams, _: &Tx) -> Result<(), String> { Ok(()) }
            fn row(&self, _: &'static ChainParams, _: &Tx) -> usize { 1 }
            fn dead(&self, _: &'static ChainParams, _: &Tx) -> bool { false }
            fn sweep(&self, _: &'static ChainParams, _: &Value, _: &[Vec<u8>], _: usize) -> Result<(Vec<u8>, u64), String> { Err("signed already".into()) }
            fn locked(&self, _: &'static ChainParams, _: &Value, _: &[Vec<u8>], _: usize) -> Option<bool> { self.0 }
            fn send_sweep(&self, _: &'static ChainParams, _: &Tx) -> Result<(), String> {
                self.1.set(self.1.get() + 1);
                Ok(())
            }
        }
        let node = &crate::sitesvc::tests::shared().node;
        let (mut j, txs) = job(node, "ltc-refund-again", 2, 1, true);
        let p = crate::chains::find("ltctest").unwrap();
        let raws: Vec<Vec<u8>> = txs.iter().map(|t| t.raw.clone()).collect();
        assert_eq!(locked_coin(p, &j, &raws, 1), Some(txs[1].inputs[0].prevout));
        let now = arcade_app::now();
        (j["stopped"], j["stop_at"]) = (json!(true), json!(1));
        assert!(!refund_due(&j, now), "no refund was signed");
        j["refund"] = json!(hex::encode(&txs[0].raw));
        assert!(refund_due(&j, now));
        save(node, &j).unwrap();
        let still = Left(Some(true), Default::default());
        assert!(refund_again(node, &still, p, &mut j).unwrap().is_some());
        assert_eq!((still.1.get(), j["refund"].as_str()), (1, Some(hex::encode(&txs[0].raw).as_str())));
        let gone = Left(Some(false), Default::default());
        assert!(refund_again(node, &gone, p, &mut j).unwrap().is_none());
        assert_eq!((gone.1.get(), refund_due(&j, now + 30 * 86_400)), (0, false));
    }

    /// Every content type the Inscribe tab gives a file (inscribe.js TYPES) is taken as given.
    #[test]
    fn the_tabs_file_types_are_taken() {
        let p = arcade_chain::params::by_key("doge").unwrap();
        for ct in [
            "image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/svg+xml", "text/html;charset=utf-8", "text/javascript", "text/css",
            "application/json", "text/plain;charset=utf-8", "text/markdown;charset=utf-8", "audio/mpeg", "audio/ogg", "audio/wav", "video/mp4",
            "video/webm", "model/gltf-binary", "model/gltf+json", "application/pdf", "application/octet-stream",
        ] {
            let q = quote(p, ct, &[1u8; 700], &Extra::default()).unwrap_or_else(|e| panic!("{ct}: {e}"));
            assert_eq!(q["content_type"], ct);
            assert_eq!(q["pieces"], 3, "{ct}");
        }
    }
    /// Issue #162: Dogecoin (and its testnet) takes a body of 5,000,000 bytes, quoted with its reveals, fees and rounds;
    /// every other chain still refuses one over 400,000. With no data the estimate answers only the chain's limit.
    #[test]
    fn dogecoin_takes_5_mb_the_others_400_kb() {
        let by = |k| arcade_chain::params::by_key(k).unwrap();
        for k in ["doge", "dogetest"] {
            assert_eq!(max_bytes(by(k)), 5_000_000, "{k}");
        }
        for k in ["pep", "peptest", "dgb", "dgbtest", "flop", "wjk", "shic", "ltc", "ltctest", "btctest", "kot", "bel", "lky", "jkc"] {
            assert_eq!(max_bytes(by(k)), 400_000, "{k}");
        }
        let doge = by("doge");
        let q = quote(doge, "image/png", &vec![0x5a; DOGE_MAX_BYTES], &Extra::default()).unwrap();
        let (reveals, rounds) = (q["reveals"].as_u64().unwrap(), q["rounds"].as_u64().unwrap());
        println!("5 MB on Dogecoin: {reveals} reveals, {rounds} rounds, fee {} koinu, total {}", q["fee"], q["total"]);
        assert!((3_400..3_600).contains(&reveals), "{reveals}");
        assert_eq!(rounds, (reveals + 1).div_ceil(crate::chainlimit::LIMIT as u64));
        assert!(q["fee"].as_u64().unwrap() > 0 && q["total"].as_u64().unwrap() > q["fee"].as_u64().unwrap());
        assert_eq!(q["max_file_bytes"], 5_000_000);
        let e = quote(doge, "image/png", &vec![0; DOGE_MAX_BYTES + 1], &Extra::default()).unwrap_err();
        assert!(e.contains("5000000") && e.contains("Dogecoin"), "{e}");
        // The other Doginals chains: 400,000 is quoted, a byte more is refused.
        for k in ["pep", "peptest", "dgb", "flop"] {
            let p = by(k);
            let q = quote(p, "image/png", &vec![0x5a; MAX_BYTES], &Extra::default()).unwrap();
            assert_eq!(q["max_file_bytes"], 400_000, "{k}");
            let e = quote(p, "image/png", &vec![0; MAX_BYTES + 1], &Extra::default()).unwrap_err();
            assert!(e.contains("400000"), "{k}: {e}");
        }
        // Litecoin: over 400,000 refused by the same limit (one reveal takes less anyway).
        let e = quote(by("ltc"), "image/png", &vec![0; MAX_BYTES + 1], &Extra::default()).unwrap_err();
        assert!(e.contains("at most 400000 bytes"), "{e}");
        // The window asks with no data first: the chain's limit alone.
        let node = &crate::sitesvc::tests::shared().node;
        for (k, most) in [("doge", 5_000_000), ("dogetest", 5_000_000), ("pep", 400_000), ("ltc", 400_000)] {
            let v = estimate(node, k, "image/png", &[], &Extra::default()).unwrap();
            assert_eq!((v["chain"].as_str(), v["max_file_bytes"].as_u64()), (Some(k), Some(most)), "{v}");
        }
        // (Bitcoin is written since #137; Kotia has no inscriptions at all.)
        assert!(estimate(node, "kot", "image/png", &[], &Extra::default()).is_err(), "a chain not written here says so");
    }

    /// My inscriptions sorts by the text ord.inscribe_list gives: a small text's, read back from the signed transactions
    /// of either way to inscribe; null for anything else.
    #[test]
    fn a_small_text_is_listed_with_its_text() {
        let node = &crate::sitesvc::tests::shared().node;
        let sk = arcade_wallet::SecretKey::from_slice(&[5; 32]).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
        let own = crate::swaps::p2pkh_of(&pk);
        let coin = Utxo { outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256([0x63; 32]), vout: 0 }, value: 1_000 * 100_000_000, script: own.clone() };
        let mint = r#"{"p":"drc-20","op":"mint","tick":"dogi","amt":"1000"}"#;
        let long = "a".repeat(SMALL_TEXT as usize + 1);
        for (i, (chain, ctype, body, want)) in [
            ("doge", "text/plain;charset=utf-8", mint, Some(mint)),
            ("doge", "text/plain", "wizard.doge", Some("wizard.doge")),
            ("ltc", "application/json", mint, Some(mint)),
            ("doge", "text/plain", long.as_str(), None),
            ("doge", "image/svg+xml", "<svg/>", None),
        ].into_iter().enumerate() {
            let p = arcade_chain::params::by_key(chain).unwrap();
            let (per_kb, dust) = rates(p);
            let ord = chain == "ltc";
            let raws = if ord {
                let f = arcade_wallet::ordtap::Fields { content_type: ctype.as_bytes(), metadata: None, metaprotocol: None, parent: None };
                let o = arcade_wallet::ordtap::inscribe(p, &sk, &[sk], &[coin.clone()], &own, &f, body.as_bytes(), &own, 10_000, per_kb, dust, 1_700_000_000).unwrap();
                vec![o.commit.raw.clone(), o.reveal]
            } else {
                let g = arcade_wallet::ordwrite::doginal(p, &sk, &[coin.clone()], ctype, body.as_bytes(), &own, crate::swaps::POSTAGE, per_kb, dust, 1_700_000_000).unwrap();
                std::iter::once(g.commit.raw.clone()).chain(g.reveals).collect()
            };
            let key = format!("test-small-text-{i}");
            put(node, &format!("{RAWS}{key}"), &pack(&raws)).unwrap();
            let j = json!({"key": key, "chain": chain, "content_type": ctype, "bytes": body.len(), "format": if ord { "ord" } else { "doginals" }});
            assert_eq!(view(node, &j)["text"].as_str(), want, "{chain} {ctype}");
        }
    }

    /// A run's next file pays from the last commit's change while it waits in the pool (one row, as the Arcade
    /// Browser's jobs); not once something spends it, nor once the commit has left the pool.
    #[test]
    fn the_next_file_pays_from_the_last_commits_waiting_change() {
        use crate::sitesvc::tests::{p2pkh, setup, tx};
        let t = setup();
        let (node, p) = (&t.node, t.p);
        // A commit of ours out in the pool: the lock, and 1000 change back to the wallet (tag 1).
        let commit = tx(&[(t.spend.txid, 1)], &[(800, p2pkh(9)), (1000, p2pkh(1))], 7);
        assert!(node.chain.mempool_add(p, &commit, arcade_app::now()).unwrap());
        let j = json!({"key": "test-chain-1", "chain": p.key, "sent": 1, "total": 2, "at": arcade_app::now(),
            "change": format!("{}:1", commit.txid.to_hex()), "change_value": 1000});
        save(node, &j).unwrap();
        let got = waiting_change(node, p, &p2pkh(1));
        assert_eq!(got.len(), 1);
        let op = arcade_chain::OutPoint { txid: commit.txid, vout: 1 };
        assert_eq!((got[0].outpoint, got[0].value), (op, 1000));
        // The wallet's change goes to another address now (another account, another address type): not its coin to sign.
        assert!(waiting_change(node, p, &p2pkh(2)).is_empty());
        // Frozen, by hand or by a mint job that spends it next: left alone, and offered again once let go.
        crate::coinctl::freeze_on(node, p, &[op], true).unwrap();
        assert!(waiting_change(node, p, &p2pkh(1)).is_empty());
        crate::coinctl::freeze_on(node, p, &[op], false).unwrap();
        assert_eq!(waiting_change(node, p, &p2pkh(1)).len(), 1);
        // Spent by a waiting transaction (the next file's commit): not offered again.
        let next = tx(&[(commit.txid, 1)], &[(900, p2pkh(1))], 8);
        assert!(node.chain.mempool_add(p, &next, arcade_app::now()).unwrap());
        assert!(waiting_change(node, p, &p2pkh(1)).is_empty());
        // A commit no longer in the pool (a block has it, or it left): its change is the wallet's own coin, or none.
        assert!(node.chain.mempool_remove(p, &next.txid).unwrap());
        assert!(node.chain.mempool_remove(p, &commit.txid).unwrap());
        assert!(waiting_change(node, p, &p2pkh(1)).is_empty());
    }

    /// Issue #162: a 5 MB Doginal signed whole (about 3,500 reveals, each a standard scriptSig) reads back byte for byte
    /// as the ord index reads it; its journal goes out 25 at a time over about 140 blocks, and a restart partway (the
    /// journal read back from the store, one transaction out that the journal never counted) finishes it with every
    /// transaction sent once, in order.
    #[test]
    fn a_5_mb_doginal_goes_out_over_many_blocks_and_a_restart() {
        let node = &crate::sitesvc::tests::shared().node;
        let p = arcade_chain::params::by_key("doge").unwrap();
        let sk = arcade_wallet::SecretKey::from_slice(&[3; 32]).unwrap();
        let pk = arcade_wallet::secp256k1::PublicKey::from_secret_key(arcade_wallet::secp256k1::SECP256K1, &sk);
        let own = crate::swaps::p2pkh_of(&pk);
        let coin = Utxo { outpoint: arcade_chain::OutPoint { txid: arcade_chain::Hash256([0x62; 32]), vout: 0 }, value: 10_000 * 100_000_000, script: own.clone() };
        let body: Vec<u8> = (0..DOGE_MAX_BYTES).map(|i| (i * 7 + i / 251) as u8).collect();
        let (per_kb, dust) = rates(p);
        let g = arcade_wallet::ordwrite::doginal(p, &sk, &[coin], "image/png", &body, &own, crate::swaps::POSTAGE, per_kb, dust, 1_700_000_000).unwrap();
        let q = quote(p, "image/png", &body, &Extra::default()).unwrap();
        assert_eq!(q["reveals"].as_u64().unwrap() as usize, g.reveals.len());
        // The commit pays every reveal's fee and the postage from one coin: what the quote said, but for the commit's own.
        assert_eq!(g.fees.iter().sum::<u64>() + crate::swaps::POSTAGE, g.commit.outputs[0].value);
        let reveals: std::collections::HashMap<arcade_chain::Hash256, Tx> = g.reveals.iter().map(|r| {
            assert!(r.len() < 100_000, "a standard transaction");
            let t = Tx::parse_with(r, &p.format).unwrap();
            assert!(t.inputs[0].script_sig.len() <= arcade_wallet::ordwrite::MAX_SCRIPT_SIG);
            (t.txid, t)
        }).collect();
        let id = format!("{}i0", g.txids[0].to_hex());
        let read = arcade_ledger::ord::read_from_txs(p, &id, &g.txids, &|h| reveals.get(h).cloned()).unwrap();
        assert_eq!(read.ctype, "image/png");
        assert!(read.body == body, "the index reads back the 5 MB body whole");

        // The journal, as ord.inscribe writes it (all signed, nothing out yet).
        let key = "test-doge-5mb".to_string();
        let mut raws = vec![g.commit.raw.clone()];
        raws.extend(g.reveals.iter().cloned());
        let total = raws.len();
        put(node, &format!("{RAWS}{key}"), &pack(&raws)).unwrap();
        let txids: Vec<arcade_chain::Hash256> = std::iter::once(g.commit.txid).chain(g.txids.iter().copied()).collect();
        let mut j = json!({"key": key, "chain": "doge", "content_type": "image/png", "bytes": body.len(), "id": id,
            "txids": txids.iter().map(|t| t.to_hex()).collect::<Vec<_>>(), "total": total, "sent": 0, "waiting": 0, "done": false,
            "error": null, "at": arcade_app::now(), "format": "doginals"});
        save(node, &j).unwrap();
        let net = Fake::default();
        net.rows.set(true);
        // ord.inscribe sends the first two; then the background pass, 5 a turn, until the row is full; then a block.
        advance_with(node, &net, &mut j, FIRST).unwrap();
        let mut blocks = 0;
        let mut restarted = false;
        let mut pre_out = None;
        loop {
            let before = j["sent"].as_u64().unwrap();
            let v = advance_with(node, &net, &mut j, 5).unwrap();
            if v["state"] == "sent" {
                break;
            }
            if j["sent"].as_u64().unwrap() == before {
                // The row is full (25 waiting): nothing more until a block.
                assert_eq!(j["waiting"].as_u64(), Some(crate::chainlimit::LIMIT as u64), "{v}");
                assert!(v["note"].as_str().is_some_and(|n| !n.is_empty()));
                net.block();
                blocks += 1;
            }
            if blocks == 70 && !restarted {
                // A restart halfway: the next transaction went out but arcaded stopped before the journal said so.
                restarted = true;
                let sent = j["sent"].as_u64().unwrap() as usize;
                assert!(sent > 1_000 && sent < total - 1_000, "{sent}");
                net.held.borrow_mut().insert(txids[sent]);
                pre_out = Some(txids[sent]);
                net.waiting.set(net.waiting.get() + 1);
                j = journal(node, &key).expect("the journal outlives the process");
                assert_eq!(j["sent"].as_u64(), Some(sent as u64));
                assert!(due(&j, arcade_app::now()), "the background pass takes it up again");
            }
        }
        assert!(restarted);
        let k = kept(node, &j);
        assert_eq!((k["sent"].as_u64(), k["done"].as_bool()), (Some(total as u64), Some(true)));
        // Every transaction once, in order: the one out before the restart was found, not sent again.
        let relayed = net.relayed.borrow();
        assert_eq!(relayed.len(), total - 1);
        let missing: Vec<_> = txids.iter().filter(|t| !relayed.contains(t)).copied().collect();
        assert_eq!(missing, vec![pre_out.unwrap()], "only the one already out");
        let order: Vec<_> = txids.iter().filter(|t| relayed.contains(t)).copied().collect();
        assert_eq!(*relayed, order, "in order");
        println!("{total} transactions in {} blocks", blocks + 1);
        assert!((total.div_ceil(crate::chainlimit::LIMIT)..=total.div_ceil(crate::chainlimit::LIMIT) + 2).contains(&(blocks + 1)), "{blocks}");
        // Asked again (the same bytes): already inscribed, nothing sent again.
        let n = net.relayed.borrow().len();
        drop(relayed);
        let mut again = journal(node, &key).unwrap();
        assert_eq!(advance_with(node, &net, &mut again, usize::MAX).unwrap()["note"], "already inscribed: nothing was sent again");
        assert_eq!(net.relayed.borrow().len(), n);
    }
}
