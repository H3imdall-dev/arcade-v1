//! Ordinals from a monOS arcade (@liteworlds/monos on Arcade Git) for a chain whose ord index no V1.0 arcade can
//! answer: none on the mesh keeps it, and this arcade's own is missing or still being built.
//!
//! monOS keeps its own ord index in its chaind and, since 2026-12-21, lets other arcades read it on the coreshare port
//! ("cr", as borrowing uses): ord 0.29.1's JSON API as JSON-RPC calls (`ord_status`, `ord_inscription`,
//! `ord_inscriptions`, `ord_address`, `ord_content`, ...; chaind/ord/src/rpc.rs there). V1.0 never asked those calls,
//! and takes in ord index copies only from old arcades (dx) or other V1.0 arcades, so a v1 arcade saw none of its
//! Litecoin inscriptions (SadFrog 2026-12-21).
//!
//! What it says is one arcade's word (yellow, `_mesh` with `monos: true`): numbers, owners and places. An
//! inscription's bytes are checked: its reveal transaction (from this arcade's blocks, else the lender's
//! `getrawtransaction`, checked against its txid) is read for the envelope the id names, so content comes from the
//! chain, not from the lender. Only when that transaction can't be had are `ord_content`'s bytes served, as one
//! arcade's word.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use arcade_chain::params::ChainParams;
use arcade_chain::{Hash256, Tx};
use arcade_ledger::ordwit;
use serde_json::{json, Value};

use crate::node::Node;

type R = Result<Value, String>;

/// Lenders asked for `ord_status` again after this long.
const PROBE_SECS: u64 = 600;
/// A probe that found no lender is redone after this long.
const PROBE_EMPTY_SECS: u64 = 60;
/// Lenders tried at most per probe.
const PROBE_MOST: usize = 6;
/// ord's page of ids (server.rs PAGE_SIZE).
const PAGE: u64 = 100;
/// An address's inscriptions read in full (to sort them by number) up to this many; past it, in the lender's order.
const HELD_SORTED_MAX: usize = 400;
/// Calls in one batch at most (monOS's own MAX_CALLS is 500; borrowing's coreshare::MAX_CALLS too).
const BATCH: usize = 200;
/// ord pages looked through for one page of a type (pictures, pages, ...).
const TYPED_PAGES: u64 = 5;
/// The biggest content previewed inline (as explorer.inscription's own 4 MiB).
const INLINE_MAX: usize = 4 << 20;

#[derive(Clone, Default)]
struct Probe {
    at: u64,
    /// Lenders that answered `ord_status` with an index: (address as borrowing names it, its ord height, its count).
    ok: Vec<(String, u64, u64)>,
    running: bool,
}

static PROBES: LazyLock<Mutex<HashMap<String, Probe>>> = LazyLock::new(Default::default);

/// Whether a monOS arcade answers ord reads of `p` (from the last probe; a stale one is redone in the background, so
/// this never waits on the mesh).
pub fn available(node: &Node, p: &'static ChainParams) -> bool {
    !lenders(node, p, false).is_empty()
}

/// The lenders that answer ord reads, best first. `wait`: probe now when nothing is known yet. Only chains with
/// Bitcoin-kind ord (envelopes in Taproot witnesses: Litecoin, Bitcoin), the chains monOS indexes.
fn lenders(node: &Node, p: &'static ChainParams, wait: bool) -> Vec<(String, u64, u64)> {
    if arcade_ledger::ord::dialect(p) != arcade_ledger::ord::Dialect::Ord {
        return Vec::new();
    }
    let now = arcade_app::now();
    let (fresh, known, running) = {
        let g = PROBES.lock().unwrap();
        match g.get(p.key) {
            // A probe that found none is redone sooner: a monOS arcade's share drops a chain for a moment while its
            // node catches up (seen live 2026-12-22).
            Some(x) => (x.at + if x.ok.is_empty() { PROBE_EMPTY_SECS } else { PROBE_SECS } > now, x.ok.clone(), x.running),
            None => (false, Vec::new(), false),
        }
    };
    if fresh || running {
        return known;
    }
    PROBES.lock().unwrap().entry(p.key.to_string()).or_default().running = true;
    if wait && known.is_empty() {
        return probe(node, p);
    }
    if let Some(n) = node.try_arc() {
        std::thread::spawn(move || {
            probe(&n, p);
        });
    } else {
        PROBES.lock().unwrap().entry(p.key.to_string()).or_default().running = false;
    }
    known
}

