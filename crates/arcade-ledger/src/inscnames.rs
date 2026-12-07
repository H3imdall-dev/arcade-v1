//! .arcade names, sites, deploys, launches and mints over Arcade inscriptions (INSC), ARCADE chains only
//! (~/app-protocol/INSC-NAMES-DEPLOY.md; the user's rule of 2026-12-07: one kind of inscription per chain, and names,
//! sites, collections and launches are index protocols that read it).
//!
//! It reads each block's own ledger digest rows (`engine::ROWS`, written by the ledger in the same commit and kept per
//! height), never the ledger's state, so a walk behind the tip reads exactly what a live block did:
//!
//! - `inscription|itx|number|creator|pos|ctype|total|sha|chunks`: an inscription is born. A one-piece text/plain or
//!   JSON one is read from the transaction that completed it (position `pos` in the block).
//! - `inscription_move|txid|insc|from|to|pos|how`: an inscription changes owner.
//!
//! An inscription's id here is its txid (64 hex); "<txid>i0" is taken as the same id, so JSON written the ord way
//! names it too.
//!
//! | Body | Rule |
//! | --- | --- |
//! | `x.arcade`, or `{"p":"dns","op":"reg","name":"x.arcade"}` | a claim: the first in chain order wins for good; the holder is that inscription's owner |
//! | `{"p":"mesh", ...}` | a v1 site record: counts when its creator held the name then |
//! | `{"p":"deploy","v":2,"name",...}` | counts when its creator held the name then, or was its deploy key then; the newest that counts is the site |
//! | `{"p":"deploy-key","name","key","op":"add"/"remove"}` | made by the holder: lets `key` deploy for the name (dropped when the name changes hands) |
//! | `{"p":"launch",...}` / `{"p":"mint","l"}` | as `launchpad`: the maker is the creator, who must have made the manifest; a mint pays the price in its own transaction |

use crate::arcnames;
use crate::extract::{class_b_marker, detect_class, extract, Prevout};
use crate::launchpad;
use crate::payload::{decode, Msg};
use arcade_chain::params::ChainParams;
use arcade_chaindb::undo::Logged;
use arcade_chaindb::{BlockCtx, ChainDb, Indexer};
use arcade_store::{KeyBuf, Result, TableDef};
use serde_json::{json, Value};

pub const CLAIM: &str = "sites.in1.claim"; // C|name -> claim id
pub const OWN: &str = "sites.in1.own"; // C|id -> owner (claims and mints)
pub const BORN: &str = "sites.in1.born"; // C|id -> {creator, ct, h, n} (every inscription: who made what)
pub const SITE: &str = "sites.in1.site"; // C|name|h|pos -> {id, kind: "record"|"deploy"}
pub const KEY: &str = "sites.in1.key"; // C|name|address -> the holder who added it (removed: no row)
pub const LAUNCH: &str = "sites.in1.launch"; // C|'l'|id -> terms JSON + minted; C|'m'|manifest -> launch id
pub const MINT: &str = "sites.in1.mint"; // C|'i'|id -> {l, n}; C|'n'|launch|n -> id; C|'a'|launch|addr -> count; C|'p'|launch|j -> item
const TABLES: [&str; 7] = [CLAIM, OWN, BORN, SITE, KEY, LAUNCH, MINT];
/// The most one piece of an INSC inscription holds (engine: capacity 7,646 − 18).
pub const ONE_PIECE: u64 = 7_628;

/// The ARCADE chains (testnet while tried).
pub fn runs_on(p: &ChainParams) -> bool {
    p.key == "arctest"
}

/// An id as kept here: the txid, lowercase ("<txid>i0" and "<txid>" are the same inscription).
pub fn norm(id: &str) -> String {
    let id = id.trim().to_lowercase();
    match id.strip_suffix("i0") {
        Some(t) if t.len() == 64 => t.to_string(),
        _ => id,
    }
}

fn k(c: u16) -> KeyBuf {
    KeyBuf::new().u16(c)
}

