//! Finding a file on chain by its bytes (arcade_ledger::ordsha): `explorer.find_sha` for the Inscribe helper's
//! "already on chain?" step, and the background pass that hashes the inscriptions from before the table.
//!
//! The same thread fills each chain's maps.v1.iid from its maps.v1.map once (arcade_ledger::maps::fill: the map claims
//! by inscription, for `explorer.maps_held`); the maps index adds new claims to it with each block.
//!
//! The pass waits while any chain installs or the ARCADE chain catches up, and goes a few thousand inscriptions at a
//! time with a pause between, so it never competes with syncing; the ord index hashes new inscriptions itself.

use crate::Node;
use arcade_chain::params::ChainParams;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const BATCH: u64 = 2_000;
const PAUSE: Duration = Duration::from_millis(150);

fn sha_of(req: &Value) -> Result<[u8; 32], String> {
    let s = req["sha256"].as_str().ok_or("give sha256 (64 hex digits)")?.trim().to_lowercase();
    let b = hex::decode(&s).map_err(|_| "sha256 isn't hex".to_string())?;
    b.try_into().map_err(|_| "sha256 is 32 bytes (64 hex digits)".to_string())
}

/// `explorer.find_sha {chain, sha256}`: the oldest inscription on this chain with exactly these bytes, checked again
/// against its bytes here; `checked` says how much of the chain's history has been hashed (the older part fills in the
/// background).
pub fn answer(node: &Node, p: &'static ChainParams, req: &Value) -> Result<Value, String> {
    let sha = sha_of(req)?;
    let want = hex::encode(sha);
    if arcade_ledger::inscnames::runs_on(p) {
        // Arcade inscriptions: the ledger keeps each one's sha256 in its record; the chain holds few, read them all.
        let c = p.chain_no;
        let pre = arcade_store::KeyBuf::new().u16(c).done();
        let rows = node.chain.store(c).read(|r| r.scan_prefix(arcade_ledger::engine::INSCRIPTION, &pre)).map_err(|e| e.to_string())?;
        let best = rows.iter().filter_map(|(_, v)| serde_json::from_slice::<Value>(v).ok())
            .filter(|v| v["sha256"].as_str() == Some(want.as_str()))
            .min_by_key(|v| v["number"].as_u64().unwrap_or(u64::MAX));
        return Ok(match best {
            Some(v) => json!({"found": true, "id": v["txid"], "number": v["number"], "content_type": v["content_type"],
                              "size": v["content_len"], "kind": "arcade", "checked": {"done": true}}),
            None => json!({"found": false, "kind": "arcade", "checked": {"done": true}}),
        });
    }
    let indexes = crate::chains::indexes_of(node, p);
    if !indexes.iter().any(|i| i == "ord") {
        return Err(format!("{} has no ord index here", p.name));
    }
    let c = p.chain_no;
    let checked = match arcade_ledger::ordsha::state(&node.chain, c) {
        Some((upto, end)) => json!({"done": upto >= end, "upto": upto, "end": end}),
        None => json!({"done": false, "upto": 0, "end": null}),
    };
    if let Some((number, id)) = arcade_ledger::ordsha::find(&node.chain, c, &sha) {
        // Checked again: a row the background pass wrote can outlive a reorg of an old block.
        if let Ok((ct, body)) = arcade_ledger::ord::content(&node.chain, p, &id) {
            if arcade_ledger::ordsha::sha256(&body) == sha {
                return Ok(json!({"found": true, "id": id, "number": number, "content_type": ct, "size": body.len(),
                                  "kind": "ord", "content": format!("/content/{id}"), "checked": checked}));
            }
        }
    }
    Ok(json!({"found": false, "kind": "ord", "checked": checked}))
}

fn ord_chains(node: &Node) -> Vec<&'static ChainParams> {
    let mut out: Vec<&'static ChainParams> = Vec::new();
    if crate::chains::home_indexes(node).iter().any(|i| i == "ord") {
        out.push(node.params);
    }
    for r in node.extra.lock().unwrap().values() {
        if r.indexes.iter().any(|i| i == "ord") {
            out.push(r.params);
        }
    }
    out
}

/// The background pass, for each chain with an ord index here, smallest first.
pub fn run(node: Arc<Node>) {
    std::thread::sleep(Duration::from_secs(90));
    loop {
        let mut chains = ord_chains(&node);
        chains.sort_by_key(|p| arcade_ledger::ordsha::state(&node.chain, p.chain_no).map(|s| s.1).unwrap_or(0));
        for p in chains {
            loop {
                if crate::chains::installing_now(&node).is_some() {
                    break;
                }
                match arcade_ledger::ordsha::backfill(&node.chain, p, BATCH) {
                    Ok((upto, end)) => {
                        if upto >= end {
                            break;
                        }
                        if upto % 200_000 < BATCH {
                            eprintln!("ord sha {}: hashed {upto} of {end} older inscriptions", p.key);
                        }
                    }
                    Err(e) => {
                        eprintln!("ord sha {}: {e} (tries again later)", p.key);
                        break;
                    }
                }
                std::thread::sleep(PAUSE);
            }
        }
        for p in ord_chains(&node).into_iter().filter(|p| crate::chains::indexes_of(&node, p).iter().any(|i| i == "maps")) {
            let mut added = 0u64;
            loop {
                if crate::chains::installing_now(&node).is_some() {
                    break;
                }
                match arcade_ledger::maps::fill(&node.chain, p.chain_no, BATCH as usize) {
                    Ok(true) => {
                        if added > 0 {
                            eprintln!("maps {}: claims by inscription filled in ({added} more)", p.key);
                        }
                        break;
                    }
                    Ok(false) => added += BATCH,
                    Err(e) => {
                        eprintln!("maps {}: {e} (tries again later)", p.key);
                        break;
                    }
                }
                std::thread::sleep(PAUSE);
            }
        }
        // What came before this arcade kept HDPlay (arcade_ledger::hdplay::fill), with the maps.
        let hdplay_on = crate::hdplayset::running(&node);
        for p in ord_chains(&node).into_iter().filter(|p| hdplay_on && arcade_ledger::hdplay::from(p).is_some() && crate::chains::indexes_of(&node, p).iter().any(|i| i == "maps")) {
            loop {
                if crate::chains::installing_now(&node).is_some() {
                    break;
                }
                match arcade_ledger::hdplay::fill(&node.chain, p, BATCH as usize) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("hdplay {}: {e} (tries again later)", p.key);
                        break;
                    }
                }
                std::thread::sleep(PAUSE);
            }
        }
        std::thread::sleep(Duration::from_secs(120));
    }
}
