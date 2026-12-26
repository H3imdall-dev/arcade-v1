//! An inscription's children (arcade_ledger::ordkids): `explorer.children`, and the page reads ord has for them, which
//! sites whose pages find their own newest version ask (`/r/children/<id>/inscriptions/<page>`). Public chain data,
//! read without a page pass; an inscription's page may ask these and /content, and nothing else (crate::http::ins_csp).

use crate::Node;
use arcade_chain::params::ChainParams;
use arcade_ledger::{ord, ordkids};
use serde_json::{json, Value};

/// `explorer.children {chain, id, offset}`. An error while the older inscriptions are still being listed: a list that
/// lacks some would name an old version as the newest.
pub fn answer(node: &Node, p: &'static ChainParams, req: &Value) -> Result<Value, String> {
    crate::namesites::whole(node, p)?;
    let id = req["id"].as_str().map(|v| v.trim().to_lowercase()).ok_or("give an inscription id")?;
    if !arcade_ledger::sites::is_inscription_id(&id) {
        return Err("give an inscription id (<txid>i<n>)".into());
    }
    let c = p.chain_no;
    if ord::inscription(&node.chain, p, &id).is_none() {
        return Err(format!("no inscription {id} on {}", p.name));
    }
    match ordkids::state(&node.chain, c) {
        Some((upto, end)) if upto >= end => {}
        s => {
            let (upto, end) = s.unwrap_or((0, ord::count(&node.chain, c)));
            return Err(format!("this arcade is still listing {}'s inscriptions by parent ({upto} of {end}): try again later", p.name));
        }
    }
    let offset = req["offset"].as_u64().unwrap_or(0) as usize;
    let (ids, more) = ordkids::children(&node.chain, c, &id, offset, ordkids::PAGE)?;
    let children: Vec<Value> = ids.iter().filter_map(|k| Some(child(node, p, k, &ord::inscription(&node.chain, p, k)?))).collect();
    Ok(json!({"id": id, "offset": offset, "children": children, "more": more}))
}

/// A child as ord's /r/children/<id>/inscriptions has it. `fee` and `sat` are null: this index doesn't keep them.
fn child(node: &Node, p: &'static ChainParams, id: &str, v: &Value) -> Value {
    let at = v["at"].as_str().unwrap_or("");
    let charms: Vec<&str> = ["cursed", "vindicated", "unbound", "burned", "lost"].into_iter().filter(|c| !v[*c].is_null() && v[*c] != false).collect();
    let height = v["h"].as_u64().unwrap_or(0) as u32;
    let time = node.chain.hash_at(p.chain_no, height).ok().flatten().and_then(|h| node.chain.header(p.chain_no, &h).ok()?).map(|h| h.header.time);
    json!({
        "id": id, "number": v["n"], "height": height, "timestamp": time,
        "output": at.rsplit_once(':').map(|x| x.0), "satpoint": (!at.is_empty()).then_some(at), "charms": charms, "fee": null, "sat": null,
    })
}

/// GET `/r/children/<id>[/<page>]` and `/r/children/<id>/inscriptions[/<page>]`: (status, answer) as ord gives them.
/// None: another path. The chain is the one here that has the inscription, else the borrowed one its page came from.
pub fn page_read(node: &Node, path: &str) -> Option<(u16, Value)> {
    let rest = path.strip_prefix("/r/children/")?;
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    let (id, full, page) = match parts.as_slice() {
        [id] => (*id, false, "0"),
        [id, "inscriptions"] => (*id, true, "0"),
        [id, "inscriptions", n] => (*id, true, *n),
        [id, n] => (*id, false, *n),
        _ => return Some((404, json!({"error": "not a page of children"}))),
    };
    let (id, Ok(page)) = (id.to_lowercase(), page.parse::<u32>()) else { return Some((400, json!({"error": "the page is a number"}))) };
    if !arcade_ledger::sites::is_inscription_id(&id) {
        return Some((400, json!({"error": "not an inscription id"})));
    }
    let here = crate::namesites::keeps(node, "ord").into_iter().find(|p| ord::inscription(&node.chain, p, &id).is_some());
    let Some(p) = here.or_else(|| crate::namesites::seen_on(&id)) else { return Some((404, json!({"error": "no such inscription here"}))) };
    let req = json!({"chain": p.key, "id": id, "offset": page as u64 * ordkids::PAGE as u64});
    Some(match crate::explorer::handle(node, "explorer.children", &req) {
        Ok(v) if full => (200, json!({"children": v["children"], "more": v["more"], "page": page})),
        Ok(v) => {
            let ids: Vec<&Value> = v["children"].as_array().into_iter().flatten().map(|k| &k["id"]).collect();
            (200, json!({"ids": ids, "more": v["more"], "page": page}))
        }
        Err(e) => (503, json!({"error": e})),
    })
}
