//! Coin peer address book, one per chain, kept across restarts (arcade.mdbx META
//! "peerbook/<net>"). Every chain V1.0 runs or borrows finds its P2P network the way Core
//! nodes do: start from DNS seeds, fixed peers and what other arcades share, ask the peers
//! that answer for the nodes they know (getaddr), and remember which ones worked. A peer that
//! fails rests longer each time, so one bad node is neither relied on nor hammered. A peer that
//! answers but sends no new blocks (a stall) rests too, and ranks below the others until it
//! sends blocks again: a handshake alone doesn't make it good again.

use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const MAX_PER_CHAIN: usize = 2000;
/// Working peers to aim for before exploring less often.
const WANT_GOOD: usize = 8;
/// A peer that never worked (or not for 30 days), failed this many times in a row and wasn't
/// heard of for a week is forgotten, so dead addresses don't crowd out new ones.
const PRUNE_FAILS: u32 = 5;
const PRUNE_UNHEARD: u64 = 7 * 86400;
const PRUNE_UNUSED: u64 = 30 * 86400;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry {
    /// When it last completed a handshake (0 = never).
    #[serde(default)]
    ok: u64,
    /// When we last tried it.
    #[serde(default)]
    tried: u64,
    /// Failures in a row.
    #[serde(default)]
    fails: u32,
    /// When it was last heard of (addr time, or when shared/seeded).
    #[serde(default)]
    seen: u64,
    /// Where we heard of it: "seed", "fixed", "addr", "mesh", "used".
    #[serde(default)]
    src: String,
    /// When it last sent us new blocks (0 = never).
    #[serde(default)]
    got: u64,
    /// Stalls (connected, but no new blocks while the network moved on) since it last sent blocks.
    #[serde(default)]
    stalls: u32,
    /// When it last stalled.
    #[serde(default)]
    stalled: u64,
}

type Book = BTreeMap<String, Entry>;

fn books() -> &'static Mutex<BTreeMap<String, Book>> {
    static B: OnceLock<Mutex<BTreeMap<String, Book>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn key(net: &str) -> Vec<u8> {
    format!("peerbook/{net}").into_bytes()
}

fn with<T>(node: &Node, net: &str, f: impl FnOnce(&mut Book) -> (T, bool)) -> T {
    let mut all = books().lock().unwrap();
    if !all.contains_key(net) {
        let b: Book = node.app.store.read(|r| r.get(arcade_app::META, &key(net))).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default();
        all.insert(net.to_string(), b);
    }
    let b = all.get_mut(net).unwrap();
    let (out, changed) = f(b);
    if changed {
        prune(b, now());
        if b.len() > MAX_PER_CHAIN {
            // Forget the oldest never-working ones first.
            let mut v: Vec<(String, u64)> = b.iter().filter(|(_, e)| e.ok == 0).map(|(k, e)| (k.clone(), e.seen)).collect();
            v.sort_by_key(|x| x.1);
            for (k, _) in v.into_iter().take(b.len() - MAX_PER_CHAIN) {
                b.remove(&k);
            }
        }
        let v = serde_json::to_vec(&*b).unwrap_or_default();
        let _ = node.app.store.write(|w| w.put(arcade_app::META, &key(net), &v));
    }
    out
}

fn now() -> u64 {
    arcade_app::now()
}

/// How long a peer rests after `fails` failures in a row: 1 min, doubling, at most 12 h.
fn rest(fails: u32) -> u64 {
    if fails == 0 {
        0
    } else {
        (60u64 << fails.min(10)).min(12 * 3600)
    }
}

/// How long a peer rests after `stalls` stalls: 10 min, doubling, at most 12 h. It comes back
/// after that (peers restart, catch up, or were just slow); it isn't banned.
fn stall_rest(stalls: u32) -> u64 {
    if stalls == 0 {
        0
    } else {
        (600u64 << (stalls - 1).min(10)).min(12 * 3600)
    }
}

