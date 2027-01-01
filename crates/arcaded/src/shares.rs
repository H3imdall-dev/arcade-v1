//! Shared storage: a chain's blocks, its ord records and its token balances spread over the
//! arcades that run it in "shared" mode, instead of every arcade keeping everything.
//!
//! * Blocks, Martin's lanes (whiteboard, 2026-11-07): everyone keeps the last 10,000 blocks.
//!   The history before that is held exactly COPIES (3) times, in lanes A, B, C: each lane is
//!   one full copy. In a lane every arcade has a position on the history line (a circle, so a
//!   stretch can wrap from the end to the start) and holds from halfway to its left neighbour
//!   to halfway to its right one. A newcomer joins the lane with the fewest arcades, takes the
//!   middle of that lane's longest stretch, and fetches from there outward until it meets its
//!   neighbours (who then drop what it holds). When an arcade goes, its two neighbours each
//!   grow into its orphaned stretch, so both restore it, meeting in the middle. A lane's first
//!   arcade starts at lane/COPIES of the line (the offset markers), and positions are nudged
//!   away from the other lanes' edges, so no two lanes break at the same block. Positions are
//!   announced ("lane", "pos") and kept. The history line moves in 100,000-block steps.
//!   Work is done in 10,000-block ranges. An arcade drops a range only once at least COPIES
//!   other arcades announce holding it. A dropped block keeps its header, txids, coins and
//!   address history; only the body goes (crate arcade_chaindb prune_block).
//! * Ord: inscription records in 64 groups by number (number % 64); the location map (which
//!   output holds each inscription) stays whole, because any transaction can move any
//!   inscription and the reinscription, parent and transfer rules depend on it.
//! * Tokens: PRC-20/DRC-20 ticks in 64 groups by ticker (sha256(tick)[0] % 64).
//!   Ord and token groups are chosen when the chain is installed (the least-held first) and
//!   kept, since changing them means re-walking the chain.
//! Anything not held here is asked of an arcade that holds it ("sh" q/a); blocks are checked
//! against our own headers and can also come from the coin's P2P network.
//!
//! Mesh (V1.0 only; existing arcades ignore unknown kinds):
//!   sh hold {chains:{key:{mode, h, blocks:[[from,to],...]|"all", ord:[g...]|"all", tok:[g...]|"all"}}, o, at, sig}
//!     signed by its origin o (Ed25519, canonical JSON without sig), so it can be passed on.
//!     An unsigned one (older V1.0 arcades) is taken only from the linked arcade itself, is not
//!     passed on, and never counts when deciding what to drop here.
//!   sh q {id, net, what:"insc"|"tick"|"block", arg}  ->  sh a {id, ok, result | err} [+ raw block]

use crate::node::Node;
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256};
use arcade_mesh::link::{Frame, Link, LinkError};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

pub const RANGE: u32 = 10_000;
pub const GROUPS: u8 = 64;
const KEEP_RECENT: u32 = 10_000;
/// The shared history line moves in steps of this many blocks.
const STEP: u32 = 100_000;

/// Other arcades' holds kept at most, and at most from what one link brought (node ids cost
/// nothing to make, so neither may grow with them); a hold not renewed within HOLD_AGE is
/// forgotten (an arcade sends its own every two minutes at most).
const HOLDS_MAX: usize = 512;
const HOLDS_PER_LINK: usize = 128;
const HOLD_AGE: u64 = 3600;
/// Block ranges kept per chain of a hold, and in all of one hold: an arcade holds its stretch of
/// the lanes and the recent blocks, a few runs.
const HOLD_RUNS: usize = 64;
const HOLD_RUNS_ALL: usize = 256;

/// How many arcades should hold each piece (ARCADE_SHARE_COPIES overrides, for tests).
/// Seconds between balancing passes (ARCADE_SHARE_EVERY overrides, for tests).
pub fn every() -> u64 {
    std::env::var("ARCADE_SHARE_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(600)
}

pub fn copies() -> usize {
    std::env::var("ARCADE_SHARE_COPIES").ok().and_then(|v| v.parse().ok()).filter(|n: &usize| *n >= 1).unwrap_or(3)
}

fn me(node: &Node) -> String {
    node.id_hex()
}

fn score(id: &str, chain: &str, kind: &str, unit: u64) -> u64 {
    let h = Sha256::digest(format!("{id}:{chain}:{kind}:{unit}").as_bytes());
    u64::from_be_bytes(h[..8].try_into().unwrap())
}

/// Arcades sharing a chain (announced "shared" within the last hour), us included.
pub fn members(node: &Node, chain: &str) -> Vec<String> {
    let cutoff = arcade_app::now().saturating_sub(3600);
    let mut v: BTreeSet<String> = node
        .holds
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, (t, c))| *t >= cutoff && c[chain]["mode"] == "shared")
        .map(|(id, _)| id.clone())
        .collect();
    v.insert(me(node));
    v.into_iter().collect()
}

/// Places of the arcades sharing a chain (ours included, chosen on first need and kept).
pub fn places(node: &Node, chain: &str) -> Vec<Place> {
    let cutoff = arcade_app::now().saturating_sub(3600);
    let mine = me(node);
    let mut v: Vec<Place> = node
        .holds
        .lock()
        .unwrap()
        .iter()
        .filter(|(id, (t, c))| *t >= cutoff && **id != mine && signed(c) && c[chain]["mode"] == "shared")
        .filter_map(|(id, (_, c))| Some((id.clone(), c[chain]["lane"].as_u64()? as usize, c[chain]["pos"].as_f64()?)))
        .collect();
    let key = format!("place:{chain}");
    let ours: Option<(usize, f64)> = node.app.store.read(|r| r.get(arcade_app::META, key.as_bytes())).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok());
    let ours = ours.unwrap_or_else(|| {
        let p = choose_place(&v);
        let _ = node.app.store.write(|w| w.put(arcade_app::META, key.as_bytes(), &serde_json::to_vec(&p).unwrap()));
        let _ = node.app.event("shares", &format!("{chain}: joined lane {} at {:.1}% of the history line", ["A", "B", "C", "D", "E"].get(p.0).unwrap_or(&"?"), p.1 * 100.0));
        p
    });
    // Two arcades that joined at the same moment can pick the same spot: the lower node id
    // keeps it and the other joins again, knowing about it now.
    let clash = v.iter().any(|o| o.1 == ours.0 && circ(o.2, ours.1) < 0.002 && o.0 < mine);
    let ours = if clash {
        let p = choose_place(&v);
        let _ = node.app.store.write(|w| w.put(arcade_app::META, key.as_bytes(), &serde_json::to_vec(&p).unwrap()));
        let _ = node.app.event("shares", &format!("{chain}: another arcade joined at the same spot; moved to lane {} at {:.1}%", ["A", "B", "C", "D", "E"].get(p.0).unwrap_or(&"?"), p.1 * 100.0));
        p
    } else {
        ours
    };
    v.push((mine, ours.0, ours.1));
    v
}

/// Our place on a shared chain, if chosen.
pub fn my_place(node: &Node, chain: &str) -> Option<(usize, f64)> {
    node.app.store.read(|r| r.get(arcade_app::META, format!("place:{chain}").as_bytes())).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok())
}


/// An arcade's place in the lanes: (node id, lane, position in [0, 1)).
pub type Place = (String, usize, f64);

fn circ(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(1.0);
    d.min(1.0 - d)
}

/// Who holds range `r` of `total`: in each lane, the arcade whose position is nearest (on the
/// circle) to the range's middle, i.e. whose stretch (halfway to each neighbour) contains it.
pub fn lane_holders(places: &[Place], r: u32, total: u32) -> Vec<String> {
    if total == 0 {
        return places.iter().map(|p| p.0.clone()).collect();
    }
    let x = (r as f64 + 0.5) / total as f64;
    let mut out = Vec::new();
    for lane in 0..lanes() {
        let best = places
            .iter()
            .filter(|p| p.1 == lane)
            .min_by(|a, b| circ(a.2, x).partial_cmp(&circ(b.2, x)).unwrap().then(a.0.cmp(&b.0)));
        if let Some(b) = best {
            out.push(b.0.clone());
        }
    }
    out
}

/// Edges (stretch boundaries) of one lane: halfway between neighbouring positions.
fn edges(places: &[Place], lane: usize) -> Vec<f64> {
    let mut ps: Vec<f64> = places.iter().filter(|p| p.1 == lane).map(|p| p.2).collect();
    ps.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if ps.len() < 2 {
        return vec![];
    }
    (0..ps.len()).map(|i| {
        let (a, b) = (ps[i], if i + 1 < ps.len() { ps[i + 1] } else { ps[0] + 1.0 });
        ((a + b) / 2.0).rem_euclid(1.0)
    }).collect()
}

pub fn lanes() -> usize {
    copies()
}

/// Where a newcomer goes: the lane with the fewest arcades, in the middle of its longest
/// stretch (an empty lane starts at lane/lanes, the offset marker), nudged off other lanes' edges.
pub fn choose_place(others: &[Place]) -> (usize, f64) {
    let n = lanes();
    let lane = (0..n).min_by_key(|l| (others.iter().filter(|p| p.1 == *l).count(), *l)).unwrap();
    let mut ps: Vec<f64> = others.iter().filter(|p| p.1 == lane).map(|p| p.2).collect();
    ps.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if ps.is_empty() {
        return (lane, lane as f64 / n as f64);
    }
    // Longest gap between neighbouring positions (around the circle).
    let mut best = (0.0f64, 0.0f64);
    for i in 0..ps.len() {
        let a = ps[i];
        let b = if i + 1 < ps.len() { ps[i + 1] } else { ps[0] + 1.0 };
        if b - a > best.1 {
            best = (a, b - a);
        }
    }
    let mut pos = (best.0 + best.1 / 2.0).rem_euclid(1.0);
    // Our edges will sit halfway to our neighbours; keep them off the other lanes' edges.
    let theirs: Vec<f64> = (0..n).filter(|l| *l != lane).flat_map(|l| edges(others, l)).collect();
    let too_close = |p: f64| {
        let mine = [(best.0 + p) / 2.0, (p + best.0 + best.1) / 2.0];
        mine.iter().any(|m| theirs.iter().any(|t| circ(m.rem_euclid(1.0), *t) < 0.01))
    };
    let mut tries = 0;
    while too_close(pos) && tries < 8 {
        pos = (pos + best.1 / 12.0).rem_euclid(1.0);
        tries += 1;
    }
    (lane, pos)
}

/// Ranges of shared history (before the kept recent blocks, in STEP-sized steps).
pub fn history_ranges(tip: u32) -> u32 {
    (tip.saturating_sub(KEEP_RECENT) / STEP * STEP) / RANGE
}

fn holds_unit(v: &Value, kind: &str, unit: u64) -> bool {
    match &v[kind] {
        Value::String(s) if s == "all" => true,
        Value::Array(a) if kind == "blocks" => a.iter().any(|r| r[0].as_u64().is_some_and(|f| f <= unit) && r[1].as_u64().is_some_and(|t| unit <= t)),
        Value::Array(a) => a.iter().any(|g| g.as_u64() == Some(unit)),
        _ => false,
    }
}

/// Whether an arcade announcing `v` for a chain keeps all of block range `r`: it names the range, and its copy reaches past
/// its end. An arcade says "all" while its copy is still coming in, and one that borrows a chain or keeps its headers only
/// (light) holds no blocks, whatever it says.
fn holds_range(v: &Value, r: u64) -> bool {
    holds_unit(v, "blocks", r)
        && !matches!(v["mode"].as_str(), Some("borrowed" | "light"))
        && v["h"].as_u64().is_some_and(|h| h.saturating_add(1) >= r.saturating_add(1).saturating_mul(RANGE as u64))
}

/// Whether a kept hold came signed by its arcade (see on_hold); only those decide what we drop.
fn signed(c: &Value) -> bool {
    c["_unsigned"] != true
}

/// The host an arcade's mesh link comes from, or came from (its offer's address, which is only
/// ever taken from a link of its own), as crate::refill::host_group. None for an arcade only
/// heard of through others: what it says about itself is all there is.
pub fn holder_host(node: &Node, id: &str) -> Option<String> {
    let linked = node.links.lock().unwrap().values().find(|l| l.node_id == id).map(|l| l.addr.clone());
    let addr = linked.or_else(|| node.offers.lock().unwrap().get(id).map(|o| o.addr.clone()));
    addr.map(|a| crate::refill::host_group(&a)).filter(|h| !h.is_empty())
}

/// Other arcades whose signed holds count towards range `r` being held enough elsewhere:
/// those owning it in the lanes (their own copy is never dropped), or keeping everything (Full).
/// Counted by host (holder_host), not by node id: ids made up on one machine count once, and a
/// holder with no known host doesn't count, so they can't make this arcade drop blocks.
fn counted_holders(node: &Node, chain: &str, r: u32, owners: &[String]) -> usize {
    let ids = holders(node, chain, "blocks", r as u64);
    let ids: Vec<String> = {
        let holds = node.holds.lock().unwrap();
        ids.into_iter().filter(|id| holds.get(id).is_some_and(|(_, c)| signed(c) && (owners.contains(id) || c[chain]["mode"] != "shared"))).collect()
    };
    ids.iter().filter_map(|id| holder_host(node, id)).collect::<BTreeSet<String>>().len()
}

/// Other arcades announcing they hold `unit` of `kind` on a chain: their node ids. (A range of blocks: see [`holds_range`].)
pub fn holders(node: &Node, chain: &str, kind: &str, unit: u64) -> Vec<String> {
    let cutoff = arcade_app::now().saturating_sub(3600);
    node.holds
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, (t, c))| *t >= cutoff && if kind == "blocks" { holds_range(&c[chain], unit) } else { holds_unit(&c[chain], kind, unit) })
        .map(|(id, _)| id.clone())
        .collect()
}

// ---------------- what we hold ----------------

/// The groups of `kind` ("ord", "tok") this arcade keeps of a chain on Shared storage; None when it keeps them all.
pub fn own_groups(node: &Node, p: &ChainParams, kind: &str) -> Option<Vec<u8>> {
    if node.mode_of(p.key).unwrap_or_default() != "shared" {
        return None;
    }
    let share = node.share_of(p.key);
    share[kind].as_array().map(|a| a.iter().filter_map(|g| g.as_u64().map(|g| g as u8)).collect())
}