/// The one-piece body (content type, bytes) of the INSC inscription the transaction at `pos` completed.
fn body_in(p: &ChainParams, ctx: &BlockCtx, pos: usize) -> Option<(String, Vec<u8>)> {
    let tx = ctx.block.txs.get(pos)?;
    let marker = class_b_marker(p);
    detect_class(tx, &marker, p)?;
    let prev: Vec<Prevout> = ctx.prevouts.get(pos)?.iter().map(|x| Prevout { value: x.value, script: x.script.clone() }).collect();
    let atx = extract(tx, &prev, p)?.ok()?;
    let Msg::AnyData(data) = decode(&atx.payload).ok()?.msg else { return None };
    // "INSC" 1 1 | id8 | countdown u16 | clen u16 | body: one piece is countdown 0 holding the whole manifest stream.
    if data.len() < 18 || &data[..4] != b"INSC" || data[5] != 1 || u16::from_be_bytes([data[14], data[15]]) != 0 {
        return None;
    }
    let clen = u16::from_be_bytes([data[16], data[17]]) as usize;
    let m = crate::engine::manifest(data.get(18..18 + clen)?).ok()?;
    Some((m.ctype, m.content))
}

fn get_json(l: &Logged, t: &str, key: &[u8]) -> Result<Option<Value>> {
    Ok(l.get(t, key)?.and_then(|b| serde_json::from_slice(&b).ok()))
}

fn owner_of(l: &Logged, c: u16, id: &str) -> Result<Option<String>> {
    Ok(l.get(OWN, &k(c).bytes(id.as_bytes()).done())?.and_then(|b| String::from_utf8(b).ok()))
}

fn holder_of(l: &Logged, c: u16, name: &str) -> Result<Option<String>> {
    match l.get(CLAIM, &k(c).bytes(name.as_bytes()).done())?.and_then(|b| String::from_utf8(b).ok()) {
        Some(cid) => owner_of(l, c, &cid),
        None => Ok(None),
    }
}

pub struct InscNamesIndexer;

