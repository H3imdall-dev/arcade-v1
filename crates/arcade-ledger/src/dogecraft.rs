//! Dogecraft (the Dogemaps Edition game) on Dogecoin: its map saves, its crates, and the crates' market, riding on the
//! ord index with the maps index (it is a Dogemaps game: an arcade keeping maps keeps this too, and nothing is
//! rebuilt to start it). The game's rules are its v1-index-dogecraft.md; docs/DOGECRAFT.md says what is kept here.
//!
//! Inscriptions read: JSON (`application/json`) objects with `"p": "dogecraft"`, and every inscription the creator's
//! address is first sent (its crates). The maker of an inscription is the address it was first sent to.
//! - `op: "save"` (from [`Cfg::saves_from`], at most 8,192 bytes): a map's build. Kept as it came; which save counts
//!   is worked out when asked ([`saves`]): made by the map's holder, held by them still, and made after the map last
//!   moved to them; the highest `rev`, then the newest.
//! - `op: "crates"` (from [`Cfg::crates_from`], made by the creator): a list of crates. A crate must be an inscription
//!   first sent to the creator from `crates_from` on; the first list naming one decides its `n`, kind and tier. Lists
//!   with `"test": true` count until the first list without it; from that block on, test crates count for nothing.
//! - `op: "open"` (at most 1,024 bytes): a receipt. It opens the crate when its maker is `by`, `by` holds the crate,
//!   `by` isn't the creator, the crate isn't listed, owes no market fee and isn't opened already, and (a supply crate)
//!   `map` is a claimed Dogemap. Whether its supplies can be used is asked of the map later: `by` must hold the map
//!   and it must not have moved since the receipt's block ([`map_held_since`]).
//! - `op: "list"` (at most 4,096 bytes): a listing. Its signed offer must spend the crate's coin (alone at the coin's
//!   start) as input 1 with SIGHASH_SINGLE|ANYONECANPAY, signed by `seller`'s key, its output 1 paying `seller` at
//!   least `price - fee`; `fee` at least 1% of `price` and 0.01 DOGE. The newest such listing counts; it is dead once
//!   the crate's coin moves.
//!
//! - Mint offers: a crate list may carry `"mint": {"to": <the creator>}` and, per crate, `price` and `psbt`: the
//!   creator's offer for the crate, as a listing's (input 1 the crate's coin, alone at its start, signed
//!   SIGHASH_SINGLE|ANYONECANPAY by the creator's key; output 1 paying the creator at least `price`), with or without
//!   the coin's previous transaction. The newest counted list's offer for a crate counts; it is dead once the coin moves
//!   any other way. A mint is a sale from the creator: no market fee is owed.
//!
//! Sales: a transaction spending the crate's coin with a live listing's own signature. Its market fee is paid when an
//! output other than the seller's pays the creator at least `fee`; else the crate owes it. A crate's holder pays what
//! it owes by sending the crate to their own address with the fee to the creator in the same transaction.
//!
//! Tables (riding on ord.v1 with maps, undo-logged with each block; C = chain number):
//!   maps.dogecraft.v1.cand     C|iid                    -> {h holder, t txid (internal hex), v vout, o offset, at height}
//!   maps.dogecraft.v1.save     C|map n u64|number u64   -> {i id, r rev, m maker, h height}
//!   maps.dogecraft.v1.list     C|number u64             -> {i id, test, h, count}
//!   maps.dogecraft.v1.crate    C|iid                    -> {n, kind, tier, test, list, h}
//!   maps.dogecraft.v1.held     C|holder (var)|iid       -> ()
//!   maps.dogecraft.v1.state    C|"real"                 -> height u32 (the first list without "test")
//!                              C|"fill"                 -> the save fill's place (not undo-logged; [`fill`])
//!   maps.dogecraft.v1.open     C|crate iid              -> {receipt, by, map, h, number}
//!   maps.dogecraft.v1.opened   C|by (var)|crate iid     -> ()
//!   maps.dogecraft.v1.listing  C|crate iid              -> {id, number, h, price, fee, seller, t, v, sig, pk, pay, psbt}
//!   maps.dogecraft.v1.sale     C|crate iid|h u32|txid   -> {buyer, seller, price, fee, paid, h, txid, listing}
//!   maps.dogecraft.v1.sale_by  C|address (var)|crate iid|h u32|txid -> ()
//!   maps.dogecraft.v1.fee      C|crate iid              -> {owed, sold_for, h}
//!   maps.dogecraft.v1.mint     C|crate iid              -> {price, pay, sig, pk, t, v, psbt, list, h; sold txid, buyer, sh once minted}

use crate::ord::{iid_str, parse_iid, Born, Moved, OrdHook};
use arcade_chain::encode::write_varint;
use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, Tx};
use arcade_chaindb::undo::Logged;
use arcade_chaindb::ChainDb;
use arcade_store::{KeyBuf, Result, TableDef};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const P: &str = "dogecraft";
pub const CAND: &str = "maps.dogecraft.v1.cand";
pub const SAVE: &str = "maps.dogecraft.v1.save";
pub const LIST: &str = "maps.dogecraft.v1.list";
pub const CRATE: &str = "maps.dogecraft.v1.crate";
pub const HELD: &str = "maps.dogecraft.v1.held";
pub const STATE: &str = "maps.dogecraft.v1.state";
pub const OPEN: &str = "maps.dogecraft.v1.open";
pub const OPENED: &str = "maps.dogecraft.v1.opened";
pub const LISTING: &str = "maps.dogecraft.v1.listing";
pub const SALE: &str = "maps.dogecraft.v1.sale";
pub const SALE_BY: &str = "maps.dogecraft.v1.sale_by";
pub const FEE: &str = "maps.dogecraft.v1.fee";
pub const MINT: &str = "maps.dogecraft.v1.mint";
pub const TABLES: &[&str] = &[CAND, SAVE, LIST, CRATE, HELD, STATE, OPEN, OPENED, LISTING, SALE, SALE_BY, FEE, MINT];

/// The creator of Dogecraft's crates on Dogecoin (@the_wizard): its crate lists are the only ones that count, and
/// the 1% market fee is paid to it.
pub const DOGE_CREATOR: &str = "DFfG4T1xqjPFh6rNc3wdJhjp4BTTw8rsDN";
/// The game's saves are read from this block (the game's own `Chain.SINCE`).
pub const DOGE_SAVES_FROM: u32 = 6_500_000;
/// Crates are read from this block: inscriptions first sent to the creator from here on can be crates.
pub const DOGE_CRATES_FROM: u32 = 6_508_000;
/// Largest save, receipt and listing.
pub const SAVE_MOST: usize = 8192;
pub const OPEN_MOST: usize = 1024;
pub const LIST_MOST: usize = 4096;
/// Largest crate list (with its mint offers: about 500 bytes a crate).
pub const LISTS_MOST: usize = 524_288;
/// Smallest market fee: 0.01 DOGE (never dust).
pub const LEAST_FEE: u64 = 1_000_000;
/// The characters a Character Crate gives, in order, with their weights (the game's CrateTables.CHARACTERS).
pub const CHARACTERS: [(&str, u32); 6] = [("billy", 25), ("dead", 25), ("briggimus", 18), ("punk", 18), ("minidoge", 10), ("heimdall", 4)];

