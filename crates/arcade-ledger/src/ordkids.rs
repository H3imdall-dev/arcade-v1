//! Children of an inscription, oldest first (ord's `/r/children`), and a name's site records by name.
//!
//! An ord row already says its `parent` (ord.rs: the first parent its reveal really spent); this is the other way
//! round. Only whoever holds an inscription can spend it, so "a child of X" was made by X's holder at the time.
//!
//! Table `ord.v1.kids` (C = chain number; derived, so index copies leave it out and each arcade builds it):
//!   C | "k" | parent iid (36) | number u64  -> child iid (36)
//!   C | "n" | name | 0 | number u64         -> iid (36)   a site record, deploy or deploy key of that name (sites.rs)
//!   C | "m"                                 -> upto u64 | end u64   the background pass, as ordsha's
//!
//! The ord indexer adds a new inscription's rows in the block's own commit ([`add`]), so a reorg undoes them. The older
//! ones are listed by [`backfill`], without undo records: every reader checks a row against the ord row it names, so
//! one left by a reorg of an old block is never answered. Until the pass is done ([`done`]) a list may lack children,
//! and callers say so instead of answering with an older "newest".
//!
//! Listed: blessed inscriptions, under the one parent their ord row keeps. A cursed child, and a second parent of the
//! same child, are not.

use arcade_chain::params::ChainParams;
use arcade_chaindb::undo::Logged;
use arcade_chaindb::ChainDb;
use arcade_store::key::be_u64;
use arcade_store::{KeyBuf, Result};
use serde_json::Value;

use crate::{ord, sites};

pub const KIDS: &str = "ord.v1.kids";
/// Children in one page, as ord answers them.
pub const PAGE: usize = 100;
/// The most children passed over to reach a page (it is found by walking the ones before it).
pub const SKIP_MAX: usize = 200_000;
/// A name's records read for its site, newest first.
pub const NAMED_MAX: usize = sites::SCAN;

fn meta_key(c: u16) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(b"m").done()
}

fn kids_prefix(c: u16, parent: &[u8]) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(b"k").bytes(parent).done()
}

fn name_prefix(c: u16, name: &str) -> Vec<u8> {
    KeyBuf::new().u16(c).bytes(b"n").bytes(name.as_bytes()).u8(0).done()
}

fn with_number(mut prefix: Vec<u8>, number: u64) -> Vec<u8> {
    prefix.extend_from_slice(&number.to_be_bytes());
    prefix
}

/// The keys an inscription gets: under its parent, and under the name it is a record of.
fn keys_of(c: u16, number: u64, row: &Value, body: &dyn Fn() -> Option<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if let Some(pid) = row["parent"].as_str().and_then(ord::parse_iid) {
        out.push(with_number(kids_prefix(c, &pid), number));
    }
    if matches!(row["proto"].as_str(), Some(sites::PROTO | sites::DEPLOY | sites::DEPLOY_KEY)) {
        let name = body()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| sites::site_name(v["name"].as_str()?))
            .filter(|n| !n.as_bytes().contains(&0));
        if let Some(n) = name {
            out.push(with_number(name_prefix(c, &n), number));
        }
    }
    out
}

/// A new inscription, in its block's commit; `row` is its ord row.
pub fn add(l: &Logged, c: u16, number: u64, iid: &[u8], row: &Value, body: &[u8]) -> Result<()> {
    for k in keys_of(c, number, row, &|| Some(body.to_vec())) {
        l.put(KIDS, &k, iid)?;
    }
    Ok(())
}

/// The background pass: (upto, end), or None before it started.
pub fn state(db: &ChainDb, c: u16) -> Option<(u64, u64)> {
    let v = db.store(c).read(|r| r.get(KIDS, &meta_key(c))).ok()??;
    (v.len() == 16).then(|| (be_u64(&v, 0), be_u64(&v, 8)))
}

/// Whether every inscription of the chain is listed here.
pub fn done(db: &ChainDb, c: u16) -> bool {
    state(db, c).is_some_and(|(upto, end)| upto >= end)
}