/// A question asked of the arcades holding the groups of `kind` this arcade doesn't keep (Shared storage), each
/// arcade once, until every such group is covered (as their announcements say) or `most` arcades were asked.
/// (answer, arcade). Empty when this arcade keeps every group.
pub fn ask_covering(node: &Node, p: &ChainParams, kind: &str, most: usize, q: Value) -> Vec<(Value, String)> {
    let Some(mine) = own_groups(node, p, kind) else { return Vec::new() };
    let mut missing: Vec<u8> = (0..arcade_ledger::ord::GROUPS as u8).filter(|g| !mine.contains(g)).collect();
    let mut out = Vec::new();
    let mut asked = std::collections::HashSet::new();
    while let Some(&g) = missing.first() {
        let mut answered = false;
        for id in holders(node, p.net, kind, g as u64) {
            if asked.len() >= most {
                return out;
            }
            if !asked.insert(id.clone()) {
                continue;
            }
            let Some(addr) = addr_of(node, &id) else { continue };
            let Ok((r, _)) = ask(node, &addr, q.clone()) else { continue };
            let held = node.holds.lock().unwrap().get(&id).map(|(_, c)| c[p.net].clone()).unwrap_or(Value::Null);
            missing.retain(|x| !holds_unit(&held, kind, *x as u64));
            out.push((r, id));
            answered = true;
            break;
        }
        if !answered {
            missing.retain(|x| *x != g);
        }
    }
    out
}

/// An owner's token balances in the tick groups this arcade doesn't keep (Shared storage): asked of the arcades
/// holding them, at most `most` arcades. (tick, overall, transferable, from arcade).
pub fn foreign_balances(node: &Node, p: &ChainParams, owner: &str, most: usize) -> Vec<(String, String, String, String)> {
    let Some(mine) = own_groups(node, p, "tok") else { return Vec::new() };
    let mut out: Vec<(String, String, String, String)> = Vec::new();
    // Asked by the rows' own name of the owner, so an arcade that doesn't turn an address into it answers too.
    let owner = arcade_ledger::tokens::owner_of(p, owner);
    for (r, id) in ask_covering(node, p, "tok", most, json!({"net": p.net, "what": "bal", "arg": owner})) {
        for t in r["tokens"].as_array().into_iter().flatten() {
            let tick = t["tick"].as_str().unwrap_or("");
            if mine.contains(&arcade_ledger::tokens::tick_group(tick)) || out.iter().any(|x| x.0 == tick) {
                continue;
            }
            out.push((tick.to_string(), t["overall"].as_str().unwrap_or("0").to_string(), t["transferable"].as_str().unwrap_or("0").to_string(), id.clone()));
        }
    }
    out
}

fn pruned_key(chain: &str) -> Vec<u8> {
    format!("pruned:{chain}").into_bytes()
}

/// Block ranges whose bodies we dropped.
pub fn pruned(node: &Node, chain: &str) -> BTreeSet<u32> {
    node.app
        .store
        .read(|r| r.get(arcade_app::META, &pruned_key(chain)))
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default()
}

fn set_pruned(node: &Node, chain: &str, s: &BTreeSet<u32>) {
    let _ = node.app.store.write(|w| w.put(arcade_app::META, &pruned_key(chain), &serde_json::to_vec(s).unwrap()));
}

fn runs(held: impl Iterator<Item = u32>) -> Vec<[u32; 2]> {
    let mut out: Vec<[u32; 2]> = Vec::new();
    for r in held {
        match out.last_mut() {
            Some(x) if x[1] + 1 == r => x[1] = r,
            _ => out.push([r, r]),
        }
    }
    out
}

/// Our "sh hold" announcement.
/// An arcade's holds are passed on at most once in this long (each is still kept when newer). Arcades before
/// 2026-12-09 made a fresh hold for each of their links every two minutes, and every arcade passed each one to all its
/// links: with ~20 links each, ~17 KB holds (the blob bloom) crossed every link a few times a second, ~35 KB/s per
/// link for nothing new (node 2, measured). Holds are renewed every two minutes and forgotten after HOLD_AGE.
const RELAY_HOLD_EVERY: Duration = Duration::from_secs(60);

/// Whether arcade `origin`'s hold may be passed on now; `mark`: note that it was.
fn relay_due(me: &str, origin: &str, mark: bool) -> bool {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<String, Instant>>> = std::sync::Mutex::new(None);
    let mut g = LAST.lock().unwrap();
    let m = g.get_or_insert_with(Default::default);
    let now = Instant::now();
    // (Per arcade of this process: tests run several.)
    let k = format!("{me}:{origin}");
    if !mark {
        return !m.get(&k).is_some_and(|t| now.duration_since(*t) < RELAY_HOLD_EVERY);
    }
    if m.len() >= HOLDS_MAX * 2 {
        m.retain(|_, t| now.duration_since(*t) < RELAY_HOLD_EVERY);
    }
    m.insert(k, now);
    true
}

/// The hold a link sends (at link-up and every two minutes): one per arcade for HOLD_REUSE, the same for every link
/// (same `at`, same signature), so the mesh passes on one hold of this arcade, not one per link (see RELAY_HOLD_EVERY).
pub fn hold_for_links(node: &Node) -> Frame {
    const HOLD_REUSE: Duration = Duration::from_secs(100);
    static C: std::sync::Mutex<Option<std::collections::HashMap<String, (Instant, Frame)>>> = std::sync::Mutex::new(None);
    let id = node.id_hex();
    if let Some((t, f)) = C.lock().unwrap().get_or_insert_with(Default::default).get(&id) {
        if t.elapsed() < HOLD_REUSE {
            return f.clone();
        }
    }
    let f = hold_frame(node);
    C.lock().unwrap().get_or_insert_with(Default::default).insert(id, (Instant::now(), f.clone()));
    f
}

pub fn hold_frame(node: &Node) -> Frame {
    hold_frame_as(node, crate::homeinst::installed())
}

/// [`hold_frame`], told whether the home chain (Pepecoin testnet, `node.params`) is installed here (crate::homeinst).
fn hold_frame_as(node: &Node, home_installed: bool) -> Frame {
    let mut chains = Map::new();
    let home = node.params;
    let tip = |p: &ChainParams| node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height).unwrap_or(0);
    // Borrowed (a new arcade, Martin 2026-11-18): none of its blocks are here, so it isn't announced as held. Before
    // this, every new arcade said `{"mode": "full", "h": 0, "blocks": "all"}` for it: counted as a Full holder of every
    // range (counted_holders, so a Shared arcade could drop blocks no one keeps), asked for its blocks, and shown on the
    // mesh map as keeping the chain. Nor its operator's faucet on it: that pays only from a copy of its own
    // (crate::opfaucet::hold_part).
    let mut all: Vec<&'static ChainParams> = Vec::new();
    if home_installed {
        all.push(home);
    }
    all.extend(node.extra.lock().unwrap().values().map(|r| r.params));
    for p in all {
        let h = tip(p);
        // The indexes this arcade answers Explorer questions from (V1.0 mesh explorer): not one still being built.
        let ix: Vec<String> = if p.chain_no == home.chain_no {
            crate::chains::home_indexes(node)
        } else {
            node.extra.lock().unwrap().get(p.key).map(|r| r.indexes.clone()).unwrap_or_default()
        };
        // A copy with no blocks yet keeps none (even the indexes with no height of their own).
        let ix: Vec<String> = if h == 0 { Vec::new() } else { ix.into_iter().filter(|i| crate::chains::index_building(node, p, i).is_none()).collect() };
        // ("hdplay" too, where HDPlay is kept here whole: crate::hdplayset.)
        let ix = crate::hdplayset::announce(node, p, ix);
        let mode = node.mode_of(p.key).unwrap_or_default();
        let v = if mode == "shared" {
            let gone = pruned(node, p.net);
            let held = runs((0..=h / RANGE).filter(|x| !gone.contains(x)));
            let share = node.share_of(p.key);
            let g = |k: &str| if share[k].is_array() { share[k].clone() } else { json!("all") };
            let (lane, pos) = match my_place(node, p.net) { Some((l, x)) => (json!(l), json!(x)), None => (Value::Null, Value::Null) };
            json!({"mode": "shared", "h": h, "blocks": held, "ord": g("ord"), "tok": g("tok"), "lane": lane, "pos": pos, "ix": ix})
        } else {
            json!({"mode": mode, "h": h, "blocks": "all", "ord": "all", "tok": "all", "ix": ix})
        };
        // What connecting the chain here found against its rules not switched on (evidence for
        // switching them on; chains.rule_reports gathers the mesh's).
        let mut v = v;
        // Its measured size here (crate::sizes::hold_part): what explorer.arc_nodes shows for arcades not linked to us.
        if let Some(sz) = crate::sizes::hold_part(node, p.net) {
            v["sz"] = sz;
        }
        // Its operator's faucet on this chain, while it can pay a claim (crate::opfaucet).
        if let Some(fc) = crate::opfaucet::hold_part(node, p) {
            v["fc"] = fc;
        }
        if let Some(w) = node.chain.rule_watch(p.chain_no).ok().flatten() {
            v["rw"] = crate::rulecheck::watch_json(&w);
        }
        chains.insert(p.net.into(), v);
    }
    // The ARCADE chain this arcade runs (its own service, not among the installed coins): every arcade running it keeps
    // its whole chain and its ledger, posts, messages and profiles (crate::lentrows reads them from such holders).
    if let (Some(p), Some(h)) = (crate::arcsvc::defined().filter(|p| crate::arcsvc::runs(p)), crate::arcsvc::height()) {
        if !chains.contains_key(p.net) {
            // (And its Addresses index when it keeps one: tx.activity for arcades that only borrow the chain.)
            let mut ix = vec!["ledger", "messages", "profiles"];
            if node.chain.addresses_on(p.chain_no).unwrap_or(false) {
                ix.push("addresses");
            }
            // (And which blobs it holds, the segments it keeps and its room: crate::fogstore.)
            chains.insert(p.net.into(), json!({"mode": "full", "h": h, "blocks": "all", "ord": "all", "tok": "all", "ix": ix, "fog": crate::fogstore::announce(node)}));
        }
    }
    // o/at/sig: whose hold this is and when, signed, so it can be passed on across the mesh
    // (on_hold).
    let mut h = json!({"t": "sh", "op": "hold", "chains": chains, "o": node.id_hex(), "at": arcade_app::now()});
    arcade_mesh::canon::sign_json(&node.identity, &mut h, &["sig"], b"");
    Frame::new(h)
}

/// Groups to keep when a chain is installed in shared mode: the least-held first, until we
/// carry our part (COPIES * 64 / sharing arcades), or all of them while few arcades share.
pub fn choose_groups(node: &Node, chain: &str, kind: &str) -> Value {
    let m = members(node, chain);
    let n = copies();
    if m.len() <= n {
        return json!("all");
    }
    let want = ((n * GROUPS as usize) + m.len() - 1) / m.len();
    let mine = me(node);
    let mut g: Vec<(usize, std::cmp::Reverse<u64>, u8)> =
        (0..GROUPS).map(|x| (holders(node, chain, kind, x as u64).len(), std::cmp::Reverse(score(&mine, chain, kind, x as u64)), x)).collect();
    g.sort();
    let mut pick: Vec<u8> = g.iter().take(want).map(|x| x.2).collect();
    pick.sort();
    json!(pick)
}

pub fn groups_of(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::Array(a) => Some(a.iter().filter_map(|x| x.as_u64().map(|g| g as u8)).collect()),
        _ => None, // "all"
    }
}


// ---------------- fetching blocks we don't hold ----------------

/// Whether arcade `id` may hold the blocks around height `h`: it announced holding their range,
/// or it doesn't share the chain (an arcade not sharing holds all), or it announced nothing.
pub fn may_hold_blocks(node: &Node, p: &ChainParams, id: &str, h: u32) -> bool {
    node.holds.lock().unwrap().get(id).map(|(_, c)| holds_unit(&c[p.net], "blocks", (h / RANGE) as u64) || c[p.net].is_null()).unwrap_or(true)
}

/// Blocks by hash for a chain: from arcades that hold them, else the coin's P2P network.
/// Every block is checked against the header we already have.
pub fn fetch_blocks(node: &Node, p: &'static ChainParams, hashes: &[Hash256]) -> Result<Vec<Block>, String> {
    Ok(fetch_checked(node, p, hashes)?.into_iter().map(|(_, b)| b).collect())
}

/// [`fetch_blocks`], each block's bytes as they came beside it (checked the same way).
pub fn fetch_raw_blocks(node: &Node, p: &'static ChainParams, hashes: &[Hash256]) -> Result<Vec<Vec<u8>>, String> {
    Ok(fetch_checked(node, p, hashes)?.into_iter().map(|(raw, _)| raw).collect())
}

fn fetch_checked(node: &Node, p: &'static ChainParams, hashes: &[Hash256]) -> Result<Vec<(Vec<u8>, Block)>, String> {
    let check = |raws: Vec<Vec<u8>>| -> Result<Vec<(Vec<u8>, Block)>, String> {
        let mut out = Vec::new();
        for (raw, want) in raws.into_iter().zip(hashes) {
            let b = Block::parse_with(&raw, &p.format).map_err(|e| e.to_string())?;
            if b.id != *want || b.computed_merkle_root() != b.header.merkle_root {
                return Err(format!("block {want} did not check out"));
            }
            out.push((raw, b));
        }
        if out.len() != hashes.len() {
            return Err("missing blocks".into());
        }
        Ok(out)
    };
    use arcade_chaindb::sync::BlockSource;
    let from_arcades = |last_err: &mut String| -> Option<Vec<(Vec<u8>, Block)>> {
        for (id, addr, kind, _) in node.offers_for(p.net) {
            // Only arcades that announce holding these blocks (any arcade not sharing holds all).
            let h0 = node.chain.header(p.chain_no, &hashes[0]).ok().flatten().map(|r| r.height).unwrap_or(0);
            if !may_hold_blocks(node, p, &id, h0) {
                continue;
            }
            let got = match kind {
                "bk" => crate::meshsource::MeshSource::dial_chain(node, &addr, p).and_then(|mut s| s.get_blocks(hashes)),
                _ => crate::crsource::CoreShareSource::dial(node, &addr, p).and_then(|mut s| s.get_blocks(hashes)),
            };
            match got.and_then(check) {
                Ok(b) => return Some(b),
                Err(e) => *last_err = e,
            }
        }
        None
    };
    let from_peers = |last_err: &mut String| -> Option<Vec<(Vec<u8>, Block)>> {
        for a in node.coin_candidates(p).iter().take(6) {
            if let Ok(mut peer) = arcade_chain::p2p::Peer::connect(p, a, Duration::from_secs(15)) {
                match peer.get_blocks(hashes).map_err(|e| e.to_string()).and_then(check) {
                    Ok(b) => return Some(b),
                    Err(e) => *last_err = e,
                }
            }
        }
        None
    };
    let mut last_err = String::from("no source");
    // A chain on the operator's own Core only (crate::localcore): that Core (its one coin peer) first.
    let got = if crate::localcore::only(node, p.net) {
        from_peers(&mut last_err).or_else(|| from_arcades(&mut last_err))
    } else {
        from_arcades(&mut last_err).or_else(|| from_peers(&mut last_err))
    };
    if let Some(b) = got {
        return Ok(b);
    }
    Err(format!("could not fetch blocks for {}: {last_err}", p.name))
}

