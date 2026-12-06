//! .arcade names on the ARCADE chain (ARCADE testnet only while it is tried: docs/ARCADENAMES.md).
//!
//! The ARCADE chain has no ord envelopes, so an inscription there is an **item** a transaction carries in an output:
//!
//! - **inline**: `OP_RETURN <"ains" ‖ 1 (version) ‖ type length (1) ‖ content type ‖ body>`, the body at most
//!   [`BODY_MAX`] bytes. Every arcade has every transaction, so every arcade reads the same items: names and site
//!   records are inline.
//! - **blob**: a blob record (arcade-arc `blob.rs`, `OP_RETURN "ablb" ‖ root ‖ length ‖ class ‖ encoding ‖ type`), the
//!   bytes in the block's blob section: pages and pictures, up to 4 MB each. The index keeps the record's script; its
//!   bytes are read from the blob store when asked.
//!
//! An item's id is `<txid>i<n>`, n counting the transaction's item outputs (both kinds) in output order, as ord ids
//! look on the coin chains, so a site record's `{"id"}` pages, /content and recursion read the same everywhere.
//!
//! **Held like an ord inscription.** A transaction's items sit on its first output that isn't an OP_RETURN (its
//! "item coin"); blob items are held by nobody (pages and pictures need no holder). Whoever can spend that coin holds
//! the inline items; a transaction that spends it carries them on to its own first
//! such output (all of an input's items, inputs in order). A transaction with no such output leaves them held by
//! nobody. So a name is sent by sending its coin, and the wallet never spends an item coin otherwise.
//!
//! **Names** are the coin chains' dns claims (names.rs `name_claim`): `{"p":"dns","op":"reg","name":"x.arcade"}` or the
//! text `x.arcade`, read by the strict ("spec") rule, ending in `.arcade`. The first claim of a name in chain order
//! wins, for good. **Sites** are the coin chains' `{"p":"mesh"}` records (sites.rs `parse`), inline, of a .arcade name:
//! the newest record that sits at the address holding the name's winning claim is its site.
use crate::{names, sites};
use arcade_chain::params::ChainParams;
use arcade_chaindb::{BlockCtx, ChainDb, Indexer};
use arcade_store::{KeyBuf, Result, TableDef};
use serde_json::{json, Value};

/// item id key → {ct, k: "in"|"blob", b?: body hex, s?: blob record script hex, h, n}
pub const ITEM: &str = "sites.an1.item";
/// item id key → {o: "txid:vout"|null, a: address|null}: where it sits now.
pub const AT: &str = "sites.an1.at";
/// coin key (txid ‖ vout) → [item ids]: the items riding on a coin.
pub const COIN: &str = "sites.an1.coin";
/// name → winning claim id.
pub const NAME: &str = "sites.an1.name";
/// name ‖ 0 ‖ height ‖ position ‖ n → record id: a name's records in chain order.
pub const SITE: &str = "sites.an1.site";
/// "count" → items so far (an item's number).
pub const COUNT: &str = "sites.an1.count";
pub const TABLES: &[&str] = &[ITEM, AT, COIN, NAME, SITE, COUNT];

pub const MARKER: &[u8; 4] = b"ains";
pub const VERSION: u8 = 1;
/// Most body bytes of an inline item (the ARCADE chain's record size, wallet ARCADE_CLASS_C_MAX less the head).
pub const BODY_MAX: usize = 1_000;
/// The namespace.
pub const ENDING: &str = ".arcade";
const BLOB_MARKER: &[u8; 4] = b"ablb";
const OP_RETURN: u8 = 0x6a;

/// The chains it runs on: ARCADE testnet only while it is tried (never mainnet).
pub fn runs_on(p: &ChainParams) -> bool {
    p.key == "arctest"
}

/// The data of an `OP_RETURN <one push>` script.
fn pushed(script: &[u8]) -> Option<&[u8]> {
    let (&op, rest) = script.split_first()?;
    if op != OP_RETURN {
        return None;
    }
    let (&n, rest) = rest.split_first()?;
    let (len, rest) = match n {
        1..=75 => (n as usize, rest),
        0x4c => (*rest.first()? as usize, &rest[1..]),
        0x4d if rest.len() >= 2 => (u16::from_le_bytes([rest[0], rest[1]]) as usize, &rest[2..]),
        0x4e if rest.len() >= 4 => (u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize, &rest[4..]),
        _ => return None,
    };
    (rest.len() == len).then_some(rest)
}