fn probe(node: &Node, p: &'static ChainParams) -> Vec<(String, u64, u64)> {
    let mut ok = Vec::new();
    for addr in crate::borrow::lenders(node, p).into_iter().take(PROBE_MOST) {
        let Ok(a) = crate::borrow::call_on(node, &addr, p, json!([["ord_status", []]])) else { continue };
        if let Some(s) = a.first().and_then(|v| crate::crsource::result(v, "ord_status").ok()) {
            if let Some(h) = s["height"].as_u64() {
                ok.push((addr, h, s["inscriptions"].as_u64().unwrap_or(0)));
            }
        }
    }
    ok.sort_by(|x, y| y.1.cmp(&x.1));
    let mut g = PROBES.lock().unwrap();
    let e = g.entry(p.key.to_string()).or_default();
    *e = Probe { at: arcade_app::now(), ok: ok.clone(), running: false };
    ok
}

/// A batch on the best lender that answers it whole: (lender, answers in order, each its result or error).
fn ask(node: &Node, p: &'static ChainParams, calls: &[Value]) -> Result<(String, Vec<Result<Value, String>>), String> {
    let ls = lenders(node, p, true);
    if ls.is_empty() {
        return Err(format!("no monOS arcade answers {}'s inscriptions right now", p.name));
    }
    let mut last = String::new();
    for (addr, ..) in ls.iter().take(3) {
        let mut out = Vec::with_capacity(calls.len());
        let mut failed = None;
        for chunk in calls.chunks(BATCH) {
            match crate::borrow::call_on(node, addr, p, Value::Array(chunk.to_vec())) {
                Ok(a) if a.len() == chunk.len() => out.extend(a.iter().map(|v| crate::crsource::result(v, "monOS:").cloned())),
                Ok(_) => {
                    failed = Some(format!("{addr}: short answer"));
                    break;
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        match failed {
            None => return Ok((addr.clone(), out)),
            Some(e) => last = e,
        }
    }
    // The next ask probes again.
    PROBES.lock().unwrap().remove(p.key);
    Err(last)
}

fn one(node: &Node, p: &'static ChainParams, method: &str, params: Value) -> Result<(String, Value), String> {
    let (from, mut a) = ask(node, p, &[json!([method, params])])?;
    Ok((from, a.pop().ok_or("no answer")??))
}

/// Who answered, as the Explorer names arcades on the mesh ({node, tag}), marked as monOS's.
fn from_of(node: &Node, p: &ChainParams, addr: &str) -> Value {
    let id = crate::crvia::peer_of(addr)
        .map(String::from)
        .or_else(|| node.offers_for(p.key).into_iter().find(|o| o.1 == addr).map(|o| o.0))
        .unwrap_or_default();
    json!({"node": &id[..id.len().min(16)], "tag": crate::meshview::tag_of(&id), "monos": true, "addr": addr,
           "note": "A monOS arcade's ord index: one arcade's word (yellow). Content is checked against the inscription's own transaction."})
}

/// ord's /inscription JSON as this arcade's record (crate::arcade_ledger::ord::inscription's fields).
fn record(o: &Value) -> Value {
    let mut v = json!({
        "id": o["id"], "n": o["number"], "h": o["height"], "ct": o["content_type"], "size": o["content_length"],
        "at": o["satpoint"], "owner": o["address"], "time": o["timestamp"], "value": o["value"], "fee": o["fee"],
        "sat": o["sat"], "charms": o["charms"], "children": o["child_count"],
    });
    // Its reveal transaction and envelope, as this arcade's records name them: what the Browser's /content checks the
    // bytes against (crate::namesites, ord::body_of).
    if let Some((t, e)) = o["id"].as_str().and_then(|i| i.split_once('i')) {
        v["txs"] = json!([t]);
        v["e"] = json!(e.parse::<u64>().unwrap_or(0));
        v["pieces"] = json!(1);
    }
    if let Some(pid) = o["parents"].as_array().and_then(|a| a.first()) {
        v["parent"] = pid.clone();
    }
    for (from, to) in [("delegate", "delegate"), ("metaprotocol", "metaprotocol"), ("effective_content_type", "effective_ct")] {
        if !o[from].is_null() {
            v[to] = o[from].clone();
        }
    }
    v
}

/// A preview as a link to this arcade's HTTP server (lists, and pages asking with img: links); None: shown inline.
fn link_preview(p: &ChainParams, rec: &Value) -> Option<Value> {
    let id = rec["id"].as_str().unwrap_or("");
    let ct = rec["ct"].as_str().unwrap_or("");
    let base = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let size = rec["size"].as_u64().unwrap_or(0);
    if base == "text/html" || base == "image/svg+xml" || base.starts_with("video/") || base.starts_with("audio/") {
        let kind = if base == "text/html" { "html" } else if base == "image/svg+xml" { "svg" } else if base.starts_with("video/") { "video" } else { "audio" };
        return Some(json!({"type": ct, "kind": kind, "src": format!("/content/{id}"), "size": size}));
    }
    base.starts_with("image/").then(|| json!({"type": ct, "kind": "image", "src": format!("/ord/{}/{id}", p.key), "size": size}))
}

/// The preview a list or a page shows: links to this arcade's HTTP server (`links`) or the bytes inline (`inline`; a
/// list without links shows no bytes).
fn preview(node: &Node, p: &'static ChainParams, rec: &Value, links: bool, inline: bool) -> Value {
    if links {
        if let Some(v) = link_preview(p, rec) {
            return v;
        }
    }
    let id = rec["id"].as_str().unwrap_or("");
    let ct = rec["ct"].as_str().unwrap_or("");
    let base = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let size = rec["size"].as_u64().unwrap_or(0);
    let text = base.starts_with("text/") || base == "application/json" || base.ends_with("+json") || base == "application/javascript";
    if !inline || !(text || base.starts_with("image/")) || size as usize > INLINE_MAX {
        return json!({"type": ct, "kind": "other", "size": size});
    }
    match content(node, p, id) {
        Ok((ct, bytes, checked)) if text => {
            let t = String::from_utf8_lossy(&bytes[..bytes.len().min(64 << 10)]).into_owned();
            json!({"type": ct, "kind": if base == "text/html" { "html" } else { "text" }, "text": t, "size": bytes.len(), "checked": checked})
        }
        Ok((ct, bytes, checked)) => {
            use base64::Engine as _;
            json!({"type": ct, "kind": "image", "data": format!("data:{base};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes)),
                   "size": bytes.len(), "checked": checked})
        }
        Err(e) => json!({"kind": "missing", "error": e}),
    }
}

/// Explorer reads answered from a monOS arcade, in the shape this arcade's own index answers them; None for a read it
/// doesn't serve (the Explorer then says the index isn't here, as before).
pub fn explorer(node: &Node, p: &'static ChainParams, cmd: &str, req: &Value, img_links: bool) -> Option<R> {
    if !matches!(cmd, "explorer.inscription" | "explorer.inscriptions" | "explorer.held") {
        return None;
    }
    // The first ask waits for the lenders' answer to ord_status (later ones use what it found).
    if lenders(node, p, true).is_empty() {
        return None;
    }
    let links = img_links || req["img"] == "links";
    Some(match cmd {
        "explorer.inscription" => inscription(node, p, req, links),
        "explorer.inscriptions" => inscriptions(node, p, req, links),
        "explorer.held" => held(node, p, req),
        _ => return None,
    })
}

fn inscription(node: &Node, p: &'static ChainParams, req: &Value, links: bool) -> R {
    let q = req["id"].as_str().map(|s| s.trim().trim_start_matches('#').to_string()).ok_or("give an inscription id or number")?;
    let arg = q.parse::<i64>().map(Value::from).unwrap_or_else(|_| json!(q));
    let (from, o) = one(node, p, "ord_inscription", json!([arg]))?;
    if o.is_null() {
        return Err(format!("no inscription {q}"));
    }
    let mut v = record(&o);
    v["content"] = preview(node, p, &v, links, true);
    v["_mesh"] = from_of(node, p, &from);
    Ok(v)
}

/// Records of `ids` in one batch, in their order (an id that didn't answer is left out).
fn records(node: &Node, p: &'static ChainParams, ids: &[String]) -> Result<(String, Vec<Value>), String> {
    let calls: Vec<Value> = ids.iter().map(|id| json!(["ord_inscription", [id]])).collect();
    let (from, a) = ask(node, p, &calls)?;
    Ok((from, a.into_iter().filter_map(|r| r.ok()).filter(|o| o.is_object()).map(|o| record(&o)).collect()))
}

/// explorer.inscriptions {before?, n?, type?}: newest first by number, from ord's pages of 100 ids. With a type
/// (ord's API has none), up to TYPED_PAGES pages are looked through and `next_before` says where to go on, as the
/// Explorer pages an arcade that can't count by type.
fn inscriptions(node: &Node, p: &'static ChainParams, req: &Value, links: bool) -> R {
    let (_, st) = one(node, p, "ord_status", json!([]))?;
    // Numbers count the blessed ones (0, 1, ...); cursed ones have negative numbers and sit outside the pages by number.
    let total = st["blessed_inscriptions"].as_u64().or_else(|| st["inscriptions"].as_u64()).unwrap_or(0);
    let want = req["n"].as_u64().or_else(|| req["limit"].as_u64()).unwrap_or(24).clamp(1, 100) as usize;
    let before = req["before"].as_u64().unwrap_or(total).min(total);
    let ty = req["type"].as_str().filter(|t| !t.is_empty() && *t != "all").map(String::from);
    // ord's pages run newest first: page k holds the numbers below total - k*100.
    let first = total.saturating_sub(before) / PAGE;
    let pages = if ty.is_some() { TYPED_PAGES } else { 2 };
    let (mut items, mut from, mut lowest) = (Vec::new(), String::new(), before);
    for page in first..first + pages {
        let (f, r) = one(node, p, "ord_inscriptions", json!([page]))?;
        from = f;
        let ids: Vec<String> = r["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(String::from)).collect();
        let (_, recs) = records(node, p, &ids)?;
        for rec in recs {
            let Some(n) = rec["n"].as_i64().filter(|n| *n >= 0).map(|n| n as u64) else { continue };
            if n >= before {
                continue;
            }
            lowest = lowest.min(n);
            if ty.as_deref().is_none_or(|t| crate::explorer::type_matches(rec["ct"].as_str().unwrap_or(""), t)) {
                items.push(rec);
            }
        }
        if items.len() >= want || r["more"] != true {
            break;
        }
    }
    items.sort_by_key(|r| std::cmp::Reverse(r["n"].as_i64().unwrap_or(i64::MIN)));
    items.truncate(want);
    for r in items.iter_mut() {
        r["content"] = preview(node, p, r, links, false);
        r.as_object_mut().unwrap().remove("txs");
    }
    let mut v = json!({"total": total, "items": items, "_mesh": from_of(node, p, &from)});
    if let Some(t) = ty {
        // Where the next look starts: below the last one shown when the page filled, else below all looked at.
        let next = if v["items"].as_array().is_some_and(|a| a.len() >= want) { v["items"].as_array().unwrap().last().and_then(|i| i["n"].as_u64()) } else { Some(lowest) };
        v["type"] = json!(t);
        v["next_before"] = json!(next.filter(|n| *n > 0));
    }
    Ok(v)
}

/// explorer.held {address, offset?, limit?, order?}: ord_address's inscriptions, by number.
fn held(node: &Node, p: &'static ChainParams, req: &Value) -> R {
    let a = req["address"].as_str().map(str::trim).filter(|a| !a.is_empty()).ok_or("give an address")?;
    let (from, r) = one(node, p, "ord_address", json!([a]))?;
    let ids: Vec<String> = r["inscriptions"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(String::from)).collect();
    let off = req["offset"].as_u64().unwrap_or(0) as usize;
    let limit = req["limit"].as_u64().unwrap_or(100).clamp(1, 500) as usize;
    let new_first = match req["order"].as_str().unwrap_or("old") {
        "old" => false,
        "new" => true,
        o => return Err(format!("order is old or new, not {o}")),
    };
    let mut recs = if ids.len() <= HELD_SORTED_MAX {
        let (_, mut all) = records(node, p, &ids)?;
        all.sort_by_key(|r| r["n"].as_i64().unwrap_or(i64::MAX));
        if new_first {
            all.reverse();
        }
        all.into_iter().skip(off).take(limit).collect()
    } else {
        let page: Vec<String> = ids.iter().skip(off).take(limit).cloned().collect();
        records(node, p, &page)?.1
    };
    for r in recs.iter_mut() {
        let o = r.as_object_mut().unwrap();
        o.retain(|k, _| ["id", "n", "h", "ct", "size", "at"].contains(&k.as_str()));
        o.insert("p".into(), Value::Null);
    }
    Ok(json!({"address": a, "chain": p.key, "total": ids.len(), "offset": off, "limit": limit, "items": recs, "_mesh": from_of(node, p, &from)}))
}

/// explorer.address's ord part for an address (when nothing else filled it): its inscriptions with previews, newest
/// number last as this arcade lists them, `split` into pictures and pages (`inscriptions`) and the rest
/// (`other_inscriptions`) as the Wallet asks. None when no monOS arcade answers.
pub fn address_part(node: &Node, p: &'static ChainParams, address: &str, req: &Value, links: bool) -> Option<Value> {
    if !available(node, p) {
        return None;
    }
    let (from, r) = one(node, p, "ord_address", json!([address])).ok()?;
    let ids: Vec<String> = r["inscriptions"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(String::from)).collect();
    let limit = req["ins_limit"].as_u64().unwrap_or(60).clamp(1, 500) as usize;
    let mut recs = records(node, p, &ids.iter().take(HELD_SORTED_MAX).cloned().collect::<Vec<_>>()).ok()?.1;
    recs.sort_by_key(|r| r["n"].as_i64().unwrap_or(i64::MAX));
    let shown = |r: &Value| -> Value {
        let mut r = r.clone();
        r["content"] = preview(node, p, &r, links, false);
        r.as_object_mut().unwrap().remove("txs");
        r
    };
    let nft = |r: &Value| {
        let base = r["ct"].as_str().unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        base.starts_with("image/") || base == "text/html"
    };
    let mut v = json!({"ord_mesh": from_of(node, p, &from)});
    if req["split"] == true {
        let (n, o): (Vec<&Value>, Vec<&Value>) = recs.iter().partition(|r| nft(r));
        v["inscriptions"] = json!(n.iter().take(limit).map(|r| shown(r)).collect::<Vec<_>>());
        v["other_inscriptions"] = json!(o.iter().take(limit).map(|r| shown(r)).collect::<Vec<_>>());
        v["inscription_count"] = json!(n.len());
        v["other_count"] = json!(o.len());
        v["inscription_counts"] = json!({"nft": n.len(), "other": o.len(), "token": 0, "name": 0, "all": ids.len()});
        v["split"] = json!(true);
    } else {
        v["inscriptions"] = json!(recs.iter().take(limit).map(shown).collect::<Vec<_>>());
        v["inscription_count"] = json!(ids.len());
    }
    Some(v)
}

/// An inscription's content type and bytes, and whether they were checked against its own transaction (false: only
/// the lender's `ord_content`). A delegate's content when it has no body of its own.
pub fn content(node: &Node, p: &'static ChainParams, id: &str) -> Result<(String, Vec<u8>, bool), String> {
    content_depth(node, p, id, 0)
}

fn content_depth(node: &Node, p: &'static ChainParams, id: &str, depth: u32) -> Result<(String, Vec<u8>, bool), String> {
    let (t, e) = id.split_once('i').ok_or("not an inscription id")?;
    let txid = Hash256::from_hex(t).map_err(|_| "not an inscription id")?;
    let e: usize = e.parse().map_err(|_| "not an inscription id")?;
    if let Some(tx) = reveal_tx(node, p, &txid) {
        if let Some(env) = ordwit::envelopes(&tx).into_iter().nth(e) {
            let body = env.body.clone().unwrap_or_default();
            if body.is_empty() && depth < 4 {
                if let Some(d) = env.delegate.as_deref().and_then(ordwit::id_value) {
                    return content_depth(node, p, &format!("{}i{}", d.0.to_hex(), d.1), depth + 1);
                }
            }
            let ct = String::from_utf8_lossy(env.content_type.as_deref().unwrap_or_default()).into_owned();
            return Ok((ct, ordwit::decoded(env.content_encoding.as_deref(), body), true));
        }
        return Err(format!("its transaction has no envelope {e}"));
    }
    // The transaction couldn't be had: the lender's bytes, as its word.
    let (_, c) = one(node, p, "ord_content", json!([id]))?;
    if c.is_null() {
        return Err("no such inscription".into());
    }
    let body = hex::decode(c["body"].as_str().unwrap_or("")).map_err(|_| "the lender's content isn't hex")?;
    let body = ordwit::decoded(c["content_encoding"].as_str().map(str::as_bytes), body);
    Ok((c["content_type"].as_str().unwrap_or("").to_string(), body, false))
}

/// The reveal transaction: from this arcade's own blocks, else the lender's, kept only when it hashes to `txid`.
fn reveal_tx(node: &Node, p: &'static ChainParams, txid: &Hash256) -> Option<Tx> {
    if let Ok(Some((raw, _))) = node.chain.tx_raw(p, txid) {
        if let Ok(tx) = Tx::parse_with(&raw, &p.format) {
            return Some(tx);
        }
    }
    let (_, got) = one(node, p, "getrawtransaction", json!([txid.to_hex()])).ok()?;
    // Core answers the hex; monOS's chaind {height, hex}.
    let raw = hex::decode(got.as_str().or_else(|| got["hex"].as_str())?).ok()?;
    let tx = Tx::parse_with(&raw, &p.format).ok()?;
    (tx.txid == *txid).then_some(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ords_json_becomes_our_record() {
        let o = json!({"id": "ab".repeat(32) + "i0", "number": 7, "height": 2_500_000, "content_type": "image/png",
                       "content_length": 1234, "satpoint": format!("{}:0:0", "cd".repeat(32)), "address": "ltc1qxyz",
                       "timestamp": 1_700_000_000, "parents": ["ef".repeat(32) + "i0"], "delegate": null});
        let r = record(&o);
        assert_eq!(r["n"], 7);
        assert_eq!(r["h"], 2_500_000);
        assert_eq!(r["ct"], "image/png");
        assert_eq!(r["size"], 1234);
        assert_eq!(r["owner"], "ltc1qxyz");
        assert_eq!(r["parent"], "ef".repeat(32) + "i0");
        assert!(r.get("delegate").is_none());
        assert_eq!(r["txs"], json!(["ab".repeat(32)]));
        assert_eq!(r["e"], 0);
    }

    #[test]
    fn list_previews_link_to_this_arcade() {
        let p = arcade_chain::params::by_key("ltc").unwrap();
        let id = "ab".repeat(32) + "i0";
        let img = json!({"id": id, "ct": "image/webp", "size": 10});
        assert_eq!(link_preview(p, &img).unwrap()["src"], format!("/ord/ltc/{id}"));
        let html = json!({"id": id, "ct": "text/html;charset=utf-8", "size": 10});
        assert_eq!(link_preview(p, &html).unwrap()["src"], format!("/content/{id}"));
        assert!(link_preview(p, &json!({"id": id, "ct": "text/plain", "size": 10})).is_none());
    }
}