/// Where the game is read on a chain.
#[derive(Clone, Debug)]
pub struct Cfg {
    pub saves_from: u32,
    pub crates_from: u32,
    pub creator: String,
}

/// Dogecoin; and on a regtest chain, when `ARCADE_DOGECRAFT_CREATOR` names a creator (tests: their own key).
pub fn cfg(p: &ChainParams) -> Option<Cfg> {
    match p.key {
        "doge" => Some(Cfg { saves_from: DOGE_SAVES_FROM, crates_from: DOGE_CRATES_FROM, creator: DOGE_CREATOR.into() }),
        _ if p.net.ends_with("reg") => {
            let c = std::env::var("ARCADE_DOGECRAFT_CREATOR").ok().filter(|c| !c.is_empty())?;
            Some(Cfg { saves_from: 0, crates_from: 0, creator: c })
        }
        _ => None,
    }
}

/// The smallest fee a listing at `price` (koinu) may carry: 1%, rounded up, and at least 0.01 DOGE.
pub fn least_fee(price: u64) -> u64 {
    price.div_ceil(100).max(LEAST_FEE)
}

fn k(c: u16, iid: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(iid).done()
}

fn kv(c: u16, who: &str, iid: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).var(who.as_bytes()).bytes(iid).done()
}

fn state_key(c: u16, what: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(what).done()
}

fn jget(l: &Logged, t: &str, key: &[u8]) -> Result<Option<Value>> {
    Ok(l.get(t, key)?.and_then(|v| serde_json::from_slice(&v).ok()))
}

fn jput(l: &Logged, t: &str, key: &[u8], v: &Value) -> Result<()> {
    l.put(t, key, v.to_string().as_bytes())
}

fn is_json(ct: &str) -> bool {
    ct.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")
}

/// "<n>.dogemap": n.
pub fn map_n(s: &str) -> Option<u64> {
    let n = s.strip_suffix(".dogemap")?;
    let ok = !n.is_empty() && n.len() <= 10 && (n.len() == 1 || !n.starts_with('0')) && n.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| n.parse().ok()).flatten()
}

fn num(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().filter(|s| s.len() <= 20).and_then(|s| s.parse().ok()))
}

fn real_at(l: &Logged, c: u16) -> Result<Option<u32>> {
    Ok(l.get(STATE, &state_key(c, b"real"))?.filter(|v| v.len() == 4).map(|v| u32::from_be_bytes(v[..4].try_into().unwrap())))
}

/// A crate still counts: a real one, or a test one before the first real list.
fn counts(cr: &Value, real: Option<u32>) -> bool {
    cr["test"] != true || real.is_none()
}

/// The pushes of a scriptSig (None: anything but pushes).
pub fn pushes(s: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let op = s[i];
        i += 1;
        let n = match op {
            0 => 0,
            1..=0x4b => op as usize,
            0x4c => {
                let n = *s.get(i)? as usize;
                i += 1;
                n
            }
            0x4d => {
                let n = u16::from_le_bytes(s.get(i..i + 2)?.try_into().ok()?) as usize;
                i += 2;
                n
            }
            _ => return None,
        };
        out.push(s.get(i..i + n)?.to_vec());
        i += n;
    }
    Some(out)
}

/// Legacy SIGHASH_SINGLE|ANYONECANPAY digest of input `i` spending `script_code`.
pub fn sighash_single_acp(tx: &Tx, i: usize, script_code: &[u8], hash_type: u32) -> Option<[u8; 32]> {
    let inp = tx.inputs.get(i)?;
    let out = tx.outputs.get(i)?;
    let mut o = tx.version.to_le_bytes().to_vec();
    if let Some(t) = tx.time {
        o.extend_from_slice(&t.to_le_bytes());
    }
    write_varint(&mut o, 1);
    o.extend_from_slice(&inp.prevout.txid.0);
    o.extend_from_slice(&inp.prevout.vout.to_le_bytes());
    write_varint(&mut o, script_code.len() as u64);
    o.extend_from_slice(script_code);
    o.extend_from_slice(&inp.sequence.to_le_bytes());
    write_varint(&mut o, i as u64 + 1);
    for _ in 0..i {
        o.extend_from_slice(&u64::MAX.to_le_bytes());
        write_varint(&mut o, 0);
    }
    o.extend_from_slice(&out.value.to_le_bytes());
    write_varint(&mut o, out.script_pubkey.len() as u64);
    o.extend_from_slice(&out.script_pubkey);
    o.extend_from_slice(&tx.lock_time.to_le_bytes());
    o.extend_from_slice(&hash_type.to_le_bytes());
    Some(arcade_chain::hash::sha256d(&o).0)
}

fn read_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let f = *b.get(*i)?;
    *i += 1;
    let n = match f {
        0xfd => 2,
        0xfe => 4,
        0xff => 8,
        x => return Some(x as u64),
    };
    let s = b.get(*i..*i + n)?;
    *i += n;
    let mut v = [0u8; 8];
    v[..n].copy_from_slice(s);
    Some(u64::from_le_bytes(v))
}

/// One PSBT key-value map: (key, value) pairs until its 0x00.
fn read_map(b: &[u8], i: &mut usize) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = Vec::new();
    loop {
        let kl = read_varint(b, i)? as usize;
        if kl == 0 {
            return Some(out);
        }
        let key = b.get(*i..*i + kl)?.to_vec();
        *i += kl;
        let vl = read_varint(b, i)? as usize;
        let val = b.get(*i..*i + vl)?.to_vec();
        *i += vl;
        out.push((key, val));
        if out.len() > 1000 {
            return None;
        }
    }
}