/// An inline item's (content type, body).
pub fn inline(script: &[u8]) -> Option<(String, Vec<u8>)> {
    let d = pushed(script)?;
    if d.len() < 6 || &d[..4] != MARKER || d[4] != VERSION {
        return None;
    }
    let tl = d[5] as usize;
    let ct = std::str::from_utf8(d.get(6..6 + tl)?).ok()?;
    let body = &d[6 + tl..];
    (!ct.is_empty() && body.len() <= BODY_MAX).then(|| (ct.to_string(), body.to_vec()))
}

/// The push of an inline item (what goes after OP_RETURN).
pub fn payload(ct: &str, body: &[u8]) -> Option<Vec<u8>> {
    if ct.is_empty() || ct.len() > 255 || body.len() > BODY_MAX {
        return None;
    }
    let mut d = MARKER.to_vec();
    d.push(VERSION);
    d.push(ct.len() as u8);
    d.extend_from_slice(ct.as_bytes());
    d.extend_from_slice(body);
    Some(d)
}

/// A blob record's content type (the record itself is read with arcade-arc's `blob::Record::parse`).
fn blob_type(script: &[u8]) -> Option<String> {
    let d = pushed(script)?;
    if d.len() < 4 + 32 + 8 + 2 || &d[..4] != BLOB_MARKER {
        return None;
    }
    Some(String::from_utf8_lossy(&d[4 + 32 + 8 + 2..]).into_owned())
}

/// A .arcade name a claim's (content type, body) makes, if any.
pub fn claim_name(ct: &str, body: &[u8]) -> Option<String> {
    let (kind, raw) = names::name_claim(ct, body)?;
    let name = names::normalise("spec", kind, &raw)?;
    name.ends_with(ENDING).then_some(name)
}

fn id_key(c: u16, txid: &[u8; 32], n: u32) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(txid).u32(n).done()
}

fn coin_key(c: u16, txid: &[u8; 32], vout: u32) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(txid).u32(vout).done()
}

fn name_key(c: u16, name: &str) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(name.as_bytes()).done()
}

fn site_prefix(c: u16, name: &str) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(name.as_bytes()).u8(0).done()
}

/// `<txid>i<n>` → (txid bytes in key order, n).
fn parse_id(id: &str) -> Option<([u8; 32], u32)> {
    let (t, n) = id.split_once('i')?;
    let mut b: [u8; 32] = hex::decode(t).ok()?.try_into().ok()?;
    b.reverse();
    Some((b, n.parse().ok()?))
}

fn id_text(txid: &[u8; 32], n: u32) -> String {
    let mut b = *txid;
    b.reverse();
    format!("{}i{n}", hex::encode(b))
}

pub struct ArcNamesIndexer;

