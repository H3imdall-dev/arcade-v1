//! Arcades announced on chain (the original's mesh/announce.py): a type-10 message
//! "arcade-mesh <host> <port> <key>" or "arcade-mesh-ws wss://<name>/mesh <key>". The messages index keeps them as
//! machine records; the latest per key and kind from the last 14 days are dialed, the way existing arcades find
//! most of the mesh ("addrs" only carries addresses a node has reached itself).
//!
//! They are written and read on ARCADE (docs/HOMECHAIN.md): from this arcade's own copy, or while ARCADE is only
//! borrowed here, from an arcade that keeps it (`explorer.announced`). Those on Pepecoin testnet are still read where
//! this arcade keeps that chain, for one release, so arcades announced only there are found meanwhile.
//!
//! An arcade is announced only when its operator turns it on (`mesh.announce`), under the public name they set
//! (`mesh.name_set`): what is written on a chain stays there for everyone to read, so a name is written only once the
//! operator said yes to that very name, and an address that is or reads as an IP never is.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 14 days of one-minute blocks (ANNOUNCED_WITHIN).
const WITHIN_BLOCKS: u32 = 14 * 24 * 60;
/// An announcement is written again once it is this old: well inside WITHIN_BLOCKS.
const RENEW_SECS: u64 = 7 * 86_400;
/// After a write that failed (no coins, ARCADE not reachable), tried again this much later.
const RETRY_SECS: u64 = 3_600;
/// Announcements one answer carries at most (the newest).
const MOST: usize = 500;

/// One announcement: (height, address, node key).
pub type Row = (u32, String, String);

/// The chains announcements are read on here: ARCADE, and Pepecoin testnet where this arcade keeps it.
fn chains(node: &Node) -> Vec<&'static ChainParams> {
    let mut out: Vec<&'static ChainParams> = crate::arcsvc::usable_chain().into_iter().collect();
    if !crate::borrow::is_borrowed(node.params.key) && !out.iter().any(|p| p.chain_no == node.params.chain_no) {
        out.push(node.params);
    }
    out
}

/// The announcements in this arcade's own copy of chain `c`, oldest first.
fn own_rows(node: &Node, c: u16) -> Vec<Row> {
    let rows = node.chain.store(c).read(|r| r.scan_prefix(arcade_ledger::messages::MACHINE, &c.to_be_bytes())).unwrap_or_default();
    rows.iter()
        .filter_map(|(k, v)| {
            let h = u32::from_be_bytes(k.get(2..6)?.try_into().ok()?);
            let v: Value = serde_json::from_slice(v).ok()?;
            Some((h, v["mesh"].as_str()?.to_string(), v["key"].as_str()?.to_lowercase()))
        })
        .collect()
}

fn own_tip(node: &Node, c: u16) -> u32 {
    node.chain.tip(c).ok().flatten().map(|t| t.height).unwrap_or(0)
}

/// Of `rows`, the newest per key and kind (a direct address, or a wss:// one) at `from` or later.
fn newest(rows: Vec<Row>, from: u32) -> Vec<Row> {
    let mut latest: BTreeMap<(String, bool), (u32, String)> = BTreeMap::new();
    for (h, addr, key) in rows.into_iter().filter(|r| r.0 >= from) {
        let e = latest.entry((key, addr.starts_with("wss://"))).or_insert((0, String::new()));
        if h >= e.0 {
            *e = (h, addr);
        }
    }
    latest.into_iter().map(|((key, _), (h, addr))| (h, addr, key)).collect()
}

/// `explorer.announced {chain}`: the arcades announced lately on a chain kept here, newest first: {tip, rows: [[height,
/// address, key]]}. Open to every arcade, as a new one needs it before it has a @handle.
pub fn serve(node: &Node, p: &ChainParams) -> Value {
    let tip = own_tip(node, p.chain_no);
    let mut rows = newest(own_rows(node, p.chain_no), tip.saturating_sub(WITHIN_BLOCKS));
    rows.sort_by(|a, b| b.cmp(a));
    rows.truncate(MOST);
    json!({"tip": tip, "rows": rows})
}