/// A listing's (or a mint's) signed offer, checked: it spends coin (`txid` internal bytes, `vout`) as input 1, signed with
/// SIGHASH_SINGLE|ANYONECANPAY by the key of `seller_script` (P2PKH), and its output 1 pays `seller_script`.
/// (signature with its hash type, public key, output 1's value).
pub fn offer(p: &ChainParams, psbt_b64: &str, txid: &[u8; 32], vout: u32, seller_script: &[u8]) -> std::result::Result<(Vec<u8>, Vec<u8>, u64), String> {
    use base64::Engine as _;
    let b = base64::engine::general_purpose::STANDARD.decode(psbt_b64.trim()).map_err(|_| "psbt: not base64")?;
    if b.get(..5) != Some(&b"psbt\xff"[..]) {
        return Err("psbt: not a PSBT".into());
    }
    let mut i = 5;
    let global = read_map(&b, &mut i).ok_or("psbt: bad global map")?;
    let raw = global.iter().find(|(k, _)| k.as_slice() == [0u8]).map(|x| x.1.clone()).ok_or("psbt: no unsigned transaction")?;
    let tx = Tx::parse_with(&raw, &p.format).map_err(|_| "psbt: bad unsigned transaction")?;
    if tx.inputs.len() < 2 || tx.outputs.len() < 2 {
        return Err("the offer must have the crate as input 1 and the seller's payment as output 1".into());
    }
    let mut maps = Vec::new();
    for _ in 0..tx.inputs.len() {
        maps.push(read_map(&b, &mut i).ok_or("psbt: bad input map")?);
    }
    let inp = &tx.inputs[1];
    if inp.prevout.txid.0 != *txid || inp.prevout.vout != vout {
        return Err("the offer's input 1 isn't the crate's coin".into());
    }
    let m = &maps[1];
    // (Its previous transaction may be left out: a legacy signature doesn't cover the coin's value, and the callers
    // know the coin is the seller's. When it is there, it must be the coin's.)
    if let Some((_, prev_raw)) = m.iter().find(|(k, _)| k.as_slice() == [0u8]) {
        let prev = Tx::parse_with(prev_raw, &p.format).map_err(|_| "psbt: bad previous transaction")?;
        if prev.txid != inp.prevout.txid || prev.outputs.get(vout as usize).map(|o| o.script_pubkey.as_slice()) != Some(seller_script) {
            return Err("the crate's coin isn't the seller's".into());
        }
    }
    let (key, sig) = m.iter().find(|(k, _)| k.first() == Some(&2)).ok_or("the offer isn't signed")?;
    let pk = key[1..].to_vec();
    if sig.last() != Some(&0x83) {
        return Err("the offer must be signed SIGHASH_SINGLE|ANYONECANPAY".into());
    }
    if seller_script.len() != 25 || seller_script[..3] != [0x76, 0xa9, 0x14] || arcade_chain::hash::hash160(&pk)[..] != seller_script[3..23] {
        return Err("the offer isn't signed by the seller's key".into());
    }
    let digest = sighash_single_acp(&tx, 1, seller_script, 0x83).ok_or("psbt: no output 1")?;
    let mut s = secp256k1::ecdsa::Signature::from_der_lax(&sig[..sig.len() - 1]).map_err(|_| "the offer's signature isn't DER")?;
    s.normalize_s();
    let key = secp256k1::PublicKey::from_slice(&pk).map_err(|_| "the offer's public key isn't valid")?;
    secp256k1::SECP256K1.verify_ecdsa(&secp256k1::Message::from_digest(digest), &s, &key).map_err(|_| "the offer's signature doesn't verify")?;
    let out = &tx.outputs[1];
    if out.script_pubkey != seller_script {
        return Err("the offer's output 1 doesn't pay the seller".into());
    }
    Ok((sig.clone(), pk, out.value))
}

/// The character a Character Crate gave: the game's CrateTables.character, drawn the same way.
pub fn character(crate_id: &str, receipt: &str, block_hash: &str) -> &'static str {
    let seed = hex::encode(Sha256::digest(format!("{}:{}:{}", crate_id.to_lowercase(), receipt.to_lowercase(), block_hash.to_lowercase()).as_bytes()));
    let d = hex::encode(Sha256::digest(format!("{seed}:0").as_bytes()));
    let u = u32::from_str_radix(&d[..8], 16).unwrap_or(0) as f64 / 4294967296.0;
    let total: u32 = CHARACTERS.iter().map(|c| c.1).sum();
    let mut at = u * total as f64;
    for (key, w) in CHARACTERS {
        if at < w as f64 {
            return key;
        }
        at -= w as f64;
    }
    CHARACTERS[CHARACTERS.len() - 1].0
}

pub struct DogecraftHook;