impl Indexer for ArcNamesIndexer {
    fn name(&self) -> &'static str {
        "arcnames.v1"
    }
    fn tables(&self) -> Vec<TableDef> {
        TABLES.iter().map(|t| TableDef::plain(t)).collect()
    }
    fn start_height(&self, p: &ChainParams) -> u32 {
        if runs_on(p) { 0 } else { u32::MAX }
    }
    fn connect(&self, ctx: &BlockCtx) -> Result<()> {
        let p = ctx.params;
        if !runs_on(p) {
            return Ok(());
        }
        let (c, l, h) = (p.chain_no, ctx.l, ctx.height);
        let mut count: u64 = l.get(COUNT, b"count")?.and_then(|v| std::str::from_utf8(&v).ok()?.parse().ok()).unwrap_or(0);
        for (pos, tx) in ctx.block.txs.iter().enumerate() {
            let txid: [u8; 32] = tx.txid.0;
            // Items on the coins it spends.
            let mut riding: Vec<String> = Vec::new();
            if pos > 0 {
                for i in &tx.inputs {
                    let k = coin_key(c, &i.prevout.txid.0, i.prevout.vout);
                    if let Some(v) = l.get(COIN, &k)? {
                        riding.extend(serde_json::from_slice::<Vec<String>>(&v).unwrap_or_default());
                        l.del(COIN, &k)?;
                    }
                }
            }
            // Its own items.
            let mut made: Vec<(String, Option<(String, Vec<u8>)>)> = Vec::new();
            let mut n = 0u32;
            for o in &tx.outputs {
                let row = if let Some((ct, body)) = inline(&o.script_pubkey) {
                    Some((json!({"ct": ct, "k": "in", "b": hex::encode(&body), "h": h, "p": pos}), Some((ct, body))))
                } else {
                    blob_type(&o.script_pubkey).map(|ct| (json!({"ct": ct, "k": "blob", "s": hex::encode(&o.script_pubkey), "h": h, "p": pos}), None))
                };
                let Some((mut row, inl)) = row else { continue };
                row["n"] = json!(count);
                count += 1;
                l.put(ITEM, &id_key(c, &txid, n), row.to_string().as_bytes())?;
                made.push((id_text(&txid, n), inl));
                n += 1;
            }
            // Where they all sit now: the first output that isn't an OP_RETURN.
            let dest = tx.outputs.iter().enumerate().find(|(_, o)| o.script_pubkey.first() != Some(&OP_RETURN));
            let (at, addr) = match dest {
                Some((vout, o)) => (Some(format!("{}:{vout}", tx.txid.to_hex())), crate::address::address_of(&o.script_pubkey, p)),
                None => (None, None),
            };
            // Only inline items are held (a blob item, a page or picture, needs no holder, and its transaction's change
            // stays free to spend).
            let all: Vec<String> = riding.iter().cloned().chain(made.iter().filter(|(_, inl)| inl.is_some()).map(|(id, _)| id.clone())).collect();
            if all.is_empty() {
                continue;
            }
            for id in &all {
                if let Some((t, n)) = parse_id(id) {
                    l.put(AT, &id_key(c, &t, n), json!({"o": at, "a": addr}).to_string().as_bytes())?;
                }
            }
            if let Some((vout, _)) = dest {
                l.put(COIN, &coin_key(c, &txid, vout as u32), serde_json::to_vec(&all).unwrap_or_default().as_slice())?;
            }
            // Names claimed first, and site records.
            for (i, (id, inl)) in made.iter().enumerate() {
                let Some((ct, body)) = inl else { continue };
                if let Some(name) = claim_name(ct, body) {
                    if l.get(NAME, &name_key(c, &name))?.is_none() {
                        l.put(NAME, &name_key(c, &name), id.as_bytes())?;
                    }
                } else if let Some(rec) = sites::parse(body).filter(|r| r.name.ends_with(ENDING)) {
                    let k = KeyBuf::new().bytes(&site_prefix(c, &rec.name)).u32(h).u32(pos as u32).u32(i as u32).done();
                    l.put(SITE, &k, id.as_bytes())?;
                }
            }
        }
        l.put(COUNT, b"count", count.to_string().as_bytes())?;
        Ok(())
    }
}

/// Whether `tx` puts inline items on its first coin: it makes one, or spends a coin `spends_item` says carries some.
pub fn carries(tx: &arcade_chain::Tx, spends_item: impl Fn(&arcade_chain::OutPoint) -> bool) -> bool {
    tx.outputs.iter().any(|o| inline(&o.script_pubkey).is_some()) || tx.inputs.iter().any(|i| spends_item(&i.prevout))
}

// ---------------- reading ----------------

fn get(db: &ChainDb, c: u16, table: &str, key: &[u8]) -> Option<Vec<u8>> {
    db.store(c).read(|r| r.get(table, key)).ok().flatten()
}

/// An item: {id, ct, k, b?, s?, h, n, at, owner}.
pub fn item(db: &ChainDb, c: u16, id: &str) -> Option<Value> {
    let (t, n) = parse_id(id)?;
    let mut v: Value = serde_json::from_slice(&get(db, c, ITEM, &id_key(c, &t, n))?).ok()?;
    let at: Value = get(db, c, AT, &id_key(c, &t, n)).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(json!({}));
    v["id"] = json!(id);
    v["at"] = at["o"].clone();
    v["owner"] = at["a"].clone();
    Some(v)
}

/// An inline item's (content type, body); a blob item's (content type, its record script) is in `item`'s "s".
pub fn inline_content(db: &ChainDb, c: u16, id: &str) -> Option<(String, Vec<u8>)> {
    let v = item(db, c, id)?;
    (v["k"] == "in").then(|| (v["ct"].as_str().unwrap_or("").to_string(), hex::decode(v["b"].as_str().unwrap_or("")).unwrap_or_default()))
}

/// The items riding on a coin (the wallet leaves such a coin alone).
pub fn on_coin(db: &ChainDb, c: u16, txid_hex: &str, vout: u32) -> Vec<String> {
    let Some(t) = hex::decode(txid_hex).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()).map(|mut b| {
        b.reverse();
        b
    }) else {
        return Vec::new();
    };
    get(db, c, COIN, &coin_key(c, &t, vout)).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

/// A name's winning claim id.
pub fn claim_of(db: &ChainDb, c: u16, name: &str) -> Option<String> {
    get(db, c, NAME, &name_key(c, name)).and_then(|v| String::from_utf8(v).ok())
}