/// One pass of keeping our share right on a shared chain: drop ranges others hold enough
/// of, fetch back ranges assigned to us. Does at most a few ranges per pass.
pub fn balance(node: &Node, p: &'static ChainParams) -> Result<String, String> {
    let c = p.chain_no;
    let Some(tip) = node.chain.tip(c).map_err(|e| e.to_string())? else { return Ok(String::new()) };
    // Hear from the others first, so a newcomer's place is chosen knowing the lanes.
    if my_place(node, p.net).is_none() && node.holds.lock().unwrap().is_empty() {
        return Ok("waiting to hear which arcades share this chain".into());
    }
    let pl = places(node, p.net);
    let m: Vec<String> = pl.iter().map(|x| x.0.clone()).collect();
    let mut gone = pruned(node, p.net);
    let mut work = 0;
    let last_full = history_ranges(tip.height); // ranges before this are shared out; the rest everyone keeps
    let mine_id = me(node);
    // Never drop blocks an index on this chain hasn't walked yet: indexes need every block.
    let walked = node
        .chain
        .indexers_for(c)
        .iter()
        .map(|ix| node.chain.indexed_to(c, ix).ok().flatten().unwrap_or(0))
        .min()
        .unwrap_or(tip.height);
    // Work outward from our position: a newcomer fills from the middle of its stretch.
    let my_pos = my_place(node, p.net).map(|x| x.1).unwrap_or(0.0);
    let mut order: Vec<u32> = (0..last_full).collect();
    order.sort_by(|a, b| {
        let d = |r: &u32| circ((*r as f64 + 0.5) / last_full.max(1) as f64, my_pos);
        d(a).partial_cmp(&d(b)).unwrap()
    });
    for r in order {
        if work >= std::env::var("ARCADE_SHARE_WORK").ok().and_then(|v| v.parse().ok()).unwrap_or(2) {
            break;
        }
        let owners = lane_holders(&pl, r, last_full);
        let mine = owners.contains(&mine_id);
        // Count only holders that own the range in the lanes or keep everything (Full), one per
        // host; a stale announcement from another sharer, or an unsigned one, doesn't count.
        let others = counted_holders(node, p.net, r, &owners);
        let (from, to) = (r * RANGE, (r + 1) * RANGE - 1);
        if !mine && !gone.contains(&r) && others >= copies() && to <= walked {
            let mut bs = Vec::with_capacity(RANGE as usize);
            for h in from..=to {
                if let Some(hash) = node.chain.hash_at(c, h).map_err(|e| e.to_string())? {
                    if let Some(rec) = node.chain.header(c, &hash).map_err(|e| e.to_string())? {
                        bs.push(rec.b);
                    }
                }
            }
            // Short commits (crate::arcseg::prune_gently); a stop midway leaves the range for the next pass.
            let (freed, all) = crate::arcseg::prune_gently(node, p, &bs);
            if !all {
                return Ok("stopping: pruning left for the next pass".into());
            }
            gone.insert(r);
            set_pruned(node, p.net, &gone);
            let _ = node.app.event("shares", &format!("{}: blocks {from}-{to} are held by other arcades on {others} hosts; dropped them here ({:.1} MB)", p.name, freed as f64 / 1e6));
            work += 1;
        } else if mine && gone.contains(&r) {
            let mut h = from;
            while h <= to {
                let mut want: Vec<(u32, Hash256)> = Vec::new();
                while h <= to && want.len() < 50 {
                    if let Some(hash) = node.chain.hash_at(c, h).map_err(|e| e.to_string())? {
                        let b = node.chain.header(c, &hash).map_err(|e| e.to_string())?.map(|r| r.b).unwrap_or(0);
                        if b != 0 && node.chain.is_block_pruned(c, b).map_err(|e| e.to_string())? {
                            want.push((b, hash));
                        }
                    }
                    h += 1;
                }
                if want.is_empty() {
                    continue;
                }
                let hashes: Vec<Hash256> = want.iter().map(|x| x.1).collect();
                let blocks = fetch_blocks(node, p, &hashes)?;
                for ((b, _), blk) in want.iter().zip(blocks.iter()) {
                    node.chain.restore_block(p, *b, blk).map_err(|e| e.to_string())?;
                }
            }
            gone.remove(&r);
            set_pruned(node, p.net, &gone);
            let _ = node.app.event("shares", &format!("{}: blocks {from}-{to} are ours to hold; fetched them back", p.name));
            work += 1;
        }
    }
    // Blocks fetched back for an index walk: drop them again once every index is past them.
    let mut back = restored(node, p.net);
    let before = back.len();
    let (again, keep): (Vec<u32>, Vec<u32>) = back.iter().partition(|b| {
        node.chain.block_at(p, **b).ok().flatten().is_some_and(|(_, h, _)| h <= walked && gone.contains(&(h / RANGE)))
    });
    if !again.is_empty() {
        node.chain.prune_blocks(p, &again).map_err(|e| e.to_string())?;
        back = keep.into_iter().collect();
        set_restored(node, p.net, &back);
    }
    if before != back.len() {
        let _ = node.app.event("shares", &format!("{}: dropped {} blocks again that an index walk had fetched", p.name, before - back.len()));
    }
    let total = tip.height / RANGE + 1;
    let lane = my_place(node, p.net).map(|(l, x)| format!(" · lane {} at {:.0}%", ["A", "B", "C", "D", "E"].get(l).unwrap_or(&"?"), x * 100.0)).unwrap_or_default();
    Ok(format!("holding {} of {} block ranges{lane} · {} arcade{} sharing", total as usize - gone.len(), total, m.len(), if m.len() == 1 { "" } else { "s" }))
}