impl OrdHook for DogecraftHook {
    fn name(&self) -> &'static str {
        "dogecraft"
    }
    fn tables(&self) -> Vec<TableDef> {
        TABLES.iter().map(|t| TableDef::plain(t)).collect()
    }
    fn born(&self, l: &Logged, c: u16, b: &Born) -> Result<()> {
        let Some(cf) = cfg(b.params) else { return Ok(()) };
        // Anything first sent to the creator may become a crate: followed from its birth.
        if b.height >= cf.crates_from && b.landed.as_deref() == Some(cf.creator.as_str()) {
            if let Some((v, o)) = b.at {
                jput(l, CAND, &k(c, b.iid), &json!({"h": cf.creator, "t": hex::encode(b.txid.0), "v": v, "o": o, "at": b.height}))?;
            }
        }
        if !is_json(b.ctype) || b.body.len() > LISTS_MOST {
            return Ok(());
        }
        let Ok(v) = serde_json::from_slice::<Value>(b.body) else { return Ok(()) };
        if v["p"] != P {
            return Ok(());
        }
        let maker = b.landed.clone().unwrap_or_default();
        if maker.is_empty() {
            return Ok(());
        }
        match v["op"].as_str() {
            Some("save") if b.height >= cf.saves_from && b.body.len() <= SAVE_MOST => {
                let (Some(n), Some(rev)) = (v["map"].as_str().and_then(map_n), num(&v["rev"]).or(Some(0))) else { return Ok(()) };
                let key = KeyBuf::new().u16(c).u64(n).u64(b.number).done();
                jput(l, SAVE, &key, &json!({"i": iid_str(b.iid), "r": rev, "m": maker, "h": b.height}))
            }
            Some("crates") if b.height >= cf.crates_from && maker == cf.creator => crates_born(l, c, b.params, b.number, b.height, b.iid, &v, &cf.creator),
            Some("open") if b.height >= cf.crates_from && b.body.len() <= OPEN_MOST => open_born(l, c, b, &v, &maker, &cf),
            Some("list") if b.height >= cf.crates_from && b.body.len() <= LIST_MOST => list_born(l, c, b, &v, &maker, &cf),
            _ => Ok(()),
        }
    }
    fn moved(&self, l: &Logged, c: u16, m: &Moved) -> Result<()> {
        let Some(cf) = cfg(m.params) else { return Ok(()) };
        let ck = k(c, m.iid);
        let Some(cand) = jget(l, CAND, &ck)? else { return Ok(()) };
        let to = m.to.clone().filter(|_| m.at.is_some()).unwrap_or_default();
        let was = cand["h"].as_str().unwrap_or("").to_string();
        if jget(l, CRATE, &ck)?.is_some() {
            let listing = jget(l, LISTING, &ck)?.filter(|x| x["t"] == cand["t"] && x["v"] == cand["v"]);
            let mint = jget(l, MINT, &ck)?.filter(|x| x["sold"].is_null() && x["t"] == cand["t"] && x["v"] == cand["v"]);
            let mut minted = false;
            if let Some(tx) = m.tx {
                let creator = crate::address::script_for_address(m.params, &cf.creator).unwrap_or_default();
                let fee_row = jget(l, FEE, &ck)?;
                let mut owed = fee_row.as_ref().and_then(|f| f["owed"].as_u64()).unwrap_or(0);
                let mut sold_for = fee_row.as_ref().and_then(|f| f["sold_for"].as_u64()).unwrap_or(0);
                // Spent as input 1 with an offer's own signature.
                let by_offer = |x: &Value| {
                    tx.inputs.get(1).is_some_and(|i| {
                        hex::encode(i.prevout.txid.0) == x["t"].as_str().unwrap_or("")
                            && Some(i.prevout.vout as u64) == x["v"].as_u64()
                            && pushes(&i.script_sig).is_some_and(|p| p.len() == 2 && hex::encode(&p[0]) == x["sig"].as_str().unwrap_or("") && hex::encode(&p[1]) == x["pk"].as_str().unwrap_or(""))
                    })
                };
                let sale = listing.as_ref().filter(|x| by_offer(x));
                let mint_sale = mint.as_ref().filter(|x| by_offer(x));
                let to_creator = |skip_one: bool| -> u64 {
                    tx.outputs.iter().enumerate().filter(|(j, o)| !(skip_one && *j == 1) && !creator.is_empty() && o.script_pubkey == creator).map(|(_, o)| o.value).sum()
                };
                if let Some(x) = mint_sale {
                    // A mint: a sale from the creator, paid in full (no market fee).
                    let price = x["price"].as_u64().unwrap_or(0);
                    let txid = m.txid.0;
                    let row = json!({"buyer": to, "seller": cf.creator, "price": price, "fee": 0, "paid": true, "h": m.height,
                                     "txid": m.txid.to_hex(), "mint": true});
                    jput(l, SALE, &KeyBuf::new().u16(c).bytes(m.iid).u32(m.height).bytes(&txid).done(), &row)?;
                    for who in [to.as_str(), cf.creator.as_str()] {
                        if !who.is_empty() {
                            l.put(SALE_BY, &KeyBuf::new().u16(c).var(who.as_bytes()).bytes(m.iid).u32(m.height).bytes(&txid).done(), &[])?;
                        }
                    }
                    let mut sold = x.clone();
                    sold["sold"] = json!(m.txid.to_hex());
                    sold["buyer"] = json!(to);
                    sold["sh"] = json!(m.height);
                    jput(l, MINT, &ck, &sold)?;
                    minted = true;
                } else if let Some(x) = sale {
                    let (price, fee) = (x["price"].as_u64().unwrap_or(0), x["fee"].as_u64().unwrap_or(0));
                    let paid = to_creator(true);
                    let txid = m.txid.0;
                    let row = json!({"buyer": to, "seller": x["seller"], "price": price, "fee": fee, "paid": paid >= fee, "h": m.height,
                                     "txid": m.txid.to_hex(), "listing": x["id"]});
                    jput(l, SALE, &KeyBuf::new().u16(c).bytes(m.iid).u32(m.height).bytes(&txid).done(), &row)?;
                    for who in [to.as_str(), x["seller"].as_str().unwrap_or("")] {
                        if !who.is_empty() {
                            l.put(SALE_BY, &KeyBuf::new().u16(c).var(who.as_bytes()).bytes(m.iid).u32(m.height).bytes(&txid).done(), &[])?;
                        }
                    }
                    owed = (owed + fee).saturating_sub(paid);
                    sold_for = price;
                } else if owed > 0 && !to.is_empty() && to == was {
                    owed = owed.saturating_sub(to_creator(false));
                }
                if owed > 0 {
                    jput(l, FEE, &ck, &json!({"owed": owed, "sold_for": sold_for, "h": m.height}))?;
                } else if fee_row.is_some() {
                    l.del(FEE, &ck)?;
                }
            }
            if l.get(LISTING, &ck)?.is_some() {
                l.del(LISTING, &ck)?;
            }
            // Moved any other way: its mint offer is dead.
            if mint.is_some() && !minted {
                l.del(MINT, &ck)?;
            }
            if !was.is_empty() {
                l.del(HELD, &kv(c, &was, m.iid))?;
            }
            if !to.is_empty() {
                l.put(HELD, &kv(c, &to, m.iid), &[])?;
            }
        }
        let (v, o) = m.at.unwrap_or((0, 0));
        let t = if m.at.is_some() { hex::encode(m.txid.0) } else { String::new() };
        jput(l, CAND, &ck, &json!({"h": to, "t": t, "v": v, "o": o, "at": m.height}))
    }
}

/// A crate list from the creator (inscription `iid`, number `number`, block `height`), with its mint offers.
#[allow(clippy::too_many_arguments)]
fn crates_born(l: &Logged, c: u16, p: &ChainParams, number: u64, height: u32, iid: &[u8], v: &Value, creator: &str) -> Result<()> {
    let test = v["test"] == true;
    let real = real_at(l, c)?;
    if test && real.is_some() {
        return Ok(());
    }
    let Some(list) = v["crates"].as_array() else { return Ok(()) };
    let creator_script = if v["mint"]["to"].as_str() == Some(creator) { crate::address::script_for_address(p, creator) } else { None };
    let mut added = 0u32;
    for e in list.iter().take(10_000) {
        let Some(id) = e["id"].as_str().and_then(parse_iid) else { continue };
        let ck = k(c, &id);
        let Some(cand) = jget(l, CAND, &ck)? else { continue };
        if l.get(CRATE, &ck)?.is_none() {
            let kind = match e["kind"].as_str() {
                Some("supply") => "supply",
                Some("character") => "character",
                _ => continue,
            };
            let tier = e["tier"].as_u64().unwrap_or(1);
            if !(1..=3).contains(&tier) {
                continue;
            }
            let n = &e["n"];
            let n_ok = n.as_u64().is_some_and(|x| x > 0) || n.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 16 && s.bytes().all(|c| c.is_ascii_digit()));
            if !n_ok {
                continue;
            }
            jput(l, CRATE, &ck, &json!({"n": n, "kind": kind, "tier": tier, "test": test, "list": number, "h": height}))?;
            if let Some(h) = cand["h"].as_str().filter(|h| !h.is_empty()) {
                l.put(HELD, &kv(c, h, &id), &[])?;
            }
            added += 1;
        }
        if let Some(cs) = &creator_script {
            mint_offer(l, &ck, &cand, e, p, creator, cs, number, height)?;
        }
    }
    if added > 0 {
        jput(l, LIST, &KeyBuf::new().u16(c).u64(number).done(), &json!({"i": iid_str(iid), "test": test, "h": height, "count": added}))?;
        if !test && real.is_none() {
            l.put(STATE, &state_key(c, b"real"), &height.to_be_bytes())?;
        }
    }
    Ok(())
}

/// A crate list's mint offer for one crate (`e`: {price, psbt}): kept when the crate is on the creator's address, alone
/// at its coin's start, and the offer spends that coin signed by the creator and pays the creator at least `price`.
#[allow(clippy::too_many_arguments)]
fn mint_offer(l: &Logged, ck: &[u8], cand: &Value, e: &Value, p: &ChainParams, creator: &str, creator_script: &[u8], number: u64, height: u32) -> Result<()> {
    let Some(price) = e["price"].as_u64().filter(|x| *x > 0) else { return Ok(()) };
    if cand["h"].as_str() != Some(creator) || cand["o"] != 0 {
        return Ok(());
    }
    let Some(t) = cand["t"].as_str().and_then(|t| hex::decode(t).ok()).and_then(|t| <[u8; 32]>::try_from(t).ok()) else { return Ok(()) };
    let vout = cand["v"].as_u64().unwrap_or(0) as u32;
    let Ok((sig, pk, pay)) = offer(p, e["psbt"].as_str().unwrap_or(""), &t, vout, creator_script) else { return Ok(()) };
    if pay < price {
        return Ok(());
    }
    jput(l, MINT, ck, &json!({"price": price, "pay": pay, "sig": hex::encode(sig), "pk": hex::encode(pk), "t": cand["t"], "v": vout,
                              "psbt": e["psbt"], "list": number, "h": height}))
}