fn record(db: &ChainDb, c: u16, id: &str, name: &str, holder: &str) -> Option<Value> {
    let v = item(db, c, id)?;
    if v["owner"].as_str() != Some(holder) {
        return None;
    }
    let (_, body) = inline_content(db, c, id)?;
    let rec = sites::parse(&body).filter(|r| r.name == name)?;
    use sha2::Digest;
    Some(json!({"id": id, "number": v["n"], "height": v["h"], "name": rec.name, "pages": rec.pages_json(), "chains": rec.chains,
                "size": body.len(), "sha256": hex::encode(sha2::Sha256::digest(&body))}))
}

/// A name's site, as sites.rs `site` answers it on a coin chain: {name, claim, holder, page}.
pub fn site(db: &ChainDb, p: &ChainParams, name: &str) -> Value {
    let c = p.chain_no;
    let made = sites::site_name(name).filter(|n| n.ends_with(ENDING));
    let mut out = json!({"name": made, "claim": null, "holder": null, "page": null});
    let Some(made) = made else { return out };
    let Some(claim) = claim_of(db, c, &made) else { return out };
    let who = item(db, c, &claim).and_then(|v| v["owner"].as_str().map(String::from));
    out["claim"] = json!(claim);
    out["holder"] = json!(who);
    if let Some(who) = who {
        let recs = db.store(c).read(|r| r.scan_prefix(SITE, &site_prefix(c, &made))).unwrap_or_default();
        if let Some(page) = recs.iter().rev().find_map(|(_, id)| record(db, c, std::str::from_utf8(id).ok()?, &made, &who)) {
            out["page"] = page;
        }
    }
    out
}

/// Every .arcade name with a site that counts, newest record first: [{name, page, number, height, title}].
pub fn directory(db: &ChainDb, p: &ChainParams) -> Vec<Value> {
    let c = p.chain_no;
    let pre = KeyBuf::new().u16(c).done();
    let rows = db.store(c).read(|r| r.scan_prefix(SITE, &pre)).unwrap_or_default();
    let mut names: Vec<String> = rows.iter().filter_map(|(k, _)| {
        let rest = k.get(2..)?;
        let end = rest.iter().position(|&b| b == 0)?;
        String::from_utf8(rest[..end].to_vec()).ok()
    }).collect();
    names.dedup();
    let mut out: Vec<Value> = names.iter().filter_map(|n| {
        let s = site(db, p, n);
        let page = s["page"].as_object()?;
        let rec = sites::parse(&inline_content(db, c, page["id"].as_str()?)?.1)?;
        Some(json!({"name": n, "page": page["id"], "number": page["number"], "height": page["height"], "title": sites::title_of(rec.page("/"))}))
    }).collect();
    out.sort_by_key(|v| std::cmp::Reverse(v["height"].as_u64().unwrap_or(0)));
    out
}

/// The .arcade names (winning claims) held by `address`.
pub fn names_of(db: &ChainDb, c: u16, address: &str) -> Vec<String> {
    let pre = KeyBuf::new().u16(c).done();
    let rows = db.store(c).read(|r| r.scan_prefix(NAME, &pre)).unwrap_or_default();
    rows.into_iter().filter_map(|(k, id)| {
        let name = String::from_utf8(k.get(2..)?.to_vec()).ok()?;
        let id = String::from_utf8(id).ok()?;
        (item(db, c, &id)?["owner"].as_str() == Some(address)).then_some(name)
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_items_round_trip() {
        let d = payload("application/json", br#"{"p":"dns","op":"reg","name":"arcade.arcade"}"#).unwrap();
        let mut s = vec![OP_RETURN, 0x4c, d.len() as u8];
        s.extend_from_slice(&d);
        let (ct, body) = inline(&s).unwrap();
        assert_eq!(ct, "application/json");
        assert_eq!(claim_name(&ct, &body).as_deref(), Some("arcade.arcade"));
        assert_eq!(claim_name("text/plain", b"frog.arcade"), Some("frog.arcade".into()));
        assert_eq!(claim_name("text/plain", b"frog.doge"), None);
        assert_eq!(claim_name("text/plain", b"a.b.arcade"), None);
        assert!(payload("text/plain", &[b'x'; BODY_MAX + 1]).is_none());
        assert!(inline(&[OP_RETURN, 4, b'a', b'i', b'n', b's']).is_none());
    }

    #[test]
    fn ids_read_back() {
        let mut t = [0u8; 32];
        t[0] = 0xab;
        let id = id_text(&t, 3);
        assert!(sites::is_inscription_id(&id));
        assert_eq!(parse_id(&id), Some((t, 3)));
    }
}