fn restored(node: &Node, chain: &str) -> BTreeSet<u32> {
    node.app.store.read(|r| r.get(arcade_app::META, format!("restored:{chain}").as_bytes())).ok().flatten()
        .and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn set_restored(node: &Node, chain: &str, s: &BTreeSet<u32>) {
    let _ = node.app.store.write(|w| w.put(arcade_app::META, format!("restored:{chain}").as_bytes(), &serde_json::to_vec(s).unwrap()));
}

/// Before an index walks `max` more blocks on a chain: fetch back any block it needs that
/// this arcade dropped (from the arcades holding it; checked against our headers).
pub fn prepare_backfill(node: &Node, p: &'static ChainParams, name: &str, max: u32) -> Result<(), String> {
    // Nothing dropped here yet: every block is local, nothing to check.
    if pruned(node, p.net).is_empty() {
        return Ok(());
    }
    for _ in 0..50 {
        let need = node.chain.backfill_missing(p, name, max).map_err(|e| e.to_string())?;
        if need.is_empty() {
            return Ok(());
        }
        let mut hashes = Vec::new();
        for b in &need {
            let (h, _, _) = node.chain.block_at(p, *b).map_err(|e| e.to_string())?.ok_or("block missing")?;
            hashes.push(p.block_id(&h));
        }
        let mut back = restored(node, p.net);
        let t = std::time::Instant::now();
        // One link per block range (each range has its own holders).
        let mut by_range: std::collections::BTreeMap<u32, (Vec<u32>, Vec<Hash256>)> = Default::default();
        for (b, h) in need.iter().zip(hashes.iter()) {
            let ht = node.chain.header(p.chain_no, h).map_err(|e| e.to_string())?.map(|r| r.height).unwrap_or(0);
            let e = by_range.entry(ht / RANGE).or_default();
            e.0.push(*b);
            e.1.push(*h);
        }
        for (_, (bs, hs)) in by_range {
            let blocks = fetch_blocks(node, p, &hs)?;
            for (b, blk) in bs.iter().zip(blocks.iter()) {
                node.chain.restore_block(p, *b, blk).map_err(|e| e.to_string())?;
                back.insert(*b);
            }
        }
        set_restored(node, p.net, &back);
        let _ = node.app.event("shares", &format!("{}: fetched {} blocks other arcades hold for the {name} walk ({:.1}s)", p.name, need.len(), t.elapsed().as_secs_f64()));
    }
    Ok(())
}

// ---------------- asking other arcades ----------------

/// A V1.0 arcade's answer to one question about a chain.
/// Addresses whose dial failed in the last 5 minutes.
fn dial_fails() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, Instant>> {
    static F: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Instant>>> = std::sync::OnceLock::new();
    F.get_or_init(Default::default).lock().unwrap()
}

fn dial_failed_lately(addr: &str) -> bool {
    dial_fails().get(addr).is_some_and(|t| t.elapsed() < Duration::from_secs(300))
}

fn note_dial_failed(addr: &str) {
    let mut f = dial_fails();
    f.retain(|_, t| t.elapsed() < Duration::from_secs(300));
    f.insert(addr.to_string(), Instant::now());
}

fn ask(node: &Node, addr: &str, q: Value) -> Result<(Value, Vec<u8>), String> {
    ask_with(node, addr, q, Duration::from_secs(20))
}

fn ask_with(node: &Node, addr: &str, q: Value, dial: Duration) -> Result<(Value, Vec<u8>), String> {
    let mut link = Link::dial_asking(addr, crate::meshsvc::NET, &node.identity, node.mesh_port, dial)?;
    let mut q = q;
    q["t"] = json!("sh");
    q["op"] = json!("q");
    q["id"] = json!(1);
    link.send(&Frame::new(q)).map_err(|e| e.to_string())?;
    let (mut seq, mut big) = (0u64, Vec::new());
    for _ in 0..2000 {
        let f = link.recv().map_err(|e| e.to_string())?;
        if f.kind() == "ping" {
            let _ = link.send(&Frame::pong(&f));
        } else if f.kind() == "sh" && f.head["op"] == "a" && f.head["id"] == 1 {
            if let Some(e) = f.head["err"].as_str() {
                return Err(e.to_string());
            }
            // A big answer comes as zlib JSON in slices (seq, end).
            if f.head["seq"].is_u64() {
                if f.head["seq"].as_u64() != Some(seq) || big.len() + f.blob.len() > 32 << 20 {
                    return Err("a broken answer".into());
                }
                seq += 1;
                big.extend_from_slice(&f.blob);
                if f.head["end"] != true {
                    continue;
                }
                let mut raw = Vec::new();
                std::io::Read::read_to_end(&mut std::io::Read::take(flate2::read::ZlibDecoder::new(&big[..]), 64 << 20), &mut raw).map_err(|e| e.to_string())?;
                return Ok((crate::jsonroom::read(&raw, ANSWER_ROOM)?, Vec::new()));
            }
            return Ok((f.head["result"].clone(), f.blob));
        }
    }
    Err("no answer".into())
}

fn addr_of(node: &Node, id: &str) -> Option<String> {
    node.offers.lock().unwrap().get(id).map(|o| o.addr.clone()).filter(|a| !a.is_empty())
}

/// One Explorer question to one holder, `id`: over its link when linked, else dialed. None when it
/// isn't asked (dialing it failed lately, or it has no address). For answers compared between
/// holders (crate::vouch), where each holder's own answer matters.
pub(crate) fn ask_explorer_at(node: &Node, p: &ChainParams, id: &str, cmd: &str, req: &Value) -> Option<Result<Value, String>> {
    let q = json!({"net": p.net, "what": "x", "arg": json!({"cmd": cmd, "req": req}).to_string()});
    if is_linked(node, id) {
        return Some(ask_linked(id, q));
    }
    let addr = addr_of(node, id).filter(|a| !dial_failed_lately(a))?;
    let r = ask_with(node, &addr, q, Duration::from_secs(4)).map(|(v, _)| v);
    if r.is_err() {
        note_dial_failed(&addr);
    }
    Some(r)
}

/// Ask the arcades holding `unit` of `kind` until one answers.
pub fn ask_holders(node: &Node, p: &ChainParams, kind: &str, unit: u64, what: &str, arg: &str) -> Result<(Value, String), String> {
    ask_holders_with(node, p, kind, unit, what, arg, json!({}))
}

/// [`ask_holders`] with more fields in the question (a page: `offset`, `n`). An arcade from
/// before a field was added leaves it out of its answer.
pub fn ask_holders_with(node: &Node, p: &ChainParams, kind: &str, unit: u64, what: &str, arg: &str, more: Value) -> Result<(Value, String), String> {
    if crate::handlegate::is_gated_question(what, arg) {
        crate::handlegate::check_local(node)?;
    }
    let mut last = format!("no arcade on the mesh holds that part of {} right now", p.name);
    let mut q = json!({"net": p.net, "what": what, "arg": arg});
    if let Value::Object(m) = more {
        for (k, v) in m {
            if !v.is_null() {
                q[k] = v;
            }
        }
    }
    for id in holders(node, p.net, kind, unit) {
        let Some(addr) = addr_of(node, &id) else { continue };
        match ask(node, &addr, q.clone()) {
            Ok((v, _)) => return Ok((v, id)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Answer another arcade's question (only from what we hold).
pub fn answer(node: &Node, link: &mut Link, h: &Value) -> Result<(), LinkError> {
    let id = h["id"].clone();
    let res: Result<Value, String> = (|| {
        let net = h["net"].as_str().unwrap_or("");
        // (The ARCADE chain isn't in by_net: its parameters are the running one's, by its key, which is its net.)
        let p = arcade_chain::params::by_net(net)
            .and_then(|q| node.chain_params(q.key))
            .or_else(|| crate::arcsvc::defined().filter(|p| p.net == net && crate::arcsvc::runs(p)))
            .ok_or("chain not here")?;
        let arg = h["arg"].as_str().unwrap_or("");
        // Index data only for arcades whose operator has a proven @handle (handlegate.rs).
        if crate::handlegate::is_gated_question(h["what"].as_str().unwrap_or(""), arg) && crate::handlegate::proven(&link.peer_id).is_none() {
            return Err(crate::handlegate::NEED.to_string());
        }
        match h["what"].as_str().unwrap_or("") {
            "insc" => {
                let v = arcade_ledger::ord::inscription(&node.chain, p, arg).ok_or("not held here")?;
                Ok(v)
            }
            "tick" => crate::explorer::handle(node, "explorer.token", &json!({"chain": p.key, "tick": arg, "local": true, "offset": h["offset"], "n": h["n"]})),
            // An owner's token balances, from the tick groups held here (an asker on Shared storage takes the
            // groups it lacks).
            "bal" => Ok(json!({
                "tokens": arcade_ledger::tokens::balances(&node.chain, p.chain_no, &arcade_ledger::tokens::owner_of(p, arg)).into_iter().map(|(t, o, tr)| json!({"tick": t, "overall": o, "transferable": tr})).collect::<Vec<_>>(),
                "groups": own_groups(node, p, "tok").map(|g| json!(g)).unwrap_or(json!("all")),
            })),
            // Another arcade's Explorer question (V1.0 mesh explorer): answered only from what
            // this arcade holds itself (never asked on), public explorer commands only.
            "x" => {
                let q: Value = serde_json::from_str(arg).map_err(|_| "bad question".to_string())?;
                let cmd = q["cmd"].as_str().unwrap_or("");
                if !crate::explorer::FORWARDABLE.contains(&cmd) {
                    return Err("not an explorer question".to_string());
                }
                let mut req = q["req"].clone();
                if !(req.is_object() || req.is_null()) {
                    return Err("bad question".to_string());
                }
                req["chain"] = json!(p.key);
                req["local"] = json!(true);
                crate::explorer::handle_for(node, cmd, &req, crate::explorer::To::Arcade)
            }
            // A DigiDollar market question (ddmarket.rs): this arcade's own orders and fills.
            "mk" => crate::ddmarket::answer(node, &link.peer_id, arg),
            // A login on this arcade's media relay for one of the asker's players (turnsvc.rs).
            // Lent per host of the asking link (node ids cost nothing to make).
            // A claim from this arcade's faucet for the asker's user (crate::opfaucet).
            "fc" => crate::opfaucet::answer(node, &link.peer_id, p, arg),
            "tu" => crate::turnsvc::answer_tu(&link.peer_id, &holder_host(node, &link.peer_id).unwrap_or_else(|| format!("node {}", link.peer_id)), arg),
            _ => Err("unknown question".to_string()),
        }
    })();
    match res {
        Ok(v) => {
            let text = v.to_string();
            if text.len() <= 40 * 1024 {
                return link.send(&Frame::new(json!({"t": "sh", "op": "a", "id": id, "result": v})));
            }
            // Big: zlib JSON in 60 KiB slices.
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
            std::io::Write::write_all(&mut z, text.as_bytes()).map_err(|e| LinkError::Io(e))?;
            let data = z.finish().map_err(LinkError::Io)?;
            let mut at = 0;
            let mut seq = 0u64;
            loop {
                let end = (at + 60 * 1024).min(data.len());
                let mut f = Frame::new(json!({"t": "sh", "op": "a", "id": id, "seq": seq, "end": end == data.len()}));
                f.blob = data[at..end].to_vec();
                link.send(&f)?;
                if end == data.len() {
                    return Ok(());
                }
                at = end;
                seq += 1;
            }
        }
        Err(e) => link.send(&Frame::new(json!({"t": "sh", "op": "a", "id": id, "err": e}))),
    }
}

/// Another arcade's hold announcement, from a link or passed on by one: kept under its
/// origin, and passed on once more when it is newer than what we had (so every arcade knows
/// which indexes each V1.0 arcade keeps, linked or not; the mesh explorer uses it). Only a
/// signed one is kept under another arcade's id or passed on; an unsigned one is the linked
/// arcade's own (`from`) or nothing, and is marked so it never counts towards dropping blocks.
pub fn on_hold(node: &Node, from: &str, h: &Value) {
    let Some(c) = h["chains"].as_object() else { return };
    let o = h["o"].as_str().filter(|o| crate::udpsvc::is_hex(o, 64));
    let signed = o.is_some() && arcade_mesh::canon::verify_json(h, &["sig"], "o", b"");
    let origin = match o {
        Some(o) if signed => o.to_string(),
        Some(o) if o != from => return, // someone else's, unsigned (or not by them)
        _ => from.to_string(),
    };
    if origin == node.id_hex() {
        return;
    }
    let at = h["at"].as_u64().unwrap_or(0);
    let now = arcade_app::now();
    if at > 0 {
        if at > now + 600 || at + 900 < now {
            return; // stale or from the future
        }
        let seen = node.holds.lock().unwrap().get(&origin).and_then(|(_, v)| v["_at"].as_u64()).unwrap_or(0);
        if at <= seen {
            return;
        }
        if signed && relay_due(&node.id_hex(), &origin, false) && node.mesh_outbox.lock().unwrap().push_from(h.clone(), Some(from)) {
            relay_due(&node.id_hex(), &origin, true);
        }
    }
    let mut clean = Map::new();
    let mut runs_left = HOLD_RUNS_ALL;
    for (k, v) in c.iter().take(32) {
        // (The ARCADE chain's networks too: they aren't in by_net, as their parameters are made at start, and without
        // them no arcade was ever known to hold ARCADE, so nothing could be read from one: crate::lentrows.)
        if arcade_chain::params::by_net(k).is_some() || arcade_chain::params::ARCADE_CHAINS.iter().any(|(_, n)| n == k) {
            let ix: Vec<Value> = v["ix"].as_array().map(|a| a.iter().take(16).filter(|x| x.as_str().is_some_and(|s| s.len() <= 16)).cloned().collect()).unwrap_or_default();
            // Only the fields read here, each in its form and size (anything else is dropped).
            let mode = v["mode"].as_str().filter(|m| m.len() <= 16);
            let lane = v["lane"].as_u64().filter(|l| *l < 16);
            let pos = v["pos"].as_f64().filter(|x| (0.0..1.0).contains(x));
            let blocks = clean_runs(&v["blocks"], &mut runs_left);
            let mut e = json!({"mode": mode, "h": v["h"].as_u64(), "blocks": blocks, "ord": clean_groups(&v["ord"]), "tok": clean_groups(&v["tok"]), "lane": lane, "pos": pos, "ix": ix});
            if let Some(rw) = crate::rulecheck::clean_watch(&v["rw"]) {
                e["rw"] = rw;
            }
            if let Some(fog) = crate::fogstore::clean(&v["fog"]) {
                e["fog"] = fog;
            }
            if let Some(sz) = crate::sizes::clean_hold(&v["sz"]) {
                e["sz"] = sz;
            }
            if let Some(fc) = crate::opfaucet::clean(&v["fc"]) {
                e["fc"] = fc;
            }
            clean.insert(k.clone(), e);
        }
    }
    if at > 0 {
        clean.insert("_at".into(), json!(at));
    }
    if !signed {
        clean.insert("_unsigned".into(), json!(true));
    }
    keep_hold(&mut node.holds.lock().unwrap(), &origin, from, Value::Object(clean), arcade_app::now());
}

/// A hold's block ranges as kept: "all", or up to HOLD_RUNS [from, to] runs (and no more than
/// `left` in all, which it takes from). Fewer runs only ever make an arcade look to hold less.
fn clean_runs(v: &Value, left: &mut usize) -> Value {
    match v {
        Value::String(s) if s == "all" => json!("all"),
        Value::Array(a) => {
            let runs: Vec<Value> = a
                .iter()
                .filter_map(|r| {
                    let (f, t) = (r[0].as_u64()?, r[1].as_u64()?);
                    (f <= t).then(|| json!([f, t]))
                })
                .take(HOLD_RUNS.min(*left))
                .collect();
            *left -= runs.len();
            Value::Array(runs)
        }
        _ => Value::Null,
    }
}

/// A hold's ord or token groups as kept: "all", or the group numbers (each once).
fn clean_groups(v: &Value) -> Value {
    match v {
        Value::String(s) if s == "all" => json!("all"),
        Value::Array(a) => json!(a.iter().filter_map(|g| g.as_u64().filter(|g| *g < GROUPS as u64)).collect::<BTreeSet<u64>>()),
        _ => Value::Null,
    }
}

/// Keep arcade `id`'s hold, noting the link it came over (`_via`). Holds not renewed within
/// HOLD_AGE go first. Then, while that link brought HOLDS_PER_LINK of them, or all links
/// HOLDS_MAX, the oldest hold from the link that brought the most makes way: holds made up
/// with new ids push out only each other, not those of the arcades linked here.
fn keep_hold(holds: &mut std::collections::BTreeMap<String, (u64, Value)>, id: &str, via: &str, mut v: Value, now: u64) {
    v["_via"] = json!(via);
    holds.retain(|_, (t, _)| t.saturating_add(HOLD_AGE) >= now);
    let via_of = |c: &Value| c["_via"].as_str().unwrap_or("").to_string();
    if !holds.get(id).is_some_and(|(_, c)| via_of(c) == via) {
        holds.remove(id);
        let oldest_via = |holds: &std::collections::BTreeMap<String, (u64, Value)>, link: &str| {
            holds.iter().filter(|(_, (_, c))| via_of(c) == link).min_by_key(|(_, (t, _))| *t).map(|(k, _)| k.clone())
        };
        while holds.values().filter(|(_, c)| via_of(c) == via).count() >= HOLDS_PER_LINK {
            let Some(k) = oldest_via(holds, via) else { break };
            holds.remove(&k);
        }
        while holds.len() >= HOLDS_MAX {
            let mut per: std::collections::BTreeMap<String, usize> = Default::default();
            for (_, c) in holds.values() {
                *per.entry(via_of(c)).or_default() += 1;
            }
            let Some(busiest) = per.into_iter().max_by_key(|(_, n)| *n).map(|(l, _)| l) else { break };
            let Some(k) = oldest_via(holds, &busiest) else { break };
            holds.remove(&k);
        }
    }
    holds.insert(id.to_string(), (now, v));
}

#[cfg(test)]
mod tests {
    /// A linked keeper that timed out goes last among the linked ones for SLOW_FOR, so the next ask goes elsewhere.
    #[test]
    fn a_keeper_that_timed_out_goes_last_for_a_while() {
        let (a, b) = ("aa11slowkeeper", "bb22otherkeeper");
        assert!(!super::slow_lately(a));
        super::note_slow(a);
        assert!(super::slow_lately(a) && !super::slow_lately(b));
        let mut v = vec![(a.to_string(), true), (b.to_string(), true)];
        v.sort_by_key(|(id, linked)| (!*linked, super::slow_lately(id)));
        assert_eq!(v[0].0, b);
        assert!(super::ask_linked_timeout_text().starts_with(super::NO_ANSWER));
    }

    use super::*;

    /// A lost block body on a chain that takes its blocks from the operator's own Core only: that Core is asked first,
    /// and no arcade when it sends it.
    #[test]
    fn a_lost_block_comes_from_the_own_core_first() {
        let t = crate::sitesvc::tests::setup();
        let (n, p) = (&t.node, t.p);
        let core = crate::localcore::tests::core_of(n, p);
        let (id, raw) = core.blocks[1].clone();
        let (addr, dials) = core.run(p);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let offer = crate::node::Offer { at: arcade_app::now(), addr: l.local_addr().unwrap().to_string(), bk: [(p.net.to_string(), 9)].into(), cr: Default::default() };
        n.offers.lock().unwrap().insert("ab".repeat(16), offer);
        assert_eq!(n.offers_for(p.net).len(), 1);
        crate::localcore::set(n, p, Some(crate::localcore::Local { addr, only: true, dir: None, since: 0 }));
        assert_eq!(fetch_raw_blocks(n, p, &[id]).unwrap(), vec![raw]);
        assert_eq!(dials.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(l.accept().is_err(), "the arcade was not dialed");
    }


    /// An index still being built is not announced as kept here, and its questions go to an arcade keeping it whole;
    /// once it follows the tip it is announced and answers here again.
    #[test]
    fn an_index_still_being_built_is_asked_elsewhere() {
        let t = crate::sitesvc::tests::setup();
        let (p, c, net) = (t.p, t.p.chain_no, t.p.net);
        t.node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", br#"["addresses","ord","names"]"#)).unwrap();
        t.node.chain.add_indexer(c, std::sync::Arc::new(arcade_ledger::ord::OrdIndexer::new(&[]))).unwrap();
        let tip = t.node.chain.tip(c).unwrap().unwrap().height;
        let ix = |n: &Node| hold_frame(n).head["chains"][net]["ix"].clone();
        t.node.chain.set_indexed_to(c, "ord.v1", Some(tip - 2)).unwrap();
        assert_eq!(crate::chains::index_building(&t.node, p, "names"), Some((Some(tip - 2), tip)));
        assert_eq!(ix(&t.node), json!(["addresses"]), "ord and its riders, being built, are not announced");
        // No arcade keeps it whole: it answers as far as it has read.
        assert!(crate::explorer::answered_here(&t.node, p, "ord").is_ok());
        // One does: asked there (the error an index not added gives).
        let now = arcade_app::now();
        let k = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let id = hex::encode(k.verifying_key().to_bytes());
        t.node.offers.lock().unwrap().insert(id.clone(), crate::node::Offer { at: now, addr: "198.51.100.9:8421".into(), ..Default::default() });
        let mut h = json!({"t": "sh", "op": "hold", "o": id, "at": now, "chains": {net: {"mode": "full", "h": tip, "blocks": "all", "ix": ["ord"]}}});
        arcade_mesh::canon::sign_json(&k, &mut h, &["sig"], b"");
        on_hold(&t.node, &"ab".repeat(32), &h);
        let e = crate::explorer::answered_here(&t.node, p, "ord").unwrap_err();
        assert!(crate::explorer::names_missing_index(&e) && crate::explorer::being_built(&e), "{e}");
        // It can't answer (unreachable here): this arcade's own reading, as far as it goes.
        assert!(crate::explorer::as_far_as_read(|| crate::explorer::answered_here(&t.node, p, "ord")).is_ok());
        assert!(crate::explorer::answered_here(&t.node, p, "ord").is_err(), "only inside as_far_as_read");
        let r = crate::explorer::handle(&t.node, "explorer.inscriptions", &json!({"chain": p.key}));
        assert!(r.is_ok(), "the Explorer answers from the index as far as it has read: {r:?}");
        // The overview (and an address) gather several indexes: ord's part is the mesh's while it is being built here.
        let s = crate::explorer::handle(&t.node, "explorer.summary", &json!({"chain": p.key, "local": true})).unwrap();
        assert!(!s["indexes"].as_array().unwrap().iter().any(|i| i == "ord"), "{}", s["indexes"]);
        assert!(s.get("latest").is_none(), "no part-built list of inscriptions");
        let s = crate::explorer::as_far_as_read(|| crate::explorer::handle(&t.node, "explorer.summary", &json!({"chain": p.key, "local": true}))).unwrap();
        assert!(s["indexes"].as_array().unwrap().iter().any(|i| i == "ord"), "as far as read, when the mesh can't");
        let r = crate::api::dispatch(&t.node, &json!({"cmd": "ord", "chain": p.key}));
        assert_eq!(r.map(|v| v["indexed_to"].clone()), Ok(json!(tip - 2)), "ord: answered here once the mesh could not");
        assert!(crate::explorer::answered_here(&t.node, p, "names").is_ok(), "names: no arcade keeps it whole");
        // Caught up: announced, answered here.
        t.node.chain.set_indexed_to(c, "ord.v1", Some(tip - 1)).unwrap();
        assert_eq!(crate::chains::index_building(&t.node, p, "ord"), None);
        assert_eq!(ix(&t.node), json!(["addresses", "ord", "names"]));
        assert!(crate::explorer::answered_here(&t.node, p, "ord").is_ok());
        // An index with no height of its own is never held back.
        assert_eq!(crate::chains::index_building(&t.node, p, "addresses"), None);
    }

    /// A copy with no blocks yet (just added, or paused before its first) doesn't tell the mesh it keeps indexes, and
    /// its indexes with a height count as still being built (asked of an arcade keeping them whole).
    #[test]
    fn a_copy_with_no_blocks_keeps_no_indexes() {
        let t = crate::sitesvc::tests::setup();
        let (p, c, net) = (t.p, t.p.chain_no, t.p.net);
        t.node.app.store.write(|w| w.put(arcade_app::META, b"home_indexes", br#"["addresses","ledger","ord"]"#)).unwrap();
        let ix = |n: &Node| hold_frame(n).head["chains"][net]["ix"].clone();
        let tip = t.node.chain.tip(c).unwrap().unwrap().height;
        // Ord not begun on a copy below its first inscription: nothing to answer from yet.
        assert_eq!(ix(&t.node), json!(["addresses"]));
        assert_eq!(crate::chains::index_building(&t.node, p, "ord").map(|b| b.0), Some(None));
        for name in ["ledger.v1", "ord.v1"] {
            t.node.chain.set_indexed_to(c, name, Some(tip)).unwrap();
        }
        assert_eq!(ix(&t.node), json!(["addresses", "ledger", "ord"]), "followed to the tip: all kept");
        while t.node.chain.tip(c).unwrap().unwrap().height > 0 {
            t.node.chain.disconnect_tip(c).unwrap();
        }
        assert_eq!(ix(&t.node), json!([]), "only its first block: none kept");
        // (Its rows had no undo records, as a copy's: they are dropped, not kept for blocks the chain has left.)
        assert_eq!(crate::chains::index_building(&t.node, p, "ledger"), Some((None, 0)));
        assert_eq!(crate::chains::index_building(&t.node, p, "addresses"), None, "no height of its own");
    }

    #[test]
    fn a_borrowed_home_chain_is_not_announced_as_held() {
        let t = crate::sitesvc::tests::setup();
        let net = t.node.params.net;
        assert_eq!(hold_frame_as(&t.node, true).head["chains"][net]["blocks"], json!("all"), "installed: held, every block");
        let f = hold_frame_as(&t.node, false).head;
        assert!(f["chains"][net].is_null(), "borrowed: not announced: {}", f["chains"]);
        assert!(arcade_mesh::canon::verify_json(&f, &["sig"], "o", b""), "still signed");
    }

    /// A range of blocks counts as kept elsewhere only by arcades whose copy covers it: not one still syncing,
    /// borrowing the chain or keeping its headers only, though it says "all".
    #[test]
    fn a_range_is_held_only_by_copies_that_reach_past_it() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        let hold = |seed: u8, c: Value| {
            let k = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
            let id = hex::encode(k.verifying_key().to_bytes());
            let now = arcade_app::now();
            t.node.offers.lock().unwrap().insert(id.clone(), crate::node::Offer { at: now, addr: format!("198.51.100.{seed}:8421"), ..Default::default() });
            let mut h = json!({"t": "sh", "op": "hold", "o": id, "at": now, "chains": {net: c}});
            arcade_mesh::canon::sign_json(&k, &mut h, &["sig"], b"");
            on_hold(&t.node, &"ab".repeat(32), &h);
        };
        let r = RANGE as u64;
        for (i, h) in [0, 0, 0, r - 2].into_iter().enumerate() {
            hold(10 + i as u8, json!({"mode": "full", "h": h, "blocks": "all"}));
        }
        hold(20, json!({"mode": "light", "h": 5 * r, "blocks": "all"}));
        hold(21, json!({"mode": "borrowed", "h": 5 * r, "blocks": "all"}));
        hold(22, json!({"mode": "full", "blocks": "all"}));
        assert_eq!(counted_holders(&t.node, net, 0, &[]), 0);
        hold(30, json!({"mode": "full", "h": r - 1, "blocks": "all"}));
        assert_eq!((counted_holders(&t.node, net, 0, &[]), counted_holders(&t.node, net, 1, &[])), (1, 0));
        hold(31, json!({"mode": "full", "h": 2 * r + 5, "blocks": "all"}));
        assert_eq!([0, 1, 2].map(|x| counted_holders(&t.node, net, x, &[])), [2, 1, 0]);
    }

    #[test]
    fn a_hold_carries_its_measured_size_and_passes_it_on() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        // Ours: in the frame once measured, still signed.
        assert!(hold_frame(&t.node).head["chains"][net].get("sz").is_none(), "nothing before a measurement");
        t.node.my_sizes.lock().unwrap().insert(net.into(), json!({"h": 5, "at": 1, "groups": {"headers": 10, "blocks": 900, "coins": 90, "ledger": 40}}));
        let mine = hold_frame(&t.node).head;
        assert_eq!(mine["chains"][net]["sz"], json!({"b": 1000, "ix": {"ledger": 40}}));
        assert!(arcade_mesh::canon::verify_json(&mine, &["sig"], "o", b""));
        // Theirs: kept cleaned (bad entries dropped), the signed report passed on as it came.
        let k = ed25519_dalek::SigningKey::from_bytes(&[4u8; 32]);
        let kid = hex::encode(k.verifying_key().to_bytes());
        let mut h = json!({"t": "sh", "op": "hold", "o": kid, "at": arcade_app::now(),
                           "chains": {net: {"mode": "full", "h": 5, "blocks": "all", "sz": {"b": 1000, "ix": {"ledger": 40, "junk": 1, "ord": "x"}}}}});
        arcade_mesh::canon::sign_json(&k, &mut h, &["sig"], b"");
        on_hold(&t.node, &"ef".repeat(32), &h);
        assert_eq!(t.node.holds.lock().unwrap()[&kid].1[net]["sz"], json!({"b": 1000, "ix": {"ledger": 40}}));
        assert_eq!(t.node.mesh_outbox.lock().unwrap().last().unwrap()["chains"][net]["sz"]["ix"]["junk"], 1, "passed on unchanged, so its signature holds");
        // A malformed one is dropped, the rest of the hold kept.
        let mut bad = json!({"t": "sh", "op": "hold", "o": kid, "at": arcade_app::now() + 1, "chains": {net: {"mode": "full", "h": 6, "sz": {"b": "lots"}}}});
        arcade_mesh::canon::sign_json(&k, &mut bad, &["sig"], b"");
        on_hold(&t.node, &"ef".repeat(32), &bad);
        let kept = t.node.holds.lock().unwrap()[&kid].1[net].clone();
        assert_eq!(kept["h"], 6);
        assert!(kept.get("sz").is_none());
    }

    #[test]
    fn holds_count_only_when_signed_by_their_arcade() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        let k = ed25519_dalek::SigningKey::from_bytes(&[3u8; 32]);
        let kid = hex::encode(k.verifying_key().to_bytes());
        let link = "ab".repeat(32);
        let now = arcade_app::now();
        // It was linked here once, from its own host.
        t.node.offers.lock().unwrap().insert(kid.clone(), crate::node::Offer { at: now, addr: "203.0.113.5:8421".into(), ..Default::default() });
        let full = json!({net: {"mode": "full", "h": RANGE, "blocks": "all", "ord": "all", "tok": "all"}});
        // Another arcade's hold, unsigned, from a link: dropped, not passed on.
        let forged = json!({"t": "sh", "op": "hold", "chains": full, "o": kid, "at": now});
        on_hold(&t.node, &link, &forged);
        assert!(t.node.holds.lock().unwrap().is_empty());
        assert!(t.node.mesh_outbox.lock().unwrap().is_empty());
        // Signed by it: kept under its id, passed on, and counted.
        let mut good = forged.clone();
        arcade_mesh::canon::sign_json(&k, &mut good, &["sig"], b"");
        on_hold(&t.node, &link, &good);
        assert!(t.node.holds.lock().unwrap().contains_key(&kid));
        assert_eq!(t.node.mesh_outbox.lock().unwrap().len(), 1);
        assert_eq!(counted_holders(&t.node, net, 0, &[]), 1);
        // Changed after signing: dropped.
        let mut changed = good.clone();
        changed["at"] = json!(now + 1);
        on_hold(&t.node, &link, &changed);
        assert_eq!(t.node.mesh_outbox.lock().unwrap().len(), 1);
        assert_eq!(t.node.holds.lock().unwrap()[&kid].1["_at"], now);
        // The linked arcade's own, unsigned (an older V1.0 arcade): kept to show, never passed
        // on, never counted towards dropping blocks, and not given a place in the lanes.
        on_hold(&t.node, &link, &json!({"t": "sh", "op": "hold", "chains": full, "o": link, "at": now}));
        let shared = json!({net: {"mode": "shared", "h": RANGE, "blocks": [[0, 0]], "lane": 0, "pos": 0.5}});
        let link2 = "cd".repeat(32);
        on_hold(&t.node, &link2, &json!({"t": "sh", "op": "hold", "chains": shared}));
        assert!(t.node.holds.lock().unwrap().contains_key(&link));
        assert!(t.node.holds.lock().unwrap().contains_key(&link2));
        assert_eq!(t.node.mesh_outbox.lock().unwrap().len(), 1);
        assert_eq!(counted_holders(&t.node, net, 0, &[link.clone(), link2.clone()]), 1);
        assert!(places(&t.node, net).iter().all(|p| p.0 != link2));
        // Ours verify, also after a trip through JSON text with a position in it.
        assert!(arcade_mesh::canon::verify_json(&hold_frame(&t.node).head, &["sig"], "o", b""));
        let mut pos = json!({"t": "sh", "op": "hold", "chains": {net: {"pos": 0.1 + 0.2, "lane": 1}}, "o": kid, "at": now});
        arcade_mesh::canon::sign_json(&k, &mut pos, &["sig"], b"");
        let back: Value = serde_json::from_str(&pos.to_string()).unwrap();
        assert!(arcade_mesh::canon::verify_json(&back, &["sig"], "o", b""));
    }

    /// 2026-12-09: an arcade's holds are passed on once in RELAY_HOLD_EVERY (newer ones still kept), never back to
    /// the arcade they came from, and this arcade's own is one hold for every link for a while.
    #[test]
    fn holds_are_passed_on_once_in_a_while_and_not_back() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        let k = ed25519_dalek::SigningKey::from_bytes(&[41u8; 32]);
        let kid = hex::encode(k.verifying_key().to_bytes());
        let link = "ef".repeat(32);
        let now = arcade_app::now();
        let hold = |at: u64| {
            let mut h = json!({"t": "sh", "op": "hold", "chains": {net: {"mode": "full", "h": 100, "blocks": "all"}}, "o": kid, "at": at});
            arcade_mesh::canon::sign_json(&k, &mut h, &["sig"], b"");
            h
        };
        on_hold(&t.node, &link, &hold(now));
        on_hold(&t.node, &link, &hold(now + 1));
        assert_eq!(t.node.mesh_outbox.lock().unwrap().len(), 1, "the newer one is kept, not passed on again yet");
        assert_eq!(t.node.holds.lock().unwrap()[&kid].1["_at"], now + 1);
        {
            let o = t.node.mesh_outbox.lock().unwrap();
            let (back, next) = o.since_budget_for(0, 1 << 20, &link);
            assert!(back.is_empty() && next == 1, "not sent back over the link it came on");
            assert_eq!(o.since_budget_for(0, 1 << 20, &"12".repeat(32)).0.len(), 1, "every other link sends it");
        }
        let (a, b) = (hold_for_links(&t.node), hold_for_links(&t.node));
        assert_eq!(a.head, b.head, "one hold (same at, same signature) for every link");
        assert!(arcade_mesh::canon::verify_json(&a.head, &["sig"], "o", b""));
    }

    #[test]
    fn a_hold_too_big_to_send_is_not_passed_on() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        let k = ed25519_dalek::SigningKey::from_bytes(&[4u8; 32]);
        let kid = hex::encode(k.verifying_key().to_bytes());
        let link = "ab".repeat(32);
        let now = arcade_app::now();
        let chains = json!({net: {"mode": "full", "h": 100, "blocks": "all"}});
        // Signed and fresh, about 44 KB as received but about 130 KB as it would be sent.
        let mut big = json!({"t": "sh", "op": "hold", "chains": chains, "o": kid, "at": now, "pad": "\u{e9}".repeat(22_000)});
        arcade_mesh::canon::sign_json(&k, &mut big, &["sig"], b"");
        on_hold(&t.node, &link, &big);
        assert!(t.node.mesh_outbox.lock().unwrap().is_empty());
        // A normal one from the same arcade still is.
        let mut ok = json!({"t": "sh", "op": "hold", "chains": chains, "o": kid, "at": now + 1});
        arcade_mesh::canon::sign_json(&k, &mut ok, &["sig"], b"");
        on_hold(&t.node, &link, &ok);
        assert_eq!(t.node.mesh_outbox.lock().unwrap().len(), 1);
    }

    /// Arcades asked side by side are on different hosts: many ids in one network of addresses are one, and one reached
    /// through a relay is asked beside them and backs nothing on its own.
    #[test]
    fn arcades_asked_side_by_side_are_on_different_hosts() {
        let t = crate::sitesvc::tests::setup();
        let (net, now) = (t.p.net, arcade_app::now());
        let add = |n: u8, addr: &str| {
            let id = "a5".repeat(31) + &hex::encode([n]); // (Marks of relays are shared: ids no other test uses.)
            t.node.offers.lock().unwrap().insert(id.clone(), crate::node::Offer { at: now, addr: addr.into(), ..Default::default() });
            t.node.holds.lock().unwrap().insert(id.clone(), (now, json!({net: {"mode": "full", "h": 100, "ix": ["ledger"]}})));
            id
        };
        for n in 1..=9u8 {
            add(n, &format!("[2001:db8:5:6::{n}]:8421"));
        }
        for n in 11..=19u8 {
            add(n, &format!("203.0.113.{n}:8421"));
        }
        let who = who_to_ask(&t.node, net, "ledger", 3, 0);
        let mut hosts: Vec<&str> = who.iter().map(|w| w.1.as_str()).collect();
        hosts.sort();
        assert_eq!(hosts, ["2001:db8:5::/48", "203.0.113.0/24"]);
        // By chance: not the same ones every time.
        let asked: BTreeSet<String> = (0..40).flat_map(|_| who_to_ask(&t.node, net, "ledger", 3, 0)).map(|w| w.0).collect();
        assert!(asked.len() > 4, "{}", asked.len());
        let far = add(21, "192.0.2.9:8421");
        crate::relaysvc::relayed_for_test(&far, &hex::encode([1; 32]));
        let who = who_to_ask(&t.node, net, "ledger", 3, 0);
        assert_eq!((who.len(), who[2].1.as_str()), (3, crate::borrow::RELAYED));
        assert_eq!(who_to_ask(&t.node, net, "ledger", 2, 0).len(), 2);
        // One far behind what is asked about isn't asked; a height past them all leaves the highest ones.
        let holders = || vec![("a".to_string(), 5_000), ("b".to_string(), 4_980), ("c".to_string(), 3_500)];
        assert_eq!(read_as_far(holders(), 0).len(), 3);
        assert_eq!(read_as_far(holders(), 3_400).len(), 3);
        assert_eq!(read_as_far(holders(), 4_000), ["a", "b"]);
        assert_eq!(read_as_far(holders(), u64::MAX), ["a", "b"]);
    }

    /// On a borrowed chain followed closely, holders are believed up to the tip followed here, and those near it are all
    /// asked, also about something said to be far above it. Where nothing is followed yet, or following has stopped, they
    /// are taken as before.
    #[test]
    fn holders_of_a_borrowed_chain_are_measured_by_the_tip_followed_here() {
        // (A chain no other test marks as borrowed.)
        let (t, p) = (crate::sitesvc::tests::setup(), crate::chains::find("wjk").unwrap());
        let now = arcade_app::now();
        let add = |n: u8, h: u64| {
            let id = hex::encode([n; 32]);
            t.node.offers.lock().unwrap().insert(id.clone(), crate::node::Offer { at: now, addr: format!("203.0.{n}.9:8421"), ..Default::default() });
            t.node.holds.lock().unwrap().insert(id.clone(), (now, json!({p.net: {"mode": "full", "h": h, "ix": ["ledger"]}})));
            id
        };
        let asked = |least: u64| who_to_ask(&t.node, p.net, "ledger", 9, least).into_iter().map(|w| w.0).collect::<BTreeSet<_>>();
        let followed = |tip: u64, age: u64| crate::borrow::put_state_for_test(&t.node, p.key, &json!({"floor": 900, "tip": tip, "tip_time": now - age}));
        crate::borrow::mark_for_test(p.key, true);
        // One lender, a block or two ahead of what is followed here: asked, about its newest block too.
        let one = add(1, 5_002);
        followed(5_000, 60);
        assert_eq!((asked(0), asked(5_002)), ([one.clone()].into(), [one.clone()].into()));
        // Holders further on are counted at that tip.
        let near: BTreeSet<String> = [one, add(2, 5_000), add(3, 4_999)].into();
        let all: BTreeSet<String> = near.iter().cloned().chain([add(4, 90_000), add(5, 90_000)]).collect();
        assert_eq!((asked(0), asked(90_000)), (all.clone(), all));
        // Nothing followed yet, and a copy that stopped long ago: what the holders say, and a claim newer than the copy is
        // asked of those that have read it.
        crate::borrow::put_state_for_test(&t.node, p.key, &json!({}));
        assert_eq!(asked(90_000).len(), 2);
        followed(1_000, 5 * 3600);
        assert_eq!(asked(90_000).len(), 2);
        t.node.holds.lock().unwrap().retain(|id, _| near.contains(id));
        let behind = add(6, 3_500);
        assert_eq!((asked(4_990), asked(0).contains(&behind)), (near.clone(), true));
        crate::borrow::put_state_for_test(&t.node, p.key, &json!({}));
        assert_eq!(asked(4_990), near);
        crate::borrow::mark_for_test(p.key, false);
    }

    #[test]
    fn holders_count_once_per_host() {
        let t = crate::sitesvc::tests::setup();
        let net = t.p.net;
        let now = arcade_app::now();
        let full = json!({net: {"mode": "full", "h": RANGE, "blocks": "all", "ord": "all", "tok": "all"}});
        // A signed hold from a new node id, which was linked here from `addr` ("": never linked).
        let hold = |seed: u8, addr: &str| {
            let k = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
            let id = hex::encode(k.verifying_key().to_bytes());
            if !addr.is_empty() {
                t.node.offers.lock().unwrap().insert(id.clone(), crate::node::Offer { at: now, addr: addr.into(), ..Default::default() });
            }
            let mut h = json!({"t": "sh", "op": "hold", "chains": full, "o": id, "at": now});
            arcade_mesh::canon::sign_json(&k, &mut h, &["sig"], b"");
            on_hold(&t.node, &"ab".repeat(32), &h);
        };
        // Three node ids keeping everything, all on one machine: one holder.
        for (i, a) in ["198.51.100.7:8421", "198.51.100.7:9000", "[::ffff:198.51.100.7]:8421"].iter().enumerate() {
            hold(10 + i as u8, a);
        }
        assert_eq!(counted_holders(&t.node, net, 0, &[]), 1);
        // Two in one IPv6 /64: one more.
        for (i, a) in ["[2001:db8:5:6::1]:8421", "[2001:db8:5:6::2]:8421"].iter().enumerate() {
            hold(20 + i as u8, a);
        }
        assert_eq!(counted_holders(&t.node, net, 0, &[]), 2);
        // Heard of only through others: its host is unknown, so it doesn't count.
        hold(30, "");
        assert_eq!(holders(&t.node, net, "blocks", 0).len(), 6);
        assert_eq!(counted_holders(&t.node, net, 0, &[]), 2);
        // A linked arcade counts by the address of its link.
        hold(31, "");
        let k31 = hex::encode(ed25519_dalek::SigningKey::from_bytes(&[31; 32]).verifying_key().to_bytes());
        crate::node::link_add(&t.node.links, "192.0.2.44:8421", &k31, now);
        assert_eq!(counted_holders(&t.node, net, 0, &[]), 3);
    }

    #[test]
    fn index_holders_spread_over_hosts() {
        let host = |id: &str| match id {
            "a1" | "a2" | "a3" => Some("198.51.100.7".to_string()),
            "b" => Some("192.0.2.44".to_string()),
            _ => None,
        };
        let v: Vec<(String, u64)> = ["a1", "a2", "x", "a3", "b"].iter().map(|s| (s.to_string(), 100)).collect();
        let order: Vec<String> = spread_hosts(v, host).into_iter().map(|x| x.0).collect();
        assert_eq!(order, ["a1", "b", "a2", "a3", "x"]);
    }

    #[test]
    fn holders_asked_for_money_are_direct_and_one_per_host() {
        let t = crate::sitesvc::tests::setup();
        let (net, now) = (t.p.net, arcade_app::now());
        let id = |n: u8| "a6".repeat(31) + &hex::encode([n]);
        for (n, addr) in [(1, "198.51.100.7:8421"), (2, "198.51.100.7:9000"), (3, "192.0.2.44:8421"), (4, "203.0.113.9:8421"), (5, "")] {
            if !addr.is_empty() {
                t.node.offers.lock().unwrap().insert(id(n), crate::node::Offer { at: now, addr: addr.into(), ..Default::default() });
            }
            t.node.holds.lock().unwrap().insert(id(n), (now, json!({net: {"mode": "full", "h": 100, "ix": ["ledger"]}})));
        }
        crate::relaysvc::relayed_for_test(&id(4), &id(1));
        let mut v = direct(who_to_ask(&t.node, net, "ledger", 5, 0));
        v.sort();
        assert!(v == [id(1), id(3)] || v == [id(2), id(3)], "one per host, none through a relay, none unknown: {v:?}");
    }

    /// The keepers of a borrowed ARCADE count by address: two in one home network, or side by side at one hosting company,
    /// are two there, and one network for the other questions. Several on one address, or in one IPv6 /64, are one.
    #[test]
    fn keepers_of_a_borrowed_arcade_count_by_address() {
        let t = crate::sitesvc::tests::setup();
        let (net, now) = (t.p.net, arcade_app::now());
        let id = |n: u8| "a7".repeat(31) + &hex::encode([n]);
        let add = |n: u8, addr: &str| {
            t.node.offers.lock().unwrap().insert(id(n), crate::node::Offer { at: now, addr: addr.into(), ..Default::default() });
            t.node.holds.lock().unwrap().insert(id(n), (now, json!({net: {"mode": "full", "h": 100, "ix": []}})));
        };
        add(1, "192.168.0.10:8421");
        add(2, "192.168.0.11:8421");
        assert_eq!(keepers_by_host(&t.node, net, "", 5).len(), 2);
        assert_eq!(direct(who_to_ask(&t.node, net, "", 5, 0)).len(), 1);
        add(3, "192.168.0.11:9000");
        add(4, "[2001:db8:1:2::5]:8421");
        add(5, "[2001:db8:1:2::6]:8421");
        t.node.holds.lock().unwrap().insert(id(6), (now, json!({net: {"mode": "full", "h": 100, "ix": []}})));
        assert_eq!(keepers_by_host(&t.node, net, "", 5).len(), 3, "one per address, none unknown");
        assert_eq!(keepers_by_host(&t.node, net, "", 2).len(), 2);
    }

    #[test]
    fn holds_are_bounded_per_link_in_all_and_by_age() {
        let mut h = std::collections::BTreeMap::new();
        let now = 1_000_000;
        keep_hold(&mut h, "linked", "linked", json!({}), now);
        // Made-up ids over one link: that link keeps HOLDS_PER_LINK, the newest.
        for i in 0..1000u64 {
            keep_hold(&mut h, &format!("x{i}"), "flood", json!({}), now + i);
        }
        assert_eq!(h.values().filter(|(_, c)| c["_via"] == "flood").count(), HOLDS_PER_LINK);
        assert!(h.contains_key("x999") && !h.contains_key("x0"));
        // Over many links: HOLDS_MAX in all, the busiest links give way, the linked arcade stays.
        for l in 0..10u64 {
            for i in 0..100u64 {
                keep_hold(&mut h, &format!("y{l}-{i}"), &format!("link{l}"), json!({}), now + 1000 + l * 100 + i);
            }
        }
        assert_eq!(h.len(), HOLDS_MAX);
        assert!(h.contains_key("linked"));
        // Renewed over its own link: no one makes way.
        keep_hold(&mut h, "linked", "linked", json!({}), now + 2500);
        assert_eq!(h.len(), HOLDS_MAX);
        // Not renewed within HOLD_AGE: gone.
        keep_hold(&mut h, "late", "linked", json!({}), now + 2500 + HOLD_AGE + 1);
        assert_eq!(h.keys().collect::<Vec<_>>(), ["late"]);
    }

    #[test]
    fn a_hold_keeps_only_checked_fields_in_bounded_size() {
        let t = crate::sitesvc::tests::setup();
        let k = ed25519_dalek::SigningKey::from_bytes(&[40u8; 32]);
        let kid = hex::encode(k.verifying_key().to_bytes());
        let runs: Vec<Value> = (0..5000u64).map(|i| json!([i * 2, i * 2])).collect();
        let nets: Vec<&str> = arcade_chain::params::ALL_CHAINS.iter().map(|p| p.net).take(8).collect();
        let mut chains = Map::new();
        for n in &nets {
            chains.insert(n.to_string(), json!({"mode": "x".repeat(1000), "h": "9".repeat(5000), "blocks": runs, "ord": (0..5000u64).collect::<Vec<_>>(),
                "tok": "all", "lane": 99, "pos": 7.5, "junk": "y".repeat(10_000)}));
        }
        let mut h = json!({"t": "sh", "op": "hold", "chains": chains, "o": kid, "at": arcade_app::now()});
        arcade_mesh::canon::sign_json(&k, &mut h, &["sig"], b"");
        on_hold(&t.node, &"ab".repeat(32), &h);
        let kept = t.node.holds.lock().unwrap()[&kid].1.clone();
        let c = &kept[nets[0]];
        assert_eq!(c["ord"].as_array().unwrap().len(), GROUPS as usize);
        assert_eq!(c["tok"], "all");
        assert!(c["mode"].is_null() && c["h"].is_null() && c["lane"].is_null() && c["pos"].is_null() && c.get("junk").is_none(), "{c}");
        // HOLD_RUNS per chain, HOLD_RUNS_ALL in all (the chains taken first get theirs).
        let per: Vec<usize> = nets.iter().map(|n| kept[*n]["blocks"].as_array().map(|a| a.len()).unwrap_or(0)).collect();
        assert!(per.iter().all(|n| *n <= HOLD_RUNS) && per.contains(&HOLD_RUNS), "{per:?}");
        assert_eq!(per.iter().sum::<usize>(), HOLD_RUNS_ALL);
    }

    /// Arcades joining one by one, each choosing its place from those already there.
    fn join(n: usize) -> Vec<Place> {
        let mut v: Vec<Place> = Vec::new();
        for i in 0..n {
            let (l, x) = choose_place(&v);
            v.push((format!("{i:064x}"), l, x));
        }
        v
    }

    fn shares(v: &[Place], total: u32) -> std::collections::BTreeMap<String, u32> {
        let mut m = std::collections::BTreeMap::new();
        for r in 0..total {
            for h in lane_holders(v, r, total) {
                *m.entry(h).or_insert(0) += 1;
            }
        }
        m
    }

    #[test]
    fn three_copies_always_and_shares_shrink() {
        for n in [3usize, 9, 20] {
            let v = join(n);
            for r in 0..300 {
                let h = lane_holders(&v, r, 300);
                assert_eq!(h.len(), 3, "{n} arcades: three copies of range {r}");
                assert_eq!(h.iter().collect::<BTreeSet<_>>().len(), 3);
            }
            let s = shares(&v, 300);
            let max = *s.values().max().unwrap();
            assert!(max as usize <= 300 * 2 * 3 / n.max(3) + 2, "{n}: largest share {max}");
        }
    }

    #[test]
    fn lanes_break_at_different_blocks() {
        let v = join(9);
        let edges_of = |lane: usize| -> BTreeSet<u32> {
            (1..300u32).filter(|r| lane_holders(&v, *r, 300)[lane] != lane_holders(&v, r - 1, 300)[lane]).collect()
        };
        let (a, b, c) = (edges_of(0), edges_of(1), edges_of(2));
        assert!(a.is_disjoint(&b) && b.is_disjoint(&c) && a.is_disjoint(&c), "{a:?} {b:?} {c:?}");
    }

    #[test]
    fn a_newcomer_takes_the_middle_and_only_its_neighbours_change() {
        let before = join(9);
        let mut after = before.clone();
        let (l, x) = choose_place(&before);
        after.push(("new".into(), l, x));
        let (s0, s1) = (shares(&before, 600), shares(&after, 600));
        let changed: Vec<&String> = s0.keys().filter(|k| s0[*k] != s1[*k]).collect();
        assert!(changed.len() <= 2, "only the newcomer's neighbours give up blocks: {changed:?}");
        // The newcomer holds the range at its own position (the middle of its stretch).
        let r = (x * 600.0) as u32;
        assert!(lane_holders(&after, r, 600).contains(&"new".to_string()));
    }

    #[test]
    fn an_orphan_stretch_goes_to_both_neighbours() {
        let full = join(9);
        let gone = full[4].clone();
        let rest: Vec<Place> = full.iter().filter(|p| p.0 != gone.0).cloned().collect();
        let (s0, s1) = (shares(&full, 600), shares(&rest, 600));
        let gainers: Vec<&String> = s1.keys().filter(|k| s1[*k] > s0[*k]).collect();
        assert_eq!(gainers.len(), 2, "both neighbours restore it: {gainers:?}");
        let lane_mates: Vec<&String> = full.iter().filter(|p| p.1 == gone.1 && p.0 != gone.0).map(|p| &p.0).collect();
        assert!(gainers.iter().all(|g| lane_mates.contains(g)));
    }
}

#[cfg(test)]
mod clash_tests {
    use super::*;
    #[test]
    fn trust_from_sources_and_the_worse_caution() {
        assert_eq!(Trust::of_sources(0), Trust::Grey);
        assert_eq!(Trust::of_sources(1), Trust::Yellow);
        assert_eq!(Trust::of_sources(2), Trust::Green);
        let y = caution(Trust::Yellow, "one said so.");
        let g = caution(Trust::Grey, "nobody could tell.");
        assert_eq!(worse_caution(None, None), None);
        assert_eq!(worse_caution(Some(y.clone()), None), Some(y.clone()));
        let both = worse_caution(Some(y), Some(g)).unwrap();
        assert_eq!(both["level"], "grey");
        assert_eq!(both["note"], "nobody could tell. one said so.");
    }
    #[test]
    fn a_holder_still_syncing_is_asked_only_when_nobody_is_caught_up() {
        let v = vec![("a".to_string(), 1_565_654), ("b".to_string(), 1_565_000), ("c".to_string(), 134_000)];
        assert_eq!(caught_up(v, None).iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        let alone = vec![("c".to_string(), 134_000)];
        assert_eq!(caught_up(alone, None).len(), 1);
    }
    #[test]
    fn one_holder_claiming_a_far_height_cant_push_the_others_out() {
        let names = |v: Vec<(String, u64)>| v.into_iter().map(|x| x.0).collect::<Vec<_>>();
        let v = || vec![("liar".to_string(), 99_000_000), ("a".to_string(), 1_565_654), ("b".to_string(), 1_565_000)];
        // Nothing of our own to go by: the highest a second holder backs is the bar.
        assert_eq!(names(caught_up(v(), None)), ["liar", "a", "b"]);
        // Our own tip: claims are capped there, so the liar ranks with the honest ones, not above.
        let got = caught_up(v(), Some(1_565_650));
        assert_eq!(got.len(), 3);
        assert!(got.iter().all(|x| x.1 <= 1_565_660));
        // Two holders only, one lying: both still asked.
        assert_eq!(caught_up(vec![("liar".to_string(), 99_000_000), ("a".to_string(), 1_565_654)], None).len(), 2);
    }
    #[test]
    fn simultaneous_joiners_spread_out() {
        // Three arcades that all picked lane A at 0 at once: lower ids keep, the others re-join in turn.
        let mut v: Vec<Place> = (0..3).map(|i| (format!("{i:064x}"), 0, 0.0)).collect();
        for _ in 0..3 {
            for i in 0..v.len() {
                let me = v[i].clone();
                let others: Vec<Place> = v.iter().filter(|o| o.0 != me.0).cloned().collect();
                if others.iter().any(|o| o.1 == me.1 && circ(o.2, me.2) < 0.002 && o.0 < me.0) {
                    let (l, x) = choose_place(&others);
                    v[i] = (me.0, l, x);
                }
            }
        }
        let distinct: BTreeSet<(usize, u64)> = v.iter().map(|p| (p.1, (p.2 * 1000.0) as u64)).collect();
        assert_eq!(distinct.len(), 3, "{v:?}");
    }
}

/// Arcades that announce running index `ix` on `net` (any index when `ix` is empty), the
/// highest tip first: who can answer an Explorer question we can't.
pub fn index_holders(node: &Node, net: &str, ix: &str) -> Vec<(String, u64)> {
    let now = arcade_app::now();
    let mut v: Vec<(String, u64)> = node
        .holds
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, (at, _))| *at + 600 >= now)
        .filter_map(|(id, (_, c))| {
            let ch = &c[net];
            if !ch.is_object() || ch["mode"] == "borrowed" {
                return None;
            }
            let ok = ix.is_empty() || ch["ix"].as_array().is_some_and(|a| a.iter().any(|x| x == ix));
            ok.then(|| (id.clone(), ch["h"].as_u64().unwrap_or(0)))
        })
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    // (A borrowed chain's headers are followed and checked here: that tip says as much as an own copy's.)
    let own = arcade_chain::params::by_net(net).and_then(|p| crate::borrow::fresh_tip(node, p.key).or_else(|| node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height as u64)));
    spread_hosts(caught_up(v, own), |id| holder_host(node, id))
}

/// One holder per host first (in order), then the rest: node ids made up on one machine can't
/// take every place asked first. Holders with no known host (heard of only through others) go last.
fn spread_hosts(v: Vec<(String, u64)>, host: impl Fn(&str) -> Option<String>) -> Vec<(String, u64)> {
    let mut seen = BTreeSet::new();
    let (first, rest): (Vec<_>, Vec<_>) = v.into_iter().partition(|(id, _)| host(id).is_some_and(|h| seen.insert(h)));
    let (known, unknown): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(id, _)| host(id).is_some());
    first.into_iter().chain(known).chain(unknown).collect()
}