/// A lender's `explorer.announced` answer: at most MOST rows, each with a node key and a short address.
fn lent_rows(v: &Value) -> Vec<Row> {
    let Some(rows) = v["rows"].as_array() else { return Vec::new() };
    rows.iter()
        .take(MOST)
        .filter_map(|r| {
            let (h, addr, key) = (r[0].as_u64()?, r[1].as_str()?, r[2].as_str()?);
            let ok = key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) && addr.len() <= 255 && addr.bytes().all(|b| b.is_ascii_graphic());
            ok.then(|| (h.min(u32::MAX as u64) as u32, addr.to_string(), key.to_lowercase()))
        })
        .collect()
}

/// How long a lender's answer is kept, and how long after none came it is asked for again.
const LENT_KEPT: Duration = Duration::from_secs(600);
const LENT_RETRY: Duration = Duration::from_secs(120);

/// The announcements an arcade that keeps ARCADE has (`explorer.announced`), asked for at most every LENT_KEPT.
fn lent(node: &Node, p: &'static ChainParams) -> Vec<Row> {
    static C: Mutex<Option<(Instant, bool, Vec<Row>)>> = Mutex::new(None);
    if let Some((at, ok, rows)) = &*C.lock().unwrap() {
        if at.elapsed() < if *ok { LENT_KEPT } else { LENT_RETRY } {
            return rows.clone();
        }
    }
    // (Every ARCADE keeper says it has the messages index: crate::shares::hold_frame.)
    let got = crate::explorer::mesh_ask(node, p, "messages", "explorer.announced", &json!({"chain": p.key}));
    let mut c = C.lock().unwrap();
    let rows = match &got {
        Ok((v, _)) => newest(lent_rows(v), 0),
        Err(_) => c.take().map(|x| x.2).unwrap_or_default(),
    };
    *c = Some((Instant::now(), got.is_ok(), rows.clone()));
    rows
}

/// An arcade announced on chain.
pub struct Announced {
    pub addr: String,
    pub key: String,
    /// Read from this arcade's own copy of the chain; false: a lender's word for it.
    pub own: bool,
}

/// Every arcade announced on the chains read here, the newest per key and kind: lately (WITHIN_BLOCKS), or `ever` in this
/// arcade's own copies. ARCADE while a borrowed copy stands in for it: a lender's.
pub fn announced(node: &Node, ever: bool) -> Vec<Announced> {
    let mut out: Vec<Announced> = Vec::new();
    for p in chains(node) {
        let own = !crate::arcsvc::borrowed(p);
        let rows = if own {
            let from = if ever { 0 } else { own_tip(node, p.chain_no).saturating_sub(WITHIN_BLOCKS) };
            newest(own_rows(node, p.chain_no), from)
        } else {
            lent(node, p)
        };
        // (ARCADE comes first: an arcade announced on both chains is dialed where it says it is there.)
        for (_, addr, key) in rows {
            let ws = addr.starts_with("wss://");
            if !out.iter().any(|a| a.key == key && a.addr.starts_with("wss://") == ws) {
                out.push(Announced { addr, key, own });
            }
        }
    }
    out
}

/// The announcements (height, node key) in this arcade's own copies, with each copy's tip. Never a lender's: those named
/// here have their word count when copies are vouched for (crate::vxshare::established), and a lender could name anybody.
pub fn own_keys(node: &Node) -> Vec<(u32, Vec<(u32, String)>)> {
    chains(node)
        .into_iter()
        .map(|p| (own_tip(node, p.chain_no), own_rows(node, p.chain_no).into_iter().map(|(h, _, key)| (h, key)).collect()))
        .collect()
}