/// List up to `most` of the older inscriptions (oldest first) and say how far the pass is: (upto, end). The first call
/// sets `end` to the chain's next number then; every inscription from there on is listed as the ord index reads it.
pub fn backfill(db: &ChainDb, p: &ChainParams, most: u64) -> Result<(u64, u64)> {
    let c = p.chain_no;
    let (upto, end) = state(db, c).unwrap_or_else(|| (0, ord::count(db, c)));
    let stop = end.min(upto.saturating_add(most));
    // The rows, from the tables or the index files (OrdView), in one snapshot; bodies are read after it.
    let has = |v: &[u8], w: &[u8]| v.windows(w.len()).any(|x| x == w);
    let found: Vec<(u64, Vec<u8>, Value)> = db.ord_read(c, |o| {
        let mut out = Vec::new();
        for (n, iid) in o.nums_after(upto.checked_sub(1), (stop - upto) as usize)? {
            if n >= stop {
                break;
            }
            let Some(v) = o.insc(&iid)? else { continue };
            // Cheap test first: most rows have no parent and no such protocol.
            if has(&v, b"\"parent\"") || has(&v, b"\"mesh\"") || has(&v, b"\"deploy") {
                if let Ok(row) = serde_json::from_slice(&v) {
                    out.push((n, iid, row));
                }
            }
        }
        Ok(out)
    })?;
    let local = |h: &arcade_chain::Hash256| db.tx_raw(p, h).ok().flatten().and_then(|(raw, _)| arcade_chain::Tx::parse_with(&raw, &p.format).ok());
    let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for (n, iid, row) in &found {
        rows.extend(keys_of(c, *n, row, &|| ord::body_of(p, row, &local).ok()).into_iter().map(|k| (k, iid.clone())));
    }
    db.wstore(c)?.write(|w| {
        for (k, iid) in &rows {
            w.put(KIDS, k, iid)?;
        }
        let mut m = stop.to_be_bytes().to_vec();
        m.extend_from_slice(&end.to_be_bytes());
        w.put(KIDS, &meta_key(c), &m)
    })?;
    Ok((stop, end))
}

/// The ord row of `iid` when it is still number `number` (a row outliving a reorg names another, or none).
fn still(db: &ChainDb, c: u16, iid: &[u8], number: u64) -> Option<Value> {
    let v: Value = serde_json::from_slice(&db.ord_read(c, |o| o.insc(iid)).ok()??).ok()?;
    (v["n"].as_u64() == Some(number)).then_some(v)
}

/// `parent`'s children, oldest first: the ids of `limit` (at most [`PAGE`]) of them after the first `skip`, and whether
/// there are more. Counted by their rows: one that outlived a reorg is left out of its page, and moves no other.
pub fn children(db: &ChainDb, c: u16, parent: &str, skip: usize, limit: usize) -> std::result::Result<(Vec<String>, bool), String> {
    if skip >= SKIP_MAX {
        return Err(format!("the first {SKIP_MAX} children are listed"));
    }
    let limit = limit.clamp(1, PAGE);
    let Some(pid) = ord::parse_iid(parent) else { return Err("not an inscription id".into()) };
    let pre = kids_prefix(c, &pid);
    let pid = ord::iid_str(&pid);
    let mut after: Option<Vec<u8>> = None;
    let mut left = skip;
    let rows = loop {
        let want = if left > 0 { left.min(5_000) } else { limit + 1 };
        let rows = db.store(c).read(|r| r.scan_after(KIDS, &pre, after.as_deref(), want)).map_err(|e| e.to_string())?;
        if left == 0 {
            break rows;
        }
        if rows.len() < want {
            return Ok((Vec::new(), false));
        }
        left -= rows.len();
        after = rows.last().map(|x| x.0.clone());
    };
    let more = rows.len() > limit;
    let ids = rows
        .into_iter()
        .take(limit)
        .filter(|(k, iid)| k.len() == pre.len() + 8 && iid.len() == 36)
        .filter(|(k, iid)| still(db, c, iid, be_u64(k, pre.len())).is_some_and(|v| v["parent"] == pid.as_str()))
        .map(|(_, iid)| ord::iid_str(&iid))
        .collect();
    Ok((ids, more))
}

/// `name`'s site records, deploys and deploy keys, newest first (at most [`NAMED_MAX`]): (number, id). What
/// [`sites::site`] reads for one name, however many other names were updated since. None until the pass is done.
pub fn named(db: &ChainDb, c: u16, name: &str) -> Option<Vec<(u64, String)>> {
    let name = sites::site_name(name)?;
    if !done(db, c) {
        return None;
    }
    let pre = name_prefix(c, &name);
    let rows = db.store(c).read(|r| r.scan_prefix(KIDS, &pre)).ok()?;
    Some(
        rows.into_iter()
            .rev()
            .filter(|(k, iid)| k.len() == pre.len() + 8 && iid.len() == 36)
            .filter(|(k, iid)| still(db, c, iid, be_u64(k, pre.len())).is_some())
            .take(NAMED_MAX)
            .map(|(k, iid)| (be_u64(&k, pre.len()), ord::iid_str(&iid)))
            .collect(),
    )
}