/// The crate a receipt or listing names, when it counts and `n` matches: (key, crate, its place now).
fn named(l: &Logged, c: u16, v: &Value) -> Result<Option<(Vec<u8>, Value, Value)>> {
    let Some(id) = v["crate"].as_str().and_then(parse_iid) else { return Ok(None) };
    let ck = k(c, &id);
    let (Some(cr), Some(cand)) = (jget(l, CRATE, &ck)?, jget(l, CAND, &ck)?) else { return Ok(None) };
    if v["n"] != cr["n"] || !counts(&cr, real_at(l, c)?) {
        return Ok(None);
    }
    Ok(Some((ck, cr, cand)))
}

fn live_listing(l: &Logged, ck: &[u8], cand: &Value) -> Result<bool> {
    Ok(jget(l, LISTING, ck)?.is_some_and(|x| x["t"] == cand["t"] && x["v"] == cand["v"]))
}

fn open_born(l: &Logged, c: u16, b: &Born, v: &Value, maker: &str, cf: &Cfg) -> Result<()> {
    let Some((ck, cr, cand)) = named(l, c, v)? else { return Ok(()) };
    if v["by"].as_str() != Some(maker) || maker == cf.creator || cand["h"].as_str() != Some(maker) {
        return Ok(());
    }
    if l.get(OPEN, &ck)?.is_some() || l.get(FEE, &ck)?.is_some() || live_listing(l, &ck, &cand)? {
        return Ok(());
    }
    let map = if cr["kind"] == "supply" {
        let Some(m) = v["map"].as_str() else { return Ok(()) };
        let Some(n) = map_n(m) else { return Ok(()) };
        if l.get(crate::maps::MAP, &crate::maps::claim_key(c, "dogemap", n))?.is_none() {
            return Ok(());
        }
        json!(m)
    } else {
        Value::Null
    };
    jput(l, OPEN, &ck, &json!({"receipt": iid_str(b.iid), "by": maker, "map": map, "h": b.height, "number": b.number}))?;
    l.put(OPENED, &kv(c, maker, &ck[2..]), &[])
}

fn list_born(l: &Logged, c: u16, b: &Born, v: &Value, maker: &str, cf: &Cfg) -> Result<()> {
    let Some((ck, cr, cand)) = named(l, c, v)? else { return Ok(()) };
    if v["seller"].as_str() != Some(maker) || maker == cf.creator || cand["h"].as_str() != Some(maker) || cand["o"] != 0 {
        return Ok(());
    }
    if l.get(OPEN, &ck)?.is_some() && cr["kind"] != "character" {
        return Ok(());
    }
    let (Some(price), Some(fee)) = (v["price"].as_u64(), v["fee"].as_u64()) else { return Ok(()) };
    if fee < least_fee(price) || fee >= price {
        return Ok(());
    }
    let Some(seller_script) = crate::address::script_for_address(b.params, maker) else { return Ok(()) };
    let Some(t) = cand["t"].as_str().and_then(|t| hex::decode(t).ok()).and_then(|t| <[u8; 32]>::try_from(t).ok()) else { return Ok(()) };
    let vout = cand["v"].as_u64().unwrap_or(0) as u32;
    let Ok((sig, pk, paid)) = offer(b.params, v["psbt"].as_str().unwrap_or(""), &t, vout, &seller_script) else { return Ok(()) };
    if paid < price - fee {
        return Ok(());
    }
    jput(l, LISTING, &ck, &json!({"id": iid_str(b.iid), "number": b.number, "h": b.height, "price": price, "fee": fee, "seller": maker,
                                  "t": cand["t"], "v": vout, "sig": hex::encode(sig), "pk": hex::encode(pk), "pay": paid,
                                  "psbt": v["psbt"]}))
}

// ---------------------------------------------------------------- reads