/// How far behind the highest holder an arcade may be and still answer for a chain.
pub const HOLDER_LAG: u64 = 2_000;

/// How far past this arcade's own tip of a chain a holder's claimed height is believed.
const TIP_SLACK: u64 = 10;

/// Holders still syncing (far behind the highest) answer from a part of the chain: an address's
/// tokens or inscriptions from them would be wrong. They are asked only when nobody is caught up.
///
/// A height is only what a holder says, so no one holder's word sets the bar: each is capped at
/// this arcade's own tip of the chain (`own`, plus a little; on a borrowed chain the one followed) when it has one, else at the highest
/// height a second holder backs. A holder claiming a height far ahead can't push the others out
/// and be the only one asked (and its claim doesn't put it first either).
fn caught_up(mut v: Vec<(String, u64)>, own: Option<u64>) -> Vec<(String, u64)> {
    v.sort_by(|a, b| b.1.cmp(&a.1));
    let cap = match own.filter(|t| *t > 0) {
        Some(t) => t + TIP_SLACK,
        None => v.get(1).or(v.first()).map(|x| x.1).unwrap_or(0),
    };
    for x in v.iter_mut() {
        x.1 = x.1.min(cap);
    }
    let best = v.iter().map(|x| x.1).max().unwrap_or(0);
    let near: Vec<(String, u64)> = v.iter().filter(|x| x.1 + HOLDER_LAG >= best).cloned().collect();
    if near.is_empty() { v } else { near }
}