fn resting(e: &Entry, t: u64) -> bool {
    (e.fails > 0 && t < e.tried + rest(e.fails)) || (e.stalls > 0 && t < e.stalled + stall_rest(e.stalls))
}

/// Stalled since it last sent blocks: a handshake alone doesn't count it as working.
fn demoted(e: &Entry) -> bool {
    e.stalls > 0 && e.got < e.stalled
}

fn used<'a>(b: &'a mut Book, addr: &str) -> &'a mut Entry {
    b.entry(addr.to_string()).or_insert_with(|| Entry { src: "used".into(), ..Default::default() })
}

fn note_ok(e: &mut Entry, t: u64) {
    e.ok = t;
    e.tried = t;
    e.fails = 0;
    e.seen = e.seen.max(t);
}

fn note_fail(e: &mut Entry, t: u64) {
    e.tried = t;
    e.fails = e.fails.saturating_add(1);
}

/// `proven`: the network was shown to be ahead (crate::chains::stall_proven). An unproven stall
/// rests the peer the first time's length and no longer, so a lying height from one peer can't
/// push every honest peer to 12 h rests.
fn note_stall(e: &mut Entry, t: u64, proven: bool) {
    e.tried = t;
    e.stalled = t;
    e.stalls = if proven { e.stalls.saturating_add(1) } else { e.stalls.max(1) };
}

/// Whether anything changed (written at most once a minute while blocks keep coming).
fn note_blocks(e: &mut Entry, t: u64) -> bool {
    if e.stalls == 0 && e.got + 60 > t {
        return false;
    }
    e.got = t;
    e.stalls = 0;
    true
}

/// A handshake with this peer worked.
pub fn ok(node: &Node, net: &str, addr: &str) {
    with(node, net, |b| {
        note_ok(used(b, addr), now());
        ((), true)
    })
}

/// Connecting to this peer failed.
pub fn fail(node: &Node, net: &str, addr: &str) {
    with(node, net, |b| {
        note_fail(used(b, addr), now());
        ((), true)
    })
}

/// This peer sent no new blocks for a stall period while the network moved on (the sync
/// watchdog dropped it). It rests, ranks below working peers until it sends blocks again, and
/// the address book is refreshed now (seeds asked again, a few peers tried) rather than within the minute.
pub fn stalled(node: &Node, net: &str, addr: &str, proven: bool) {
    with(node, net, |b| {
        note_stall(used(b, addr), now(), proven);
        ((), true)
    });
    kicked().insert(net.to_string());
}

/// This peer sent us new blocks: it is working, whatever it did before.
pub fn delivered(node: &Node, net: &str, addr: &str) {
    with(node, net, |b| ((), note_blocks(used(b, addr), now())))
}

/// Chains whose address book should be refreshed now (a peer stalled).
fn kicked() -> std::sync::MutexGuard<'static, std::collections::BTreeSet<String>> {
    static K: OnceLock<Mutex<std::collections::BTreeSet<String>>> = OnceLock::new();
    K.get_or_init(|| Mutex::new(std::collections::BTreeSet::new())).lock().unwrap()
}

/// Forget addresses that never worked (or not for 30 days), failed PRUNE_FAILS times in a row
/// and weren't heard of for a week. Seeds and fixed peers are heard of again each round, so they stay.
fn prune(b: &mut Book, t: u64) {
    b.retain(|_, e| !(e.fails >= PRUNE_FAILS && e.seen + PRUNE_UNHEARD < t && e.ok + PRUNE_UNUSED < t));
}

/// Addresses heard of (from a peer's addr answer, a seed, another arcade).
pub fn learn(node: &Node, net: &str, addrs: &[(String, u64)], src: &str) {
    if addrs.is_empty() {
        return;
    }
    with(node, net, |b| {
        let mut changed = false;
        for (a, seen) in addrs {
            let e = b.entry(a.clone()).or_insert_with(|| {
                changed = true;
                Entry { src: src.into(), ..Default::default() }
            });
            if *seen > e.seen {
                e.seen = *seen;
                changed = true;
            }
        }
        ((), changed)
    })
}