pub fn run(node: Arc<Node>) {
    std::thread::sleep(Duration::from_secs(20));
    loop {
        renew(&node);
        let me = node.id_hex();
        let linked: std::collections::BTreeSet<String> = node.links.lock().unwrap().values().map(|l| l.node_id.clone()).collect();
        let list = announced(&node, false);
        // A node with a direct address isn't dialed over wss as well (the original's order).
        let direct: std::collections::BTreeSet<String> = list.iter().filter(|a| !a.addr.starts_with("wss://")).map(|a| a.key.clone()).collect();
        for a in list {
            if a.key == me || linked.contains(&a.key) || (a.addr.starts_with("wss://") && direct.contains(&a.key)) {
                continue;
            }
            crate::meshsvc::dial_heard(&node, a.addr, "chain");
        }
        std::thread::sleep(Duration::from_secs(60));
    }
}

// ---------------- announcing this arcade ----------------

/// What `mesh.announce` keeps: {on, for: the name the operator said yes to, name, at, txid: what was written last, tried}.
const KEY: &[u8] = b"mesh_announce";

fn state(node: &Node) -> Value {
    node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_else(|| json!({"on": false}))
}

fn keep(node: &Node, v: &Value) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, KEY, v.to_string().as_bytes())).map_err(|e| e.to_string())
}