/// Ask an Explorer question of the arcades holding what it needs, until one answers:
/// (answer, arcade's node id).
pub fn ask_explorer(node: &Node, p: &ChainParams, ix: &str, cmd: &str, req: &Value) -> Result<(Value, String), String> {
    if crate::handlegate::is_gated_read(cmd) {
        crate::handlegate::check_local(node)?;
    }
    let mut last = format!("no arcade on the mesh offers {}{} right now", if ix.is_empty() { String::new() } else { format!("the {ix} index of ") }, p.name);
    // None of them linked: ask for introductions to them (next round), so the next question
    // goes over a link (dialing a home arcade's public address often fails from its own network).
    let all = index_holders(node, p.net, ix);
    if !all.is_empty() && !all.iter().any(|(id, _)| is_linked(node, id)) {
        for (id, _) in all.iter().take(2) {
            crate::udpsvc::want(id);
        }
        let names: Vec<String> = all.iter().take(2).map(|(id, _)| crate::meshview::tag_of(id).map(|t| format!("@{t}")).unwrap_or_else(|| id[..8].to_string())).collect();
        last = format!("linking to {}'s arcade, which keeps it; try again in a minute", names.join(" or "));
    }
    let q = json!({"cmd": cmd, "req": req}).to_string();
    // Linked holders first (their link is up; dialing may not work from the same network), and among them the ones
    // that haven't timed out lately: one keeper that never answers (Kiko 2026-11-25: the ThinkPad asked da506e1f
    // six times in a row, 30 s each) no longer stands in front of the others on every ask.
    let mut holders = index_holders(node, p.net, ix);
    holders.sort_by_key(|(id, _)| (!is_linked(node, id), slow_lately(id)));
    // Four tries; an arcade that refuses by the handle gate (a release before a read was opened, such as
    // explorer.tag for a first handle) doesn't count: the next is asked, up to twelve in all.
    let (mut tries, mut asked) = (0, 0);
    for (id, _) in holders.into_iter() {
        if tries >= 4 || asked >= 12 {
            break;
        }
        asked += 1;
        let Some(r) = ask_holder(node, p, &id, &q) else { continue };
        match r {
            Ok(v) => return Ok((v, id)),
            Err(e) if is_linked(node, &id) => {
                if !e.contains(crate::handlegate::NEED) {
                    tries += 1;
                }
                if e.starts_with(NO_ANSWER) {
                    // It is linked and still didn't answer: last for a while, and links asked for to the other
                    // keepers, so the next ask has someone else to go to.
                    note_slow(&id);
                    for (other, _) in index_holders(node, p.net, ix).iter().filter(|(o, _)| *o != id && !is_linked(node, o)).take(2) {
                        crate::udpsvc::want(other);
                    }
                }
                last = format!("arcade {}: {e}", &id[..id.len().min(8)]);
            }
            Err(_) => tries += 1, // dialing failed: the introduction asked for above makes a link
        }
    }
    Err(last)
}