/// Peers to try, best first: working (those that sent blocks most recently first, then the most
/// recent handshake), then never tried (most recently heard of first), then those that stalled
/// and have rested (fewest stalls first), then those that failed and have rested. Resting ones are left out.
/// ARCADE_COIN_PEERS=[net=]host:port,...: the only coin peers tried (tests on one machine, where
/// a test arcade's only way to a chain is a local node). `net=` names the chain a peer is for
/// (`test=127.0.0.1:44874,main=127.0.0.1:33874`); a peer without one is for every chain.
pub(crate) fn forced(net: &str) -> Vec<String> {
    std::env::var("ARCADE_COIN_PEERS")
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .filter_map(|a| match a.split_once('=') {
                    Some((n, addr)) => (n == net).then(|| addr.to_string()),
                    None => Some(a.to_string()),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn candidates(node: &Node, net: &str) -> Vec<String> {
    let first = forced(net);
    if !first.is_empty() {
        return first;
    }
    // The operator's own Core on this computer (chains.local_core): alone, or first unless it rests or stalled.
    let local = crate::localcore::get(node, net);
    let (fit, ranked) = with(node, net, |b| {
        let t = now();
        let fit = local.as_ref().and_then(|l| b.get(&l.addr)).is_none_or(|e| !resting(e, t) && !demoted(e));
        ((fit, rank(b, t)), false)
    });
    crate::localcore::order(local.as_ref(), fit, ranked)
}

fn rank(b: &Book, t: u64) -> Vec<String> {
    let mut good: Vec<(&String, &Entry)> = b.iter().filter(|(_, e)| e.ok > 0 && e.fails == 0 && !demoted(e) && !resting(e, t)).collect();
    good.sort_by(|x, y| y.1.got.cmp(&x.1.got).then(y.1.ok.cmp(&x.1.ok)));
    let mut fresh: Vec<(&String, &Entry)> = b.iter().filter(|(_, e)| e.tried == 0).collect();
    fresh.sort_by(|x, y| y.1.seen.cmp(&x.1.seen));
    let mut stalled: Vec<(&String, &Entry)> = b.iter().filter(|(_, e)| e.fails == 0 && demoted(e) && !resting(e, t)).collect();
    stalled.sort_by(|x, y| x.1.stalls.cmp(&y.1.stalls).then(y.1.ok.cmp(&x.1.ok)));
    let mut retry: Vec<(&String, &Entry)> = b.iter().filter(|(_, e)| e.fails > 0 && !resting(e, t)).collect();
    retry.sort_by(|x, y| y.1.ok.cmp(&x.1.ok).then(x.1.fails.cmp(&y.1.fails)));
    let v: Vec<String> = good.into_iter().chain(fresh).chain(stalled).chain(retry).map(|(k, _)| k.clone()).collect();
    if !v.is_empty() {
        return v;
    }
    // Nothing else to try (one peer, a few fixed peers, regtest): a peer resting after a stall is
    // still better than none, or the chain waits up to 12 h on a peer that may have caught up.
    // Those resting after failed dials still rest. The longest-resting first.
    let mut rested: Vec<(&String, &Entry)> = b.iter().filter(|(_, e)| e.stalls > 0 && !(e.fails > 0 && t < e.tried + rest(e.fails))).collect();
    rested.sort_by(|x, y| x.1.stalled.cmp(&y.1.stalled).then(x.1.stalls.cmp(&y.1.stalls)));
    rested.into_iter().map(|(k, _)| k.clone()).collect()
}

/// Working: a handshake in the last day, no failure or stall since.
fn working(e: &Entry, t: u64) -> bool {
    e.fails == 0 && !demoted(e) && e.ok + 86400 > t
}

/// Is this peer resting after failures?
pub fn is_resting(node: &Node, net: &str, addr: &str) -> bool {
    with(node, net, |b| (b.get(addr).is_some_and(|e| resting(e, now())), false))
}

/// Peers that worked in the last day and haven't stalled since (shared with other arcades).
pub fn good(node: &Node, net: &str, n: usize) -> Vec<String> {
    with(node, net, |b| {
        let t = now();
        let mut v: Vec<(&String, &Entry)> = b.iter().filter(|(_, e)| working(e, t)).collect();
        v.sort_by(|x, y| y.1.got.cmp(&x.1.got).then(y.1.ok.cmp(&x.1.ok)));
        (v.into_iter().take(n).map(|(k, _)| k.clone()).collect(), false)
    })
}

/// What the book holds for a chain: (known, working in the last day, resting).
pub fn summary(node: &Node, net: &str) -> (usize, usize, usize) {
    with(node, net, |b| {
        let t = now();
        (
            (b.len(), b.values().filter(|e| working(e, t)).count(), b.values().filter(|e| resting(e, t)).count()),
            false,
        )
    })
}

fn chains(node: &Node) -> Vec<&'static ChainParams> {
    let mut v: Vec<&'static ChainParams> = vec![node.params];
    for r in node.extra.lock().unwrap().values() {
        if !v.iter().any(|p| p.key == r.params.key) {
            v.push(r.params);
        }
    }
    for p in arcade_chain::params::ALL_CHAINS.iter().copied() {
        if crate::borrow::is_borrowed(p.key) && !v.iter().any(|x| x.key == p.key) {
            v.push(p);
        }
    }
    v
}

/// Try one peer: a handshake, then ask it for the nodes it knows.
fn explore_one(node: &Node, p: &'static ChainParams, addr: &str) -> bool {
    match arcade_chain::p2p::Peer::connect(p, addr, Duration::from_secs(8)) {
        Ok(mut peer) => {
            ok(node, p.net, addr);
            node.note_coin_peer(p.net, addr);
            if let Ok(list) = peer.get_addrs(Duration::from_secs(12)) {
                let t = now();
                // Keep the chain's own port when a node lists another (most nodes use the default).
                let found: Vec<(String, u64)> = list.into_iter().map(|(a, seen)| (a.to_string(), (seen as u64).min(t))).collect();
                learn(node, p.net, &found, "addr");
            }
            true
        }
        Err(_) => {
            fail(node, p.net, addr);
            false
        }
    }
}

/// Keep every chain's address book growing and checked: each minute, for each chain with
/// fewer than WANT_GOOD working peers (or every 30 min otherwise), try a few candidates. A chain
/// whose peer just stalled is refreshed at once.
pub fn run(node: std::sync::Arc<Node>) {
    let mut last_full: BTreeMap<String, u64> = BTreeMap::new();
    loop {
        let kicks: std::collections::BTreeSet<String> = std::mem::take(&mut *kicked());
        for p in chains(&node) {
            // Seeds and fixed peers go in the book too (so they rest when they fail).
            let seeded: Vec<(String, u64)> = node.coin_candidates_static(p).into_iter().map(|a| (a, now())).collect();
            learn(&node, p.net, &seeded, "seed");
            let (_, good_n, _) = summary(&node, p.net);
            let kick = kicks.contains(p.net);
            let due = kick || good_n < WANT_GOOD || now() >= last_full.get(p.net).copied().unwrap_or(0) + 1800;
            if !due {
                continue;
            }
            last_full.insert(p.net.to_string(), now());
            let tries: Vec<String> = candidates(&node, p.net).into_iter().take(if kick || good_n < WANT_GOOD { 4 } else { 2 }).collect();
            let worked = std::thread::scope(|s| {
                let hs: Vec<_> = tries.iter().map(|a| { let node = &node; s.spawn(move || explore_one(node, p, a)) }).collect();
                hs.into_iter().map(|h| h.join()).filter(|r| matches!(r, Ok(true))).count()
            });
            if worked > 0 && good_n == 0 {
                let _ = node.app.event("chains", &format!("{}: found {} working P2P peer{}", p.name, worked, if worked == 1 { "" } else { "s" }));
            }
        }
        // A minute, or less when a peer stalls meanwhile.
        for _ in 0..12 {
            if !kicked().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    }
}

#[cfg(test)]
#[test]
fn forced_peers_are_per_chain_when_named() {
    // One test, so the process-wide variable is set by nobody else meanwhile.
    std::env::set_var("ARCADE_COIN_PEERS", "test=127.0.0.1:1, main=127.0.0.1:2,127.0.0.1:3");
    assert_eq!(forced("test"), vec!["127.0.0.1:1", "127.0.0.1:3"]);
    assert_eq!(forced("main"), vec!["127.0.0.1:2", "127.0.0.1:3"]);
    assert_eq!(forced("dgb"), vec!["127.0.0.1:3"]);
    std::env::remove_var("ARCADE_COIN_PEERS");
    assert!(forced("test").is_empty());
}

#[cfg(test)]
fn book(peers: &[(&str, Entry)]) -> Book {
    peers.iter().map(|(a, e)| (a.to_string(), e.clone())).collect()
}

#[cfg(test)]
#[test]
fn a_stalled_peer_rests_ranks_low_and_comes_back_when_it_sends_blocks() {
    // Pepecoin main, 2026-12-16: a peer kept answering handshakes but sent no new blocks, and stayed first for hours.
    let t = 1_000_000;
    let mut b = book(&[
        ("stuck:33874", Entry { ok: t - 10, tried: t - 10, got: t - 5000, seen: t, src: "addr".into(), ..Default::default() }),
        ("other:33874", Entry { ok: t - 100, tried: t - 100, seen: t, src: "seed".into(), ..Default::default() }),
        ("new:33874", Entry { seen: t, src: "mesh".into(), ..Default::default() }),
    ]);
    assert_eq!(rank(&b, t)[0], "stuck:33874", "sent blocks most recently, so first");
    note_stall(b.get_mut("stuck:33874").unwrap(), t, true);
    assert_eq!(rank(&b, t), vec!["other:33874", "new:33874"], "rests: not tried at all");
    // After its rest a handshake works again: still below working and new peers.
    note_ok(b.get_mut("stuck:33874").unwrap(), t + 700);
    assert_eq!(rank(&b, t + 700), vec!["other:33874", "new:33874", "stuck:33874"]);
    assert!(!working(&b["stuck:33874"], t + 700), "not shared with other arcades as working");
    // A second stall rests it longer.
    note_stall(b.get_mut("stuck:33874").unwrap(), t + 800, true);
    assert!(resting(&b["stuck:33874"], t + 800 + 1199) && !resting(&b["stuck:33874"], t + 800 + 1200));
    // It sends blocks again: working, and first.
    assert!(note_blocks(b.get_mut("stuck:33874").unwrap(), t + 2100));
    assert_eq!(rank(&b, t + 2100)[0], "stuck:33874");
    assert!(working(&b["stuck:33874"], t + 2100));
    assert_eq!(b["stuck:33874"].stalls, 0);
}

#[cfg(test)]
#[test]
fn stall_rests_double_up_to_12_hours_and_never_ban() {
    assert_eq!(stall_rest(0), 0);
    assert_eq!(stall_rest(1), 600);
    assert_eq!(stall_rest(2), 1200);
    assert_eq!(stall_rest(50), 12 * 3600);
    let mut e = Entry::default();
    for i in 0..50 {
        note_stall(&mut e, 1000 + i, true);
    }
    assert!(!resting(&e, 1049 + 12 * 3600), "back after at most 12 h");
}

#[cfg(test)]
#[test]
fn a_chain_with_only_stalled_peers_still_has_one_to_try() {
    // One fixed peer that stalled: resting, but nothing else is known, so it is tried anyway.
    let t = 1_000_000;
    let mut b = book(&[("only:1", Entry { ok: t - 10, tried: t - 10, seen: t, src: "fixed".into(), ..Default::default() })]);
    for i in 0..6 {
        note_stall(b.get_mut("only:1").unwrap(), t + i, true);
    }
    assert!(resting(&b["only:1"], t + 60));
    assert_eq!(rank(&b, t + 60), vec!["only:1"]);
    // Another peer that works: the stalled one rests again.
    b.insert("other:1".into(), Entry { ok: t + 50, tried: t + 50, seen: t + 50, ..Default::default() });
    assert_eq!(rank(&b, t + 60), vec!["other:1"]);
    // A peer resting after failed dials is not tried early.
    let mut f = book(&[("down:1", Entry { ok: t - 10, tried: t - 10, seen: t, ..Default::default() })]);
    note_stall(f.get_mut("down:1").unwrap(), t, true);
    note_fail(f.get_mut("down:1").unwrap(), t + 1);
    assert!(rank(&f, t + 2).is_empty());
}

#[cfg(test)]
#[test]
fn stalls_only_another_peer_claims_dont_grow_the_rest() {
    // A slow testnet at its tip, and one peer once claimed a height far past it: every honest peer
    // "stalls" in turn. Each rests the first time's length, never longer.
    let mut e = Entry::default();
    for i in 0..20 {
        note_stall(&mut e, 1000 + i, false);
    }
    assert_eq!(e.stalls, 1);
    assert!(!resting(&e, 1019 + 600));
    // A proven stall after them doubles as usual.
    note_stall(&mut e, 2000, true);
    assert_eq!(e.stalls, 2);
    assert!(resting(&e, 2000 + 1199));
}

#[cfg(test)]
#[test]
fn peers_that_send_blocks_rank_above_peers_that_only_answer() {
    let t = 1_000_000;
    let b = book(&[
        ("talks:1", Entry { ok: t, tried: t, ..Default::default() }),
        ("sends:1", Entry { ok: t - 600, tried: t - 600, got: t - 600, ..Default::default() }),
    ]);
    assert_eq!(rank(&b, t), vec!["sends:1", "talks:1"]);
}

#[cfg(test)]
#[test]
fn peers_come_and_go() {
    let t = 10_000_000;
    let mut b = book(&[
        ("old:1", Entry { ok: t - 40 * 86400, tried: t - 40 * 86400, got: t - 40 * 86400, seen: t - 40 * 86400, src: "addr".into(), ..Default::default() }),
        ("dead:1", Entry { seen: t - 8 * 86400, src: "addr".into(), ..Default::default() }),
        ("seed:1", Entry { seen: t, src: "seed".into(), ..Default::default() }),
    ]);
    assert_eq!(rank(&b, t)[0], "old:1");
    // The old peer left: every dial fails, it rests longer each time.
    for i in 0..PRUNE_FAILS {
        note_fail(b.get_mut("old:1").unwrap(), t + i as u64);
        note_fail(b.get_mut("dead:1").unwrap(), t + i as u64);
        note_fail(b.get_mut("seed:1").unwrap(), t + i as u64);
    }
    assert!(!rank(&b, t + 10).contains(&"old:1".to_string()));
    // A new member joins (heard of from a peer, a seed or another arcade): it is tried next.
    b.insert("new:1".into(), Entry { seen: t + 10, src: "mesh".into(), ..Default::default() });
    assert_eq!(rank(&b, t + 10)[0], "new:1");
    note_ok(b.get_mut("new:1").unwrap(), t + 20);
    note_blocks(b.get_mut("new:1").unwrap(), t + 30);
    assert_eq!(rank(&b, t + 30)[0], "new:1");
    // Addresses gone for good are forgotten; a seed that is heard of again each round stays, and so does the new peer.
    prune(&mut b, t + 30);
    let left: Vec<&String> = b.keys().collect();
    assert_eq!(left, vec!["new:1", "seed:1"]);
}

#[cfg(test)]
#[test]
fn a_book_saved_before_stalls_were_kept_still_reads() {
    let b: Book = serde_json::from_str(r#"{"1.2.3.4:33874":{"ok":5,"tried":5,"fails":0,"seen":5,"src":"addr"}}"#).unwrap();
    assert_eq!(b["1.2.3.4:33874"].stalls, 0);
    assert_eq!(rank(&b, 10), vec!["1.2.3.4:33874"]);
}