fn rget(db: &ChainDb, c: u16, t: &str, key: &[u8]) -> Option<Value> {
    db.store(c).read(|r| r.get(t, key)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
}

fn rscan(db: &ChainDb, c: u16, t: &str, pre: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    db.store(c).read(|r| r.scan_prefix(t, pre)).unwrap_or_default()
}

/// The height of the first real crate list (None: still testing).
pub fn real_height(db: &ChainDb, c: u16) -> Option<u32> {
    db.store(c).read(|r| r.get(STATE, &state_key(c, b"real"))).ok().flatten().filter(|v| v.len() == 4).map(|v| u32::from_be_bytes(v[..4].try_into().unwrap()))
}

/// Since which block `who` has held map `claim` without it moving (None: they don't hold it).
pub fn map_held_since(db: &ChainDb, p: &ChainParams, claim: &str, who: &str) -> Option<u32> {
    let (_, id) = crate::maps::lookup(db, p.chain_no, claim)?;
    let (op, _) = crate::ord::location(db, p, &id)?;
    let coin = db.coin(p, &op).ok()??;
    (crate::address::address_of(&coin.script, p).as_deref() == Some(who)).then_some(coin.height)
}

fn block_of(db: &ChainDb, c: u16, h: u32) -> (String, Option<u32>) {
    match db.hash_at(c, h).ok().flatten() {
        Some(hash) => {
            let time = db.header(c, &hash).ok().flatten().map(|r| r.header.time);
            (hash.to_hex(), time)
        }
        None => (String::new(), None),
    }
}

/// One crate, as the game reads it (None: not on a list).
pub fn crate_info(db: &ChainDb, p: &ChainParams, id: &str) -> Option<Value> {
    let c = p.chain_no;
    let iid = parse_iid(id)?;
    let ck = k(c, &iid);
    let cr = rget(db, c, CRATE, &ck)?;
    let cand = rget(db, c, CAND, &ck).unwrap_or(Value::Null);
    let real = cr["test"] != true || real_height(db, c).is_none();
    let id = iid_str(&iid);
    let open = rget(db, c, OPEN, &ck).map(|o| {
        let h = o["h"].as_u64().unwrap_or(0) as u32;
        let (hash, time) = block_of(db, c, h);
        let by = o["by"].as_str().unwrap_or("").to_string();
        let map_ok = o["map"].as_str().and_then(|m| map_held_since(db, p, m, &by)).is_some_and(|since| since <= h);
        json!({"receipt": o["receipt"], "by": by, "map": o["map"], "height": h, "hash": hash, "time": time, "mapOk": map_ok})
    });
    let opened = open.is_some();
    let character = open.as_ref().filter(|_| cr["kind"] == "character").map(|o| character(&id, o["receipt"].as_str().unwrap_or(""), o["hash"].as_str().unwrap_or("")));
    let listing = rget(db, c, LISTING, &ck)
        .filter(|x| x["t"] == cand["t"] && x["v"] == cand["v"] && real && (!opened || cr["kind"] == "character"))
        .map(|x| json!({"listingId": x["id"], "price": x["price"], "fee": x["fee"], "seller": x["seller"], "height": x["h"], "pay": x["pay"], "psbt": x["psbt"]}));
    let fee = rget(db, c, FEE, &ck);
    let mint_row = rget(db, c, MINT, &ck);
    let mint = mint_row.as_ref().filter(|x| real && x["sold"].is_null() && x["t"] == cand["t"] && x["v"] == cand["v"]).map(|x| json!({"price": x["price"], "psbt": x["psbt"]}));
    let minted = mint_row.as_ref().is_some_and(|x| !x["sold"].is_null());
    Some(json!({
        "id": id, "n": cr["n"], "kind": cr["kind"], "tier": cr["tier"], "test": cr["test"], "real": real,
        "holder": cand["h"], "opened": opened, "open": open, "character": character, "listing": listing,
        "feeUnpaid": fee.is_some(), "feeOwed": fee.as_ref().map(|f| f["owed"].clone()).unwrap_or(json!(0)),
        "soldFor": fee.as_ref().map(|f| f["sold_for"].clone()).unwrap_or(json!(0)),
        "mint": mint, "minted": minted,
    }))
}

/// The crates with a mint offer that counts, each with whether it can still be minted (`spent`: whether a waiting
/// transaction spends a coin already, as the arcade's mempool has it): (crate, its offer, free).
fn mint_rows(db: &ChainDb, p: &ChainParams, spent: &dyn Fn(&arcade_chain::OutPoint) -> bool) -> Vec<(Value, Value, bool)> {
    let c = p.chain_no;
    rscan(db, c, MINT, &KeyBuf::new().u16(c).done())
        .into_iter()
        .filter_map(|(key, v)| {
            let row: Value = serde_json::from_slice(&v).ok()?;
            let info = crate_info(db, p, &iid_str(&key[2..]))?;
            if info["real"] != true {
                return None;
            }
            let op = mint_coin(&row)?;
            let free = row["sold"].is_null() && info["mint"].is_object() && !spent(&op);
            Some((info, row, free))
        })
        .collect()
}

fn mint_coin(row: &Value) -> Option<arcade_chain::OutPoint> {
    let t = <[u8; 32]>::try_from(hex::decode(row["t"].as_str()?).ok()?).ok()?;
    Some(arcade_chain::OutPoint { txid: Hash256(t), vout: row["v"].as_u64()? as u32 })
}

/// The mint, as the game shows it: {open, test, to, tiers: [{kind, tier, price, left, total}]}.
pub fn mint_state(db: &ChainDb, p: &ChainParams, spent: &dyn Fn(&arcade_chain::OutPoint) -> bool) -> Value {
    let Some(cf) = cfg(p) else { return json!({"open": false, "tiers": []}) };
    let mut tiers: std::collections::BTreeMap<(String, u64), (u64, u64, u64, u64)> = std::collections::BTreeMap::new();
    for (info, row, free) in mint_rows(db, p, spent) {
        let key = (info["kind"].as_str().unwrap_or("").to_string(), info["tier"].as_u64().unwrap_or(0));
        let price = row["price"].as_u64().unwrap_or(0);
        let e = tiers.entry(key).or_insert((u64::MAX, u64::MAX, 0, 0));
        e.0 = e.0.min(price);
        if free {
            e.1 = e.1.min(price);
            e.2 += 1;
        }
        e.3 += 1;
    }
    let list: Vec<Value> = tiers
        .into_iter()
        .map(|((kind, tier), (least, least_free, left, total))| json!({"kind": kind, "tier": tier, "price": if left > 0 { least_free } else { least }, "left": left, "total": total}))
        .collect();
    json!({"open": !list.is_empty(), "test": real_height(db, p.chain_no).is_none(), "to": cf.creator, "tiers": list})
}

/// A crate of `kind` and `tier` that can be minted now, picked at random (`seed`): {id, n, kind, tier, price, psbt, coin}.
pub fn mint_pick(db: &ChainDb, p: &ChainParams, kind: &str, tier: u64, seed: u64, spent: &dyn Fn(&arcade_chain::OutPoint) -> bool) -> Option<Value> {
    let free: Vec<(Value, Value)> = mint_rows(db, p, spent).into_iter().filter(|(i, _, f)| *f && i["kind"] == kind && i["tier"] == tier).map(|(i, r, _)| (i, r)).collect();
    if free.is_empty() {
        return None;
    }
    let (info, row) = &free[(seed % free.len() as u64) as usize];
    let op = mint_coin(row)?;
    Some(json!({"id": info["id"], "n": info["n"], "kind": info["kind"], "tier": info["tier"], "price": row["price"], "psbt": row["psbt"],
                "coin": format!("{}:{}", op.txid.to_hex(), op.vout)}))
}

/// The crates `address` holds now.
pub fn crates_of(db: &ChainDb, p: &ChainParams, address: &str) -> Vec<Value> {
    let c = p.chain_no;
    let pre = KeyBuf::new().u16(c).var(address.as_bytes()).done();
    rscan(db, c, HELD, &pre).iter().filter_map(|(key, _)| crate_info(db, p, &iid_str(&key[pre.len()..]))).collect()
}

/// The crates `address` opened (wherever they are now).
pub fn opened_by(db: &ChainDb, p: &ChainParams, address: &str) -> Vec<Value> {
    let c = p.chain_no;
    let pre = KeyBuf::new().u16(c).var(address.as_bytes()).done();
    rscan(db, c, OPENED, &pre).iter().filter_map(|(key, _)| crate_info(db, p, &iid_str(&key[pre.len()..]))).collect()
}

/// One page of live listings: {total, items}. q: kind, tier, opened (false: unopened only), character, seller,
/// sort ("low" default, "high", "new"), offset, n (1 to 100).
pub fn listings(db: &ChainDb, p: &ChainParams, q: &Value) -> Value {
    let c = p.chain_no;
    let mut all: Vec<Value> = rscan(db, c, LISTING, &KeyBuf::new().u16(c).done())
        .iter()
        .filter_map(|(key, _)| crate_info(db, p, &iid_str(&key[2..])))
        .filter(|x| x["listing"].is_object())
        .filter(|x| q["kind"].as_str().is_none_or(|k| x["kind"] == k))
        .filter(|x| q["tier"].as_u64().is_none_or(|t| x["tier"] == t))
        .filter(|x| q["opened"].as_bool().is_none_or(|o| x["opened"] == o))
        .filter(|x| q["character"].as_str().is_none_or(|ch| x["character"] == ch))
        .filter(|x| q["seller"].as_str().is_none_or(|s| x["listing"]["seller"] == s))
        .map(|mut x| {
            let l = x["listing"].clone();
            x["price"] = l["price"].clone();
            x["seller"] = l["seller"].clone();
            x["listingId"] = l["listingId"].clone();
            x["fee"] = l["fee"].clone();
            x
        })
        .collect();
    let price = |x: &Value| x["price"].as_u64().unwrap_or(0);
    let when = |x: &Value| x["listing"]["height"].as_u64().unwrap_or(0);
    match q["sort"].as_str().unwrap_or("low") {
        "high" => all.sort_by(|a, b| price(b).cmp(&price(a)).then(when(b).cmp(&when(a)))),
        "new" => all.sort_by(|a, b| when(b).cmp(&when(a)).then(price(a).cmp(&price(b)))),
        _ => all.sort_by(|a, b| price(a).cmp(&price(b)).then(when(b).cmp(&when(a)))),
    }
    let n = q["n"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
    let offset = q["offset"].as_u64().unwrap_or(0) as usize;
    let total = all.len();
    let items: Vec<Value> = all.into_iter().skip(offset).take(n).collect();
    json!({"total": total, "offset": offset, "n": n, "items": items})
}

/// Past sales of a crate, or by or to an address, newest first.
pub fn sales(db: &ChainDb, p: &ChainParams, crate_id: Option<&str>, address: Option<&str>) -> Vec<Value> {
    let c = p.chain_no;
    let mut out: Vec<Value> = Vec::new();
    if let Some(iid) = crate_id.and_then(parse_iid) {
        for (key, v) in rscan(db, c, SALE, &k(c, &iid)) {
            let _ = key;
            if let Ok(mut row) = serde_json::from_slice::<Value>(&v) {
                row["crate"] = json!(iid_str(&iid));
                out.push(row);
            }
        }
    } else if let Some(a) = address {
        let pre = KeyBuf::new().u16(c).var(a.as_bytes()).done();
        for (key, _) in rscan(db, c, SALE_BY, &pre) {
            let rest = &key[pre.len()..];
            let sk = [&k(c, &rest[..36])[..], &rest[36..]].concat();
            if let Some(mut row) = rget(db, c, SALE, &sk) {
                row["crate"] = json!(iid_str(&rest[..36]));
                out.push(row);
            }
        }
    }
    out.sort_by(|a, b| b["h"].as_u64().cmp(&a["h"].as_u64()));
    out
}

/// Each map's save that counts (or one map's): made by the map's holder, held by them still, made since the map last
/// moved to them; the highest rev, then the newest. Newest first: {total, items}.
pub fn saves(db: &ChainDb, p: &ChainParams, map: Option<u64>, offset: usize, n: usize) -> Value {
    let c = p.chain_no;
    let pre = match map {
        Some(m) => KeyBuf::new().u16(c).u64(m).done(),
        None => KeyBuf::new().u16(c).done(),
    };
    let mut by_map: std::collections::BTreeMap<u64, Vec<(u64, Value)>> = std::collections::BTreeMap::new();
    for (key, v) in rscan(db, c, SAVE, &pre) {
        let (m, number) = (u64::from_be_bytes(key[2..10].try_into().unwrap()), u64::from_be_bytes(key[10..18].try_into().unwrap()));
        if let Ok(row) = serde_json::from_slice::<Value>(&v) {
            by_map.entry(m).or_default().push((number, row));
        }
    }
    let mut found: Vec<Value> = Vec::new();
    for (m, rows) in by_map {
        let claim = format!("{m}.dogemap");
        let mut best: Option<(u64, u64, &Value)> = None;
        let mut since_of: std::collections::HashMap<String, Option<u32>> = std::collections::HashMap::new();
        for (number, row) in &rows {
            let maker = row["m"].as_str().unwrap_or("").to_string();
            let since = *since_of.entry(maker.clone()).or_insert_with(|| map_held_since(db, p, &claim, &maker));
            let Some(since) = since else { continue };
            if row["h"].as_u64().unwrap_or(0) < since as u64 {
                continue;
            }
            let id = row["i"].as_str().unwrap_or("");
            // Still there (a row a reorg left is not), and still held by its maker.
            let held = crate::ord::inscription(db, p, id).and_then(|v| v["owner"].as_str().map(String::from));
            if held.as_deref() != Some(maker.as_str()) {
                continue;
            }
            let rev = row["r"].as_u64().unwrap_or(0);
            if best.is_none_or(|(r, nn, _)| (rev, *number) > (r, nn)) {
                best = Some((rev, *number, row));
            }
        }
        if let Some((rev, number, row)) = best {
            found.push(json!({"map": claim, "n": m, "owner": row["m"], "save_id": row["i"], "rev": rev, "height": row["h"], "number": number}));
        }
    }
    found.sort_by(|a, b| b["number"].as_u64().cmp(&a["number"].as_u64()));
    let total = found.len();
    let items: Vec<Value> = found.into_iter().skip(offset).take(n.clamp(1, 500)).collect();
    json!({"total": total, "offset": offset, "complete": filled(db, c), "items": items})
}

// ---------------------------------------------------------------- the saves from before this index

/// Whether the saves and crates from before this arcade kept this index are all in (the background [`fill`] is done).
pub fn filled(db: &ChainDb, c: u16) -> bool {
    db.store(c).read(|r| r.get(STATE, &state_key(c, b"fill"))).ok().flatten().as_deref() == Some(&b"done"[..])
}

/// Adds up to `most` inscriptions' worth of the saves made before this index ran (from the chain's `saves_from`),
/// read from the ord index's rows; says whether it is done. Not undo-logged: [`saves`] checks each save is still
/// there.
pub fn fill(db: &ChainDb, p: &ChainParams, most: usize) -> Result<bool> {
    let c = p.chain_no;
    let Some(cf) = cfg(p) else { return Ok(true) };
    let store = db.wstore(c)?;
    let fk = state_key(c, b"fill");
    let at = store.read(|r| r.get(STATE, &fk))?;
    if at.as_deref() == Some(&b"done"[..]) {
        return Ok(true);
    }
    // The place: (next number, end number). The end: the numbers there were when the fill began.
    let (mut next, end) = match at.as_deref() {
        Some(v) if v.len() == 16 => (u64::from_be_bytes(v[..8].try_into().unwrap()), u64::from_be_bytes(v[8..].try_into().unwrap())),
        _ => {
            let end = crate::ord::count(db, c);
            (first_number_at(db, c, cf.saves_from.min(cf.crates_from), end), end)
        }
    };
    let mut rows: Vec<(Vec<u8>, Value)> = Vec::new();
    let mut crates: Vec<Old> = Vec::new();
    let stop = (next + most.max(1) as u64).min(end);
    while next < stop {
        if let Some(found) = save_of_number(db, p, &cf, next) {
            rows.push(found);
        }
        crates.extend(crate_of_number(db, p, &cf, next));
        next += 1;
    }
    let done = next >= end;
    store.write(|w| {
        for (key, v) in &rows {
            w.put(SAVE, key, v.to_string().as_bytes())?;
        }
        // Crates and lists from before: in number order, so a list finds the crates made before it. (Through the undo
        // log's view, kept nowhere: these blocks are long settled.)
        let l = Logged::new(w);
        for o in &crates {
            match o {
                Old::Cand(key, v) => {
                    if l.get(CAND, key)?.is_none() {
                        jput(&l, CAND, key, v)?;
                    }
                }
                Old::List { number, height, iid, v } => crates_born(&l, c, p, *number, *height, iid, v, &cf.creator)?,
            }
        }
        if done {
            w.put(STATE, &fk, b"done")
        } else {
            w.put(STATE, &fk, &[next.to_be_bytes(), end.to_be_bytes()].concat())
        }
    })?;
    Ok(done)
}

/// What the fill finds of the crates from before this index ran.
enum Old {
    /// Something first sent to the creator: where it is now.
    Cand(Vec<u8>, Value),
    /// A crate list from the creator.
    List { number: u64, height: u32, iid: Vec<u8>, v: Value },
}

/// Number `n`, when it was first sent to the creator from the chain's `crates_from` on: where it is now, and its list
/// when it is one.
fn crate_of_number(db: &ChainDb, p: &ChainParams, cf: &Cfg, n: u64) -> Vec<Old> {
    let c = p.chain_no;
    let mut out = Vec::new();
    let Some((id, row)) = row_of(db, c, n) else { return out };
    let Some(h) = row["h"].as_u64().map(|h| h as u32) else { return out };
    if h < cf.crates_from || first_holder(db, p, &row).as_deref() != Some(cf.creator.as_str()) {
        return out;
    }
    let Some(iid) = parse_iid(&id) else { return out };
    if let Some((op, off)) = crate::ord::location(db, p, &id) {
        if let Some(coin) = db.coin(p, &op).ok().flatten() {
            let holder = crate::address::address_of(&coin.script, p).unwrap_or_default();
            out.push(Old::Cand(k(c, &iid), json!({"h": holder, "t": hex::encode(op.txid.0), "v": op.vout, "o": off, "at": coin.height})));
        }
    }
    if row["proto"] == P && is_json(row["ct"].as_str().unwrap_or("")) && row["size"].as_u64().unwrap_or(u64::MAX) <= LISTS_MOST as u64 {
        if let Some(v) = crate::ord::content(db, p, &id).ok().and_then(|(_, b)| serde_json::from_slice::<Value>(&b).ok()) {
            if v["p"] == P && v["op"] == "crates" {
                out.push(Old::List { number: n, height: h, iid: iid.to_vec(), v });
            }
        }
    }
    out
}

/// The inscription row of number `n`.
fn row_of(db: &ChainDb, c: u16, n: u64) -> Option<(String, Value)> {
    let iid = db.store(c).read(|r| r.get(crate::ord::NUM, &KeyBuf::new().u16(c).u64(n).done())).ok().flatten()?;
    let row: Value = db.store(c).read(|r| r.get(crate::ord::INSC, &k(c, &iid))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())?;
    Some((iid_str(&iid), row))
}

/// The first inscription number at or after block `h` (numbers grow with blocks).
fn first_number_at(db: &ChainDb, c: u16, h: u32, end: u64) -> u64 {
    let (mut lo, mut hi) = (0u64, end);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mh = row_of(db, c, mid).and_then(|(_, r)| r["h"].as_u64());
        match mh {
            Some(x) if x < h as u64 => lo = mid + 1,
            // (A number whose row isn't kept here: look later.)
            None => lo = mid + 1,
            _ => hi = mid,
        }
    }
    lo
}

/// Number `n`'s save row, when it is a Dogecraft save.
fn save_of_number(db: &ChainDb, p: &ChainParams, cf: &Cfg, n: u64) -> Option<(Vec<u8>, Value)> {
    let c = p.chain_no;
    let (id, row) = row_of(db, c, n)?;
    let h = row["h"].as_u64()? as u32;
    if h < cf.saves_from || row["proto"] != P || !is_json(row["ct"].as_str().unwrap_or("")) || row["size"].as_u64().unwrap_or(u64::MAX) > SAVE_MOST as u64 {
        return None;
    }
    let (_, body) = crate::ord::content(db, p, &id).ok()?;
    let v: Value = serde_json::from_slice(&body).ok()?;
    if v["p"] != P || v["op"] != "save" {
        return None;
    }
    let m = v["map"].as_str().and_then(map_n)?;
    let rev = num(&v["rev"]).unwrap_or(0);
    let maker = first_holder(db, p, &row)?;
    Some((KeyBuf::new().u16(c).u64(m).u64(n).done(), json!({"i": id, "r": rev, "m": maker, "h": h})))
}

/// The address an inscription was first sent to: its completing transaction's first output that holds anything.
fn first_holder(db: &ChainDb, p: &ChainParams, row: &Value) -> Option<String> {
    let last = row["txs"].as_array()?.last()?.as_str()?;
    let txid = Hash256::from_hex(last).ok()?;
    let (raw, _) = db.tx_raw(p, &txid).ok()??;
    let tx = Tx::parse_with(&raw, &p.format).ok()?;
    let out = tx.outputs.iter().find(|o| o.value > 0)?;
    crate::address::address_of(&out.script_pubkey, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fees_and_maps() {
        assert_eq!(least_fee(2_500_000_000), 25_000_000);
        assert_eq!(least_fee(10_000_000), LEAST_FEE);
        assert_eq!(least_fee(150_000_001), 1_500_001);
        assert_eq!(map_n("6505258.dogemap"), Some(6_505_258));
        assert_eq!(map_n("0.dogemap"), Some(0));
        assert_eq!(map_n("065.dogemap"), None);
        assert_eq!(map_n("5.pepemap"), None);
    }

    #[test]
    fn pushes_read_as_the_wallet_writes_them() {
        let mut s = vec![71u8];
        s.extend_from_slice(&[7; 71]);
        s.push(33);
        s.extend_from_slice(&[2; 33]);
        assert_eq!(pushes(&s).unwrap(), vec![vec![7; 71], vec![2; 33]]);
        assert!(pushes(&[0x51]).is_none());
        assert!(pushes(&[5, 1]).is_none());
    }

    /// The same draw as the game's CrateTables.character: these were drawn by the game's own code (Sha256.js).
    #[test]
    fn the_character_roll_is_the_games() {
        let h = |n: u64| format!("{n:064x}");
        let game = [(0u64, "billy"), (1, "dead"), (2, "punk"), (3, "billy"), (7, "briggimus"), (42, "punk"), (99, "punk"), (1234, "punk")];
        for (i, want) in game {
            assert_eq!(character(&format!("{}i0", h(i)), &format!("{}i0", h(i + 1000)), &h(i * 7 + 3)), want, "draw {i}");
        }
        let mut seen = std::collections::HashSet::new();
        for i in 0..400 {
            seen.insert(character(&format!("{}i0", h(i)), &format!("{}i0", h(i + 1000)), &h(i * 7)));
        }
        assert_eq!(seen.len(), 6, "every character comes up");
    }
}