/// One Explorer question (`q`: {cmd, req} as text) to one holder: over its link when linked,
/// else dialed (None: not dialed, as dialing it failed lately or it has no address).
fn ask_holder(node: &Node, p: &ChainParams, id: &str, q: &str) -> Option<Result<Value, String>> {
    let q = json!({"net": p.net, "what": "x", "arg": q});
    if is_linked(node, id) {
        return Some(ask_linked(id, q));
    }
    // Not linked: dial it, unless dialing it failed lately (then only an introduction helps;
    // waiting out a dial on every page made the Explorer slow).
    let addr = addr_of(node, id).filter(|a| !dial_failed_lately(a))?;
    let r = ask_with(node, &addr, q, Duration::from_secs(4)).map(|(v, _)| v);
    if r.is_err() {
        note_dial_failed(&addr);
    }
    Some(r)
}

/// How much a mesh answer is backed: by this arcade itself or two or more independent arcades
/// (green), by one arcade only (yellow), by nobody (grey), or arcades that disagree (red).
/// The colours the wallet shows before a send; one source is still used, with a caution.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Trust {
    Green,
    Yellow,
    Grey,
    Red,
}

impl Trust {
    pub fn as_str(self) -> &'static str {
        match self {
            Trust::Green => "green",
            Trust::Yellow => "yellow",
            Trust::Grey => "grey",
            Trust::Red => "red",
        }
    }

    /// From how many independent arcades back an answer (none of them disagreeing).
    pub fn of_sources(n: usize) -> Trust {
        match n {
            0 => Trust::Grey,
            1 => Trust::Yellow,
            _ => Trust::Green,
        }
    }
}

/// A caution for a send's preview: {level, note}, shown above Approve.
pub fn caution(level: Trust, note: &str) -> Value {
    json!({"level": level.as_str(), "note": note})
}

/// The more serious of two cautions (both notes kept when both say something).
pub fn worse_caution(a: Option<Value>, b: Option<Value>) -> Option<Value> {
    let rank = |c: &Value| match c["level"].as_str() {
        Some("red") => 3,
        Some("grey") => 2,
        Some("yellow") => 1,
        _ => 0,
    };
    match (a, b) {
        (Some(a), Some(b)) => {
            let (hi, lo) = if rank(&b) > rank(&a) { (b, a) } else { (a, b) };
            Some(json!({"level": hi["level"], "note": format!("{} {}", hi["note"].as_str().unwrap_or(""), lo["note"].as_str().unwrap_or("")).trim()}))
        }
        (a, b) => a.or(b),
    }
}