impl Indexer for InscNamesIndexer {
    fn name(&self) -> &'static str {
        "inscnames.v1"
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
        let Some(rows) = l.get(crate::engine::ROWS, &k(c).u32(h).done())? else { return Ok(()) };
        let text = String::from_utf8_lossy(&rows).into_owned();
        // In the order the ledger made them (the block's transaction order).
        for line in text.lines() {
            let f: Vec<&str> = line.split('|').collect();
            match f.first().copied() {
                Some("inscription") if f.len() >= 9 => {
                    let (id, number, creator, pos, ct, total) = (f[1].to_lowercase(), f[2], f[3], f[4].parse::<usize>().unwrap_or(usize::MAX), f[5], f[6].parse::<u64>().unwrap_or(u64::MAX));
                    l.put(BORN, &k(c).bytes(id.as_bytes()).done(), json!({"creator": creator, "ct": ct, "h": h, "n": number.parse::<u64>().ok()}).to_string().as_bytes())?;
                    let base = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
                    if total > ONE_PIECE || !(base == "text/plain" || base == "application/json") {
                        continue;
                    }
                    let Some((ct, body)) = body_in(p, ctx, pos) else { continue };
                    born(l, c, h, pos, &id, creator, &ct, &body, ctx, p)?;
                }
                Some("inscription_move") if f.len() >= 5 => {
                    let (id, to) = (f[2].to_lowercase(), f[4]);
                    let key = k(c).bytes(id.as_bytes()).done();
                    if l.get(OWN, &key)?.is_some() {
                        l.put(OWN, &key, to.as_bytes())?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn born(l: &Logged, c: u16, h: u32, pos: usize, id: &str, creator: &str, ct: &str, body: &[u8], ctx: &BlockCtx, p: &ChainParams) -> Result<()> {
    // A claim.
    if let Some(name) = arcnames::claim_name(ct, body) {
        let key = k(c).bytes(name.as_bytes()).done();
        if l.get(CLAIM, &key)?.is_none() {
            l.put(CLAIM, &key, id.as_bytes())?;
            l.put(OWN, &k(c).bytes(id.as_bytes()).done(), creator.as_bytes())?;
        }
        return Ok(());
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else { return Ok(()) };
    let name = || v["name"].as_str().map(|n| n.trim().to_ascii_lowercase()).filter(|n| n.ends_with(arcnames::ENDING));
    let holds = |name: &str| -> Result<bool> { Ok(holder_of(l, c, name)?.as_deref() == Some(creator)) };
    let site_row = |name: &str, kind: &str| -> Result<()> {
        l.put(SITE, &k(c).bytes(name.as_bytes()).u8(0).u32(h).u32(pos as u32).done(), json!({"id": id, "kind": kind}).to_string().as_bytes())
    };
    match v["p"].as_str() {
        Some("mesh") => {
            if let Some(n) = name().filter(|n| holds(n).unwrap_or(false)) {
                site_row(&n, "record")?;
            }
        }
        Some("deploy") if v["v"] == 2 => {
            let Some(n) = name() else { return Ok(()) };
            // A deploy key counts only while the holder who added it still holds the name.
            let added_by = l.get(KEY, &k(c).bytes(n.as_bytes()).u8(0).bytes(creator.as_bytes()).done())?;
            let keyed = added_by.is_some() && added_by == holder_of(l, c, &n)?.map(String::into_bytes);
            if holds(&n)? || keyed {
                site_row(&n, "deploy")?;
            }
        }
        Some("deploy-key") => {
            let (Some(n), Some(key)) = (name(), v["key"].as_str()) else { return Ok(()) };
            if !holds(&n)? {
                return Ok(());
            }
            let kk = k(c).bytes(n.as_bytes()).u8(0).bytes(key.trim().as_bytes()).done();
            match v["op"].as_str() {
                Some("remove") => l.del(KEY, &kk)?,
                _ => l.put(KEY, &kk, creator.as_bytes())?,
            }
        }
        Some("launch") => launch(l, c, h, id, &v, creator)?,
        Some("mint") => {
            if let Some(lid) = launchpad::mint_of_body(&v) {
                let tx = &ctx.block.txs[pos];
                let outputs: Vec<(usize, Option<String>, u64)> =
                    tx.outputs.iter().enumerate().map(|(n, o)| (n, crate::address::wallet_address_of(&o.script_pubkey, p), o.value)).collect();
                mint(l, c, h, id, &norm(&lid), creator, &outputs, &launchpad::seed(&ctx.block.id.0, &tx.txid.0))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A launch counts when its creator made the manifest it names, its terms read, and it is the manifest's first.
fn launch(l: &Logged, c: u16, h: u32, id: &str, v: &Value, creator: &str) -> Result<()> {
    let Some(t) = launchpad::terms(v) else { return Ok(()) };
    let man = norm(&t.manifest);
    let made_by = get_json(l, BORN, &k(c).bytes(man.as_bytes()).done())?.and_then(|b| b["creator"].as_str().map(String::from));
    let mk = k(c).u8(b'm').bytes(man.as_bytes()).done();
    if made_by.as_deref() != Some(creator) || l.get(LAUNCH, &mk)?.is_some() || t.slots.is_some() {
        return Ok(());
    }
    l.put(LAUNCH, &k(c).u8(b'l').bytes(id.as_bytes()).done(), launchpad::row(&t, creator, h).to_string().as_bytes())?;
    l.put(LAUNCH, &mk, id.as_bytes())
}

/// A mint counts when it passes `launchpad::check` (the price paid to the payee in its own transaction; no slots on
/// Arcade inscriptions yet); it takes the item the block picks.
#[allow(clippy::too_many_arguments)]
fn mint(l: &Logged, c: u16, h: u32, id: &str, lid: &str, creator: &str, outputs: &[(usize, Option<String>, u64)], seed: &[u8; 32]) -> Result<()> {
    let lk = k(c).u8(b'l').bytes(lid.as_bytes()).done();
    let Some(mut t) = get_json(l, LAUNCH, &lk)? else { return Ok(()) };
    let pay = t["pay"].as_str().unwrap_or("").to_string();
    // What the transaction pays the payee (any address kind). A minter who is the payee pays themselves.
    let paid: u64 = launchpad::paid(outputs.iter().cloned(), None, &pay);
    let ak = k(c).u8(b'a').bytes(lid.as_bytes()).u8(0).bytes(creator.as_bytes()).done();
    let mine: u64 = l.get(MINT, &ak)?.and_then(|b| std::str::from_utf8(&b).ok()?.parse().ok()).unwrap_or(0);
    if launchpad::check(&t, h, mine, paid, false).is_err() {
        return Ok(());
    }
    let (minted, supply) = (t["minted"].as_u64().unwrap_or(0), t["supply"].as_u64().unwrap_or(0));
    let pk = |j: u64| k(c).u8(b'p').bytes(lid.as_bytes()).u8(0).u32(j as u32).done();
    let read = |j: u64| -> Result<Option<u64>> { Ok(l.get(MINT, &pk(j))?.and_then(|b| Some(u32::from_be_bytes(b.as_slice().try_into().ok()?) as u64))) };
    let n = launchpad::take(seed, minted, supply, read, |j, item| l.put(MINT, &pk(j), &(item as u32).to_be_bytes()))?;
    l.put(MINT, &k(c).u8(b'n').bytes(lid.as_bytes()).u8(0).u32(n as u32).done(), id.as_bytes())?;
    l.put(MINT, &k(c).u8(b'i').bytes(id.as_bytes()).done(), json!({"l": lid, "n": n}).to_string().as_bytes())?;
    l.put(MINT, &ak, (mine + 1).to_string().as_bytes())?;
    l.put(OWN, &k(c).bytes(id.as_bytes()).done(), creator.as_bytes())?;
    t["minted"] = json!(minted + 1);
    l.put(LAUNCH, &lk, t.to_string().as_bytes())
}

// ---------------- reading ----------------

fn rget(db: &ChainDb, c: u16, t: &str, key: &[u8]) -> Option<Vec<u8>> {
    db.store(c).read(|r| r.get(t, key)).ok().flatten()
}

/// A name's claim id and holder (the claim's owner now).
pub fn claim(db: &ChainDb, c: u16, name: &str) -> Option<(String, Option<String>)> {
    let id = String::from_utf8(rget(db, c, CLAIM, &k(c).bytes(name.to_ascii_lowercase().as_bytes()).done())?).ok()?;
    let owner = rget(db, c, OWN, &k(c).bytes(id.as_bytes()).done()).and_then(|b| String::from_utf8(b).ok());
    Some((id, owner))
}

/// Every record and deploy that counted for a name, newest first: [{id, kind, h}].
pub fn history(db: &ChainDb, c: u16, name: &str) -> Vec<Value> {
    let pre = k(c).bytes(name.to_ascii_lowercase().as_bytes()).u8(0).done();
    let rows = db.store(c).read(|r| r.scan_prefix(SITE, &pre)).unwrap_or_default();
    let mut out: Vec<Value> = rows
        .into_iter()
        .filter_map(|(key, v)| {
            let mut x: Value = serde_json::from_slice(&v).ok()?;
            x["h"] = json!(u32::from_be_bytes(key.get(pre.len()..pre.len() + 4)?.try_into().ok()?));
            Some(x)
        })
        .collect();
    out.reverse();
    out
}

/// The name's site now: its newest counting deploy or record {id, kind, h}.
pub fn site(db: &ChainDb, c: u16, name: &str) -> Option<Value> {
    history(db, c, name).into_iter().next()
}

/// Every claimed name: [(name, claim id)].
pub fn names(db: &ChainDb, c: u16) -> Vec<(String, String)> {
    let pre = k(c).done();
    db.store(c)
        .read(|r| r.scan_prefix(CLAIM, &pre))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, v)| Some((String::from_utf8(key.get(2..)?.to_vec()).ok()?, String::from_utf8(v).ok()?)))
        .collect()
}

/// The names an address holds now.
pub fn names_of(db: &ChainDb, c: u16, address: &str) -> Vec<String> {
    names(db, c).into_iter().filter(|(_, id)| rget(db, c, OWN, &k(c).bytes(id.as_bytes()).done()).as_deref() == Some(address.as_bytes())).map(|(n, _)| n).collect()
}

/// Whether `address` may deploy for `name` now (its holder or one of its deploy keys).
pub fn may_deploy(db: &ChainDb, c: u16, name: &str, address: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let holder = claim(db, c, &name).and_then(|(_, o)| o);
    holder.as_deref() == Some(address)
        || (holder.is_some() && rget(db, c, KEY, &k(c).bytes(name.as_bytes()).u8(0).bytes(address.as_bytes()).done()) == holder.map(String::into_bytes))
}

/// A launch's row (terms, by, h, minted) and id.
pub fn launch_info(db: &ChainDb, c: u16, id: &str) -> Option<Value> {
    let id = norm(id);
    let mut v: Value = serde_json::from_slice(&rget(db, c, LAUNCH, &k(c).u8(b'l').bytes(id.as_bytes()).done())?).ok()?;
    v["id"] = json!(id);
    Some(v)
}

/// A mint that counts: (launch, item).
pub fn mint_of(db: &ChainDb, c: u16, id: &str) -> Option<(String, u64)> {
    let v: Value = serde_json::from_slice(&rget(db, c, MINT, &k(c).u8(b'i').bytes(norm(id).as_bytes()).done())?).ok()?;
    Some((v["l"].as_str()?.to_string(), v["n"].as_u64()?))
}

/// Who made an inscription (its creator), its content type and height.
pub fn born_of(db: &ChainDb, c: u16, id: &str) -> Option<Value> {
    serde_json::from_slice(&rget(db, c, BORN, &k(c).bytes(norm(id).as_bytes()).done())?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_the_ord_way_are_the_same_inscription() {
        let t = "ab".repeat(32);
        assert_eq!(norm(&format!("{t}i0")), t);
        assert_eq!(norm(&t.to_uppercase()), t);
        assert_eq!(norm(&format!("{t}i1")), format!("{t}i1"));
    }
}