/// Whether `name` (a public name, crate::meshsvc::set_public_name) may be written on the chain: its host is a name, not
/// an IP address in any form a resolver takes for one (wss://203.0.113.7/mesh, 203.0.113.7., 0xcb.0.0x7107): the last
/// part of a host name on the internet starts with a letter.
fn host_name(name: &str) -> bool {
    let rest = name.strip_prefix("wss://").unwrap_or(name);
    let host = rest.split('/').next().unwrap_or("");
    let host = host.rsplit_once(':').map_or(host, |x| x.0).trim_end_matches('.');
    host.contains('.') && host.rsplit('.').next().is_some_and(|l| l.len() > 1 && l.starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// Whether to write an announcement now: it is on for this very name, and what was written last is another name or
/// RENEW_SECS old; not again within RETRY_SECS of a try.
fn due(st: &Value, name: Option<&str>, now: u64) -> bool {
    let Some(name) = name else { return false };
    st["on"] == true
        && st["for"] == name
        && (st["name"] != name || now.saturating_sub(st["at"].as_u64().unwrap_or(0)) >= RENEW_SECS)
        && now.saturating_sub(st["tried"].as_u64().unwrap_or(0)) >= RETRY_SECS
}

/// Write the announcement of `name`, paid by this arcade's wallet.
fn publish(node: &Node, name: &str) -> Result<Value, String> {
    let mut st = state(node);
    st["tried"] = json!(arcade_app::now());
    keep(node, &st)?;
    let rec = arcade_msg::public::mesh_record(name, &node.id_hex()).filter(|_| host_name(name)).ok_or("this public name can't be announced")?;
    let (txid, fee, p) = crate::arcledger::send_on(node, &arcade_wallet::tx::any_data(&rec))?;
    st["name"] = json!(name);
    st["at"] = json!(arcade_app::now());
    st["txid"] = json!(txid);
    keep(node, &st)?;
    let _ = node.app.event("mesh", &format!("announced this arcade as {name} on {} (fee {fee})", p.name));
    Ok(json!({"txid": txid, "fee": fee, "chain": p.key}))
}

fn renew(node: &Node) {
    let name = crate::meshsvc::public_name(node);
    if due(&state(node), name.as_deref(), arcade_app::now()) && !crate::arcsvc::stalled() {
        if let Err(e) = publish(node, name.as_deref().unwrap_or_default()) {
            let _ = node.app.event("mesh", &format!("this arcade couldn't be announced on ARCADE yet: {e}"));
        }
    }
}

/// `mesh.announce {on?}`: how this arcade is announced. `on` true: its public name is written on ARCADE now (`sent`; or
/// `waiting` says why not yet, and it is tried again every hour) and again every week. false stops: what was written stays on the
/// chain, and isn't dialed after 14 days. Another public name set later needs a yes of its own.
pub fn set(node: &Node, on: Option<bool>) -> Result<Value, String> {
    let name = crate::meshsvc::public_name(node);
    let (mut sent, mut waiting) = (Value::Null, Value::Null);
    if let Some(on) = on {
        let mut st = state(node);
        st["on"] = json!(on);
        if on {
            let name = name.as_deref().ok_or("set this arcade's public name first (mesh.name_set): it is what is written on the chain")?;
            if !host_name(name) {
                return Err("only a host name is announced, never an IP address: set another public name (mesh.name_set)".into());
            }
            st["for"] = json!(name);
            st["tried"] = json!(0);
            keep(node, &st)?;
            if due(&st, Some(name), arcade_app::now()) {
                match publish(node, name) {
                    Ok(v) => sent = v,
                    Err(e) => waiting = json!(e),
                }
            }
        } else {
            keep(node, &st)?;
        }
    }
    let st = state(node);
    let is_on = st["on"] == true && name.as_deref().is_some_and(|n| st["for"] == n);
    Ok(json!({"on": is_on, "name": name, "announced": st["name"], "at": st["at"], "txid": st["txid"], "sent": sent, "waiting": waiting}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(h: u32, addr: &str, key: &str) -> Row {
        (h, addr.into(), key.into())
    }

    #[test]
    fn the_newest_announcement_per_key_and_kind_counts() {
        let rows = vec![
            row(5, "old.example.org:8421", "a"),
            row(20, "new.example.org:8421", "a"),
            row(12, "wss://a.example.org/mesh", "a"),
            row(9, "gone.example.org:8421", "b"),
        ];
        assert_eq!(newest(rows, 10), vec![row(20, "new.example.org:8421", "a"), row(12, "wss://a.example.org/mesh", "a")]);
    }

    /// A lender's answer is only so long, and only node keys and plain addresses are taken from it.
    #[test]
    fn a_lenders_rows_are_checked() {
        let k = "ab".repeat(32);
        let v = json!({"rows": [[7, "a.example.org:8421", k.to_uppercase()], [8, "a.example.org:8421", "short"], [9, "a b:1", k], ["x", "a.example.org:1", k], [3]]});
        assert_eq!(lent_rows(&v), vec![row(7, "a.example.org:8421", &k)]);
        assert_eq!(lent_rows(&json!({"rows": vec![json!([1, "a.example.org:1", k]); MOST + 5]})).len(), MOST);
        assert!(lent_rows(&json!({})).is_empty());
    }

    #[test]
    fn announced_only_when_on_and_named_and_again_each_week() {
        let now = 100 * RENEW_SECS;
        let n = Some("a.example.org:8421");
        assert!(!due(&json!({"on": false}), n, now), "off unless turned on");
        assert!(!due(&json!({"on": true}), None, now), "no public name, nothing written");
        assert!(due(&json!({"on": true, "for": n}), n, now));
        assert!(!due(&json!({"on": true, "for": "b.example.org:8421"}), n, now), "a name the operator didn't say yes to");
        let st = |name: &str, at: u64, tried: u64| json!({"on": true, "for": n, "name": name, "at": at, "tried": tried});
        assert!(!due(&st("a.example.org:8421", now - RENEW_SECS + 1, 0), n, now), "still good");
        assert!(due(&st("a.example.org:8421", now - RENEW_SECS, 0), n, now), "a week old");
        assert!(due(&st("b.example.org:8421", now - 10_000, 0), n, now), "another name now");
        assert!(!due(&st("b.example.org:8421", 0, now - 60), n, now), "a failed try isn't repeated at once");
    }

    /// What is written on the chain stays there: never an IP address, in whatever form.
    #[test]
    fn an_ip_is_never_announced() {
        for ok in ["a.example.org:8421", "wss://a.example.org/mesh", "wss://a.example.org:8443/mesh", "a.xn--p1ai:1"] {
            assert!(host_name(ok), "{ok}");
        }
        for ip in ["203.0.113.7:8421", "wss://203.0.113.7/mesh", "wss://203.0.113.7:8443/mesh", "203.0.113.7.:8421", "wss://[2001:db8::1]/mesh", "[2001:db8::1]:8421",
                   "3405803783:8421", "0xcb.0.0x71.0x7:8421", "203.29003:1", "localhost:8421", ""] {
            assert!(!host_name(ip), "{ip}");
        }
        let node = &crate::sitesvc::tests::setup().node;
        assert!(set(node, Some(true)).unwrap_err().contains("mesh.name_set"), "no name yet");
        // (A wss:// name with an IP in it is a name to dial, not one to write.)
        crate::meshsvc::set_public_name(node, "wss://8.8.8.8/mesh").unwrap();
        assert!(set(node, Some(true)).unwrap_err().contains("never an IP"));
        assert_eq!(set(node, None).unwrap()["on"], false);
        // No ARCADE here: it stays on and waits, and nothing counts as written.
        crate::meshsvc::set_public_name(node, "a.example.org:8421").unwrap();
        let v = set(node, Some(true)).unwrap();
        assert!(v["on"] == true && v["sent"].is_null() && v["waiting"].is_string() && v["announced"].is_null(), "{v}");
        // Another name isn't written until it is said yes to.
        crate::meshsvc::set_public_name(node, "b.example.org:8421").unwrap();
        assert_eq!(set(node, None).unwrap()["on"], false);
        assert_eq!(set(node, Some(true)).unwrap()["on"], true);
        assert_eq!(set(node, Some(false)).unwrap()["on"], false);
    }

    /// From the message tables: what is served to other arcades (lately, newest first, one per arcade and kind), what is
    /// dialed, and whose word counts for copies (deep enough in this arcade's own copy).
    #[test]
    fn announcements_are_read_from_the_store() {
        let t = crate::sitesvc::tests::setup();
        let (node, c) = (&t.node, t.p.chain_no);
        let _ = node.chain.add_indexer(c, Arc::new(arcade_ledger::messages::MessageIndexer));
        let key = |n: u8| hex::encode([n; 32]);
        let put = |h: u32, pos: u32, v: Value| {
            let k = [&c.to_be_bytes()[..], &h.to_be_bytes(), &pos.to_be_bytes()].concat();
            node.chain.store(c).write(|w| w.put(arcade_ledger::messages::MACHINE, &k, v.to_string().as_bytes())).unwrap();
        };
        put(1, 0, json!({"kind": "mesh", "mesh": "old.example.org:8421", "key": key(1)}));
        put(2, 0, json!({"kind": "mesh", "mesh": "new.example.org:8421", "key": key(1).to_uppercase()}));
        put(2, 1, json!({"kind": "mesh", "mesh": "wss://b.example.org/mesh", "key": key(2)}));
        put(2, 2, json!({"kind": "release", "release": "x"}));
        let v = serve(node, t.p);
        assert_eq!(v["tip"], 2);
        assert_eq!(v["rows"], json!([[2, "wss://b.example.org/mesh", key(2)], [2, "new.example.org:8421", key(1)]]));
        // It reads back as a lender's answer.
        assert_eq!(lent_rows(&v).len(), 2);
        let list = announced(node, false);
        assert!(list.len() == 2 && list.iter().all(|a| a.own) && list.iter().any(|a| a.addr == "new.example.org:8421" && a.key == key(1)));
        let own = own_keys(node);
        assert_eq!((own.len(), own[0].0, own[0].1.len()), (1, 2, 3));
        assert!(crate::vxshare::settled(&own[0].1, own[0].0, &[]).is_empty(), "too new to count");
        assert_eq!(crate::vxshare::settled(&own[0].1, 1 + crate::vxshare::SETTLED, &[]).len(), 1);
        // Asked by another arcade: open without a @handle, and answered from this arcade's own tables.
        let q = json!({"cmd": "explorer.announced", "req": {}}).to_string();
        assert!(!crate::handlegate::is_gated_question("x", &q) && crate::explorer::FORWARDABLE.contains(&"explorer.announced"));
    }
}