/// Ask an Explorer question of several holders at once, for an answer one arcade alone
/// shouldn't decide (which coins carry inscriptions, who wrote a post): up to `most` holders, no two with the same node id
/// or on one host ([`crate::borrow::arcade_host`]: one network of addresses is one).
/// Every answer in within `ms`: (answer, node id). The caller compares them.
pub fn ask_explorer_each(node: &Node, p: &'static ChainParams, ix: &str, cmd: &str, req: &Value, most: usize, ms: u64) -> Vec<(Value, String)> {
    let said = ask_hosts(node, p, ix, cmd, req, most, ms);
    // (One reached through a relay counts only where nobody is reached directly: crate::borrow::voices.)
    let direct = said.iter().any(|x| x.2 != crate::borrow::RELAYED);
    said.into_iter().filter(|x| !direct || x.2 != crate::borrow::RELAYED).filter_map(|(r, id, _)| r.ok().map(|v| (v, id))).collect()
}

/// How far behind what is asked about a holder's height may be: heights are announced every few minutes.
const ASK_LAG: u64 = 30;

/// Of holders (node id, height), those that aren't far behind `least`: never more than the highest of them has, as a
/// height past them all would leave nobody to ask.
fn read_as_far(holders: Vec<(String, u64)>, least: u64) -> Vec<String> {
    let least = least.min(holders.iter().map(|h| h.1).max().unwrap_or(0));
    holders.into_iter().filter(|h| h.1 + ASK_LAG >= least).map(|h| h.0).collect()
}

/// Most addresses given as names looked up for one question: each can take a while.
const NAMES_MOST: usize = 6;

/// The arcades asked one question side by side, of the holders of `ix`: up to `most` on hosts reached directly, linked ones
/// first and otherwise by chance (an arcade that links here isn't asked every time), and one of those reached through
/// relays where there are too few. None far behind `least`, a height of the chain. (node id, host).
fn who_to_ask(node: &Node, net: &str, ix: &str, most: usize, least: u64) -> Vec<(String, String)> {
    use std::hash::BuildHasher;
    let chance = std::collections::hash_map::RandomState::new();
    let mut ids = read_as_far(index_holders(node, net, ix), least);
    ids.sort_by_cached_key(|id| (!is_linked(node, id), slow_lately(id), chance.hash_one(id)));
    let (mut picked, mut relayed): (Vec<(String, String)>, Option<(String, String)>) = (Vec::new(), None);
    let mut names = 0;
    for id in ids {
        if picked.len() >= most {
            break;
        }
        if !is_linked(node, &id) && addr_of(node, &id).is_some_and(|a| crate::refill::host_of(&a).parse::<std::net::IpAddr>().is_err()) {
            names += 1;
            if names > NAMES_MOST {
                continue;
            }
        }
        match crate::borrow::arcade_host(node, &id) {
            Some(h) if h == crate::borrow::RELAYED => relayed = relayed.or(Some((id, h))),
            Some(h) if !picked.iter().any(|x| x.1 == h) => picked.push((id, h)),
            _ => {}
        }
    }
    if picked.len() < most {
        picked.extend(relayed);
    }
    picked
}

/// The question put to [`who_to_ask`]: (what each says, its node id, its host), of those that answer within `ms`.
fn ask_hosts(node: &Node, p: &'static ChainParams, ix: &str, cmd: &str, req: &Value, most: usize, ms: u64) -> Vec<(Result<Value, String>, String, String)> {
    #[cfg(test)]
    if let Some(said) = said_in_test(cmd, req) {
        return said.into_iter().take(most).collect();
    }
    if crate::handlegate::is_gated_read(cmd) && crate::handlegate::check_local(node).is_err() {
        return Vec::new();
    }
    let picked = who_to_ask(node, p.net, ix, most, 0);
    if picked.is_empty() {
        return Vec::new();
    }
    let q = json!({"cmd": cmd, "req": req}).to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    for (id, host) in &picked {
        let (tx, n, q, id, host) = (tx.clone(), node.self_arc(), q.clone(), id.clone(), host.clone());
        std::thread::spawn(move || {
            let r = ask_holder(&n, p, &id, &q);
            let _ = tx.send((id, host, r));
        });
    }
    drop(tx);
    let until = Instant::now() + Duration::from_millis(ms);
    let mut out = Vec::new();
    for _ in 0..picked.len() {
        let Some(left) = until.checked_duration_since(Instant::now()) else { break };
        match rx.recv_timeout(left) {
            Ok((id, host, Some(r))) => out.push((r, id, host)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    out
}

#[cfg(test)]
static TOLD: std::sync::Mutex<Vec<(String, Vec<Result<Value, String>>)>> = std::sync::Mutex::new(Vec::new());

/// Tests: arcades on as many hosts answer `said` to any question naming `about` (something no other test asks about).
#[cfg(test)]
pub(crate) fn arcades_say(about: &str, said: Vec<Result<Value, String>>) {
    TOLD.lock().unwrap().push((about.into(), said));
}

#[cfg(test)]
fn said_in_test(cmd: &str, req: &Value) -> Option<Vec<(Result<Value, String>, String, String)>> {
    let q = json!({"cmd": cmd, "req": req}).to_string();
    TOLD.lock().unwrap().iter().rev().find(|(about, _)| q.contains(about.as_str())).map(|(_, said)| said.iter().cloned().enumerate().map(|(n, r)| (r, format!("id{n}"), format!("n{n}"))).collect())
}

/// Ask an Explorer question of up to `most` holders reached without a relay, one per host, at once: for an answer money
/// or a sealed message rests on, where "no" (an error's words) counts as much as "yes". `read` turns each reply into what
/// it says (None: it says nothing). Done once `enough` said something, or after `ms`. Holders reached through a relay
/// aren't asked: they may all be one person's. Of the ARCADE chain [`keepers_by_host`] are asked: there two of them must
/// agree or nothing is sent. Elsewhere too few is a word of caution, and one network of addresses counts as one.
pub(crate) fn ask_direct_each<T>(node: &Node, p: &'static ChainParams, ix: &str, cmd: &str, req: &Value, asked: (usize, usize), ms: u64, read: impl Fn(Result<Value, String>) -> Option<T>) -> Vec<T> {
    let who = || if crate::arcborrow::is(p) { keepers_by_host(node, p.net, ix, asked.0) } else { direct(who_to_ask(node, p.net, ix, asked.0, 0)) };
    ask_picked(node, p, ix, cmd, req, who, asked, ms, read)
}

/// Up to `most` holders of `ix` reached without a relay, no two on one host ([`holder_host`]: an address, or an IPv6 /64),
/// linked ones first.
fn keepers_by_host(node: &Node, net: &str, ix: &str, most: usize) -> Vec<String> {
    let mut ids: Vec<String> = index_holders(node, net, ix).into_iter().map(|x| x.0).collect();
    ids.sort_by_cached_key(|id| (!is_linked(node, id), slow_lately(id)));
    let relayed = |id: &str| is_linked(node, id) && crate::relaysvc::relay_of(id).is_some();
    let who: Vec<(String, String)> = ids.into_iter().filter(|id| !relayed(id)).filter_map(|id| holder_host(node, &id).map(|h| (id, h))).collect();
    crate::refill::independent(&who).into_iter().take(most).collect()
}

/// [`ask_direct_each`], of holders that have read the chain about as far as `least`, the height of what is asked about.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_direct_at<T>(node: &Node, p: &'static ChainParams, ix: &str, cmd: &str, req: &Value, least: u64, asked: (usize, usize), ms: u64, read: impl Fn(Result<Value, String>) -> Option<T>) -> Vec<T> {
    ask_picked(node, p, ix, cmd, req, || direct(who_to_ask(node, p.net, ix, asked.0, least)), asked, ms, read)
}

/// The question put to the holders `who` picks (see [`ask_direct_each`]).
#[allow(clippy::too_many_arguments)]
fn ask_picked<T>(node: &Node, p: &'static ChainParams, ix: &str, cmd: &str, req: &Value, who: impl FnOnce() -> Vec<String>, asked: (usize, usize), ms: u64, read: impl Fn(Result<Value, String>) -> Option<T>) -> Vec<T> {
    #[cfg(test)]
    if let Some(said) = said_in_test(cmd, req) {
        return said.into_iter().take(asked.0).filter_map(|x| read(x.0)).collect();
    }
    let (picked, enough) = (who(), asked.1);
    let q = json!({"cmd": cmd, "req": req}).to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    for id in &picked {
        let (tx, n, q, id) = (tx.clone(), node.self_arc(), q.clone(), id.clone());
        std::thread::spawn(move || {
            let _ = tx.send(ask_holder(&n, p, &id, &q));
        });
    }
    drop(tx);
    let until = Instant::now() + Duration::from_millis(ms);
    let mut out = Vec::new();
    while out.len() < enough {
        let Some(left) = until.checked_duration_since(Instant::now()) else { break };
        match rx.recv_timeout(left) {
            Ok(r) => out.extend(r.and_then(&read)),
            Err(_) => break,
        }
    }
    // Too few: links asked for to the ones not linked, so the next ask has more to go to.
    if out.len() < enough {
        for (id, _) in index_holders(node, p.net, ix).iter().filter(|x| !is_linked(node, &x.0)).take(3) {
            crate::udpsvc::want(id);
        }
    }
    out
}

/// Of the holders to ask, those reached without a relay.
fn direct(who: Vec<(String, String)>) -> Vec<String> {
    who.into_iter().filter(|x| x.1 != crate::borrow::RELAYED).map(|x| x.0).collect()
}

// ---------------- questions over the links already open ----------------
//
// A holder behind the same router as us (a home network) often can't be dialed at its
// public address, though a mesh link to it is up. Questions to a linked arcade go over that
// link: queued here, sent by its serve loop (tick), the answer handed back by on_answer.

type Waiter = std::sync::mpsc::Sender<Result<Value, String>>;

#[derive(Default)]
struct Linked {
    outq: std::collections::HashMap<String, Vec<Frame>>,
    waiting: std::collections::HashMap<u64, (String, Waiter, u64, Vec<u8>)>,
    next: u64,
}

fn linked() -> std::sync::MutexGuard<'static, Linked> {
    static L: std::sync::OnceLock<std::sync::Mutex<Linked>> = std::sync::OnceLock::new();
    L.get_or_init(Default::default).lock().unwrap()
}

/// The arcades linked now, by node id.
pub(crate) fn linked_ids(node: &Node) -> Vec<String> {
    let mut v: Vec<String> = node.links.lock().unwrap().values().map(|l| l.node_id.clone()).filter(|id| !id.is_empty()).collect();
    v.sort();
    v.dedup();
    v
}

/// Whether a mesh link to that arcade is up now.
pub fn is_linked(node: &Node, id: &str) -> bool {
    node.links.lock().unwrap().values().any(|l| l.node_id == id)
}

/// Ask a linked arcade over its link (up to 30 s).
pub(crate) fn ask_linked(peer: &str, q: Value) -> Result<Value, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let id = {
        let mut l = linked();
        l.next += 1;
        let id = 1_000_000 + l.next;
        let mut q = q;
        q["t"] = json!("sh");
        q["op"] = json!("q");
        q["id"] = json!(id);
        l.waiting.insert(id, (peer.to_string(), tx, 0, Vec::new()));
        // on its lane when it has one that carries questions (not behind the mesh link's bulk traffic)
        let f = Frame::new(q);
        if !crate::svclane::send_sh(peer, &f) {
            l.outq.entry(peer.to_string()).or_default().push(f);
        }
        id
    };
    let r = rx.recv_timeout(Duration::from_secs(30)).map_err(|_| ask_linked_timeout_text());
    linked().waiting.remove(&id);
    r?
}

fn ask_linked_timeout_text() -> String {
    format!("{NO_ANSWER} within 30 s")
}

/// How a linked ask that timed out begins (see [`ask_linked`]).
const NO_ANSWER: &str = "no answer";
/// How long a linked holder that didn't answer goes last among the linked ones.
const SLOW_FOR: Duration = Duration::from_secs(600);

fn slows() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, Instant>> {
    static S: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Instant>>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default).lock().unwrap()
}

fn slow_lately(id: &str) -> bool {
    slows().get(id).is_some_and(|t| t.elapsed() < SLOW_FOR)
}

fn note_slow(id: &str) {
    let mut s = slows();
    s.retain(|_, t| t.elapsed() < SLOW_FOR);
    s.insert(id.to_string(), Instant::now());
}

/// Per link, often: send the questions queued for it.
pub fn tick(link: &mut Link) -> Result<(), LinkError> {
    let out = linked().outq.remove(&link.peer_id).unwrap_or_default();
    for f in out {
        link.send(&f)?;
    }
    Ok(())
}

/// The memory an answer from another arcade may take once read (crate::jsonroom): its text may be 64 MB.
const ANSWER_ROOM: usize = 512 << 20;

/// An answer (sh a) on a link: hand it to whoever waits for it.
pub fn on_answer(peer: &str, f: &Frame) {
    let Some(id) = f.head["id"].as_u64() else { return };
    let mut l = linked();
    let Some(w) = l.waiting.get_mut(&id) else { return };
    if w.0 != peer {
        return;
    }
    let done: Option<Result<Value, String>> = if let Some(e) = f.head["err"].as_str() {
        Some(Err(e.to_string()))
    } else if f.head["seq"].is_u64() {
        if f.head["seq"].as_u64() != Some(w.2) || w.3.len() + f.blob.len() > 32 << 20 {
            Some(Err("a broken answer".into()))
        } else {
            w.2 += 1;
            w.3.extend_from_slice(&f.blob);
            (f.head["end"] == true).then(|| {
                let mut raw = Vec::new();
                std::io::Read::read_to_end(&mut std::io::Read::take(flate2::read::ZlibDecoder::new(&w.3[..]), 64 << 20), &mut raw)
                    .map_err(|e| e.to_string())
                    .and_then(|_| crate::jsonroom::read(&raw, ANSWER_ROOM))
            })
        }
    } else {
        Some(Ok(f.head["result"].clone()))
    };
    if let Some(r) = done {
        if let Some((_, tx, _, _)) = l.waiting.remove(&id) {
            let _ = tx.send(r);
        }
    }
}
