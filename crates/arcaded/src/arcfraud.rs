//! Fraud proofs from this arcade's side (docs/ARCADECHAIN.md §2.4, §14.22 item 5).
//!
//! A listed segment of blocks whose root isn't the one this arcade makes from its own copy of the chain is wrong (or
//! ours is: the proof settles it against the source headers). This arcade asks a holder of it for its leaf hashes
//! (checked against the listed root), finds the first leaf that differs from its own, walks the segment's own table
//! to the block holding it, and fetches that block's header with its table row. A header that isn't the source
//! chain's is posted as a fraud proof (Item::BadHeader): the chain takes the segment out and its replicas stop
//! earning. A difference only in a block's transactions waits for the second kind of proof (not built yet).
//!
//! Holders answer from their sealed copy over the ARCADE mesh: "lq" asks for a page of leaf hashes or a run of up to
//! MAX_PROOF_LEAVES leaves with its path; "la" answers.

use crate::node::Node;
use arcade_arc::block::{self, BadHeader, Item, RevealAnswer, RevealDemand, TxAnswer, TxChallenge};
use arcade_arc::merkle::{self, Hash};
use arcade_arc::params::Net;
use arcade_arc::segment::{self, Run};
use arcade_arc::sloth::DATA_LEAF;
use arcade_chain::Hash256;
use arcade_mesh::link::{Frame, Link, LinkError};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Leaf hashes in one answer (under the mesh's 64 kB frame).
pub const HASHES_PER_PAGE: u64 = 1_900;
/// Leaves in one run answered (their bytes under the mesh's 64 kB frame): also the largest transaction challenged.
pub const LEAVES_PER_RUN: u64 = 500;
/// How long an ask waits for its answer.
const WAIT: Duration = Duration::from_secs(30);
/// How long an ask waits for its peer's link to take it: after that the peer isn't linked here now.
const TAKE: Duration = Duration::from_secs(10);
/// How long a listing nobody hands out waits before its holders are asked again.
const ASK_AGAIN: Duration = Duration::from_secs(3600);

/// How long one holder may keep the watch waiting for one listing, all its answers together: this, and as much again
/// for each page of leaf hashes the listing has (an answer is there in under a second as a rule). One that used over half
/// of it and still didn't show the listing whole is left out of the watch for REST, twice as long each time it happens
/// again, REST_MOST at most.
const LOOK: Duration = Duration::from_secs(120);
const LOOK_PAGE: Duration = Duration::from_secs(3);
const REST: Duration = Duration::from_secs(3600);
const REST_MOST: u32 = 4;

/// What the watch waited for a holder is kept this long (about a listing's challenge window), over all listings: past
/// WAITED_MOST it gets no new look, and the ones waited for least are asked first.
const WAITED_FOR: Duration = Duration::from_secs(4 * 3600);
const WAITED_MOST: Duration = Duration::from_secs(30 * 60);
/// Waiting this much for a holder makes it a slow one: all the slow ones together have ROUND_SLOW of a round of the watch,
/// so the listings after theirs are looked at in the same round.
const SLOWISH: Duration = Duration::from_secs(60);
const ROUND_SLOW: Duration = Duration::from_secs(20 * 60);
/// An answer may take this long before it counts as waiting (a segment has hundreds of pages, asked one after the other).
const PROMPT: Duration = Duration::from_secs(1);

/// Asks waiting to go out on each peer's link.
static OUTBOX: Mutex<Option<HashMap<String, VecDeque<Value>>>> = Mutex::new(None);
/// The asks waited for now: (the peer asked, ask id) -> its answer (head, blob) once it came. Nothing else is taken in.
static PENDING: Mutex<BTreeMap<(String, u64), Option<(Value, Vec<u8>)>>> = Mutex::new(BTreeMap::new());
/// Segments checked against our own root: right, or dealt with.
static CHECKED: Mutex<BTreeSet<Hash>> = Mutex::new(BTreeSet::new());
/// Ord segments that aren't ours, with no proof found yet: when each was last looked into, and how often that is.
static ORD_LOOKED: Mutex<BTreeMap<Hash, Instant>> = Mutex::new(BTreeMap::new());
/// The same for segments of coins and blocks (how often: [`look_again`]).
static LOOKED: Mutex<BTreeMap<Hash, Instant>> = Mutex::new(BTreeMap::new());
const ORD_AGAIN: Duration = Duration::from_secs(3600);
/// Challenges this arcade couldn't answer (said once).
static UNANSWERED: Mutex<BTreeSet<Hash>> = Mutex::new(BTreeSet::new());
/// Listed segments that aren't the ones made here and that no holder hands out, or none in time: this arcade can't tell more.
static UNSERVED: Mutex<BTreeMap<Hash, Unserved>> = Mutex::new(BTreeMap::new());

/// Leaf hashes of listed segments fetched so far, by segment and the holder they came from, for the next look to go on from.
/// (By holder: until they are all here and make the listed root, one's say nothing about another's.)
static KEPT: Mutex<BTreeMap<(Hash, String), Kept>> = Mutex::new(BTreeMap::new());
/// The most of them kept, in lists and in hashes over all (64 MiB): past that the one looked at longest ago goes.
const KEPT_LISTS: usize = 64;
const KEPT_HASHES: usize = (64 << 20) / 32;

struct Kept {
    hashes: Arc<Vec<Hash>>,
    /// All of them, making the listed root.
    whole: bool,
    /// When they were last looked at.
    at: Instant,
}

/// Holders that took too long: when last, and how often in a row.
static SLOW: Mutex<BTreeMap<String, (Instant, u32)>> = Mutex::new(BTreeMap::new());
/// How long the watch waited for each holder, and when.
static WAITED: Mutex<BTreeMap<String, Vec<(Instant, Duration)>>> = Mutex::new(BTreeMap::new());

/// A look at a listing through one holder, while it runs.
#[derive(Clone, Copy)]
struct Look {
    /// What is left of the time its answers may take.
    left: Duration,
    /// The part of the time used that isn't in WAITED (answers that came promptly).
    prompt: Duration,
    /// It showed the listing's leaves, and everything asked for since.
    whole: bool,
}

thread_local! {
    /// The look of this thread ([`in_time`]); None outside one.
    static NOW: std::cell::Cell<Option<Look>> = const { std::cell::Cell::new(None) };
    /// What is left of ROUND_SLOW.
    static ROUND: std::cell::Cell<Duration> = const { std::cell::Cell::new(ROUND_SLOW) };
}

fn note_slow(peer: &str) {
    let mut m = SLOW.lock().unwrap();
    let n = m.get(peer).map_or(0, |x| x.1).saturating_add(1);
    m.insert(peer.to_string(), (Instant::now(), n));
}

/// How long the watch waited for `peer` in the last WAITED_FOR.
fn waited(peer: &str) -> Duration {
    WAITED.lock().unwrap().get(peer).map_or(Duration::ZERO, |v| v.iter().filter(|(at, _)| at.elapsed() < WAITED_FOR).map(|x| x.1).sum())
}

fn note_waited(peer: &str, took: Duration) {
    if took.is_zero() {
        return;
    }
    if waited(peer) >= SLOWISH {
        ROUND.set(ROUND.get().saturating_sub(took));
    }
    let mut m = WAITED.lock().unwrap();
    m.retain(|_, v| {
        v.retain(|(at, _)| at.elapsed() < WAITED_FOR);
        !v.is_empty()
    });
    m.entry(peer.to_string()).or_default().push((Instant::now(), took));
}

/// `holders`, the ones the watch waited for least first.
fn in_turn(mut holders: Vec<String>) -> Vec<String> {
    holders.sort_by_cached_key(|p| waited(p));
    holders
}

#[derive(Debug, PartialEq)]
enum Turn {
    Now,
    /// The slow holders used up this round.
    NextRound,
    /// It rests, for having been too slow.
    Rests,
}

fn turn(peer: &str) -> Turn {
    let rests = SLOW.lock().unwrap().get(peer).is_some_and(|(at, n)| at.elapsed() < REST * 2u32.saturating_pow(n.saturating_sub(1)).min(REST_MOST));
    let w = waited(peer);
    if rests || w >= WAITED_MOST {
        Turn::Rests
    } else if w >= SLOWISH && ROUND.get().is_zero() {
        Turn::NextRound
    } else {
        Turn::Now
    }
}

/// Note for the look of this thread whether its holder shows the listing whole, as far as it was asked.
fn showed(whole: bool) {
    NOW.set(NOW.get().map(|l| Look { whole, ..l }));
}

/// How long one holder of a listing of `bytes` may take in all.
fn look_time(bytes: u64) -> Duration {
    LOOK + LOOK_PAGE * bytes.div_ceil(DATA_LEAF as u64 * HASHES_PER_PAGE).min(100_000) as u32
}

/// How long a listing that isn't ours, with no proof found, waits for its next look: a few looks in its challenge window.
fn look_again(net: &Net) -> Duration {
    Duration::from_secs((net.block_seconds * 25).min(3600))
}

/// What a look at a listing came to.
#[derive(Debug, PartialEq)]
struct Outcome<T> {
    found: Option<T>,
    /// A holder was put off to the next round.
    put_off: bool,
    /// A holder's time ran out.
    late: bool,
    /// A holder showed the listing whole, as far as it was asked.
    shown: bool,
}

/// `f`, a look at a listing through its holder `peer`, whose answers may take `most` in all: after that every ask of it
/// ends at once.
fn in_time<T>(peer: &str, most: Duration, f: impl FnOnce() -> Option<T>) -> Outcome<T> {
    NOW.set(Some(Look { left: most, prompt: Duration::ZERO, whole: false }));
    let found = f();
    let Some(l) = NOW.take() else { return Outcome { found, put_off: false, late: false, shown: false } };
    if found.is_some() || l.whole {
        SLOW.lock().unwrap().remove(peer);
        return Outcome { found, put_off: false, late: false, shown: true };
    }
    note_waited(peer, l.prompt);
    let used = most.saturating_sub(l.left);
    if used * 2 > most {
        eprintln!("arc: a holder ({}) took {} s and didn't show a listed segment whole: left out for a while", &peer[..peer.len().min(12)], used.as_secs());
        note_slow(peer);
    }
    Outcome { found, put_off: false, late: l.left.is_zero(), shown: false }
}

/// Each of `holders` in turn: `f`, its look at a listing of `bytes`, until one finds something.
fn look<T>(holders: Vec<String>, bytes: u64, mut f: impl FnMut(&str) -> Option<T>) -> Outcome<T> {
    let mut all = Outcome { found: None, put_off: false, late: false, shown: false };
    for peer in in_turn(holders) {
        match turn(&peer) {
            Turn::Now => {}
            Turn::NextRound => {
                all.put_off = true;
                continue;
            }
            Turn::Rests => continue,
        }
        let r = in_time(&peer, look_time(bytes), || f(&peer));
        if r.found.is_some() {
            return r;
        }
        all.late |= r.late;
        all.shown |= r.shown;
    }
    all
}

/// Why a listing is in [`UNSERVED`].
const NOT_HANDED_OUT: &str = "no holder hands out its leaves";
const NOT_THE_CHAINS: &str = "it holds a block that isn't the source chain's";
const TOO_SLOW: &str = "its holder is too slow to show it in time";

struct Unserved {
    chain: &'static str,
    family: &'static str,
    why: &'static str,
    first: u64,
    last: u64,
    poster: block::Key,
    merge_mined: bool,
    /// When its holders were last asked.
    asked: Instant,
}

impl Unserved {
    fn of(p: &'static arcade_chain::params::ChainParams, family: u8, e: &block::CatalogEntry, why: &'static str) -> Unserved {
        let merge_mined = p.format.auxpow && family == segment::FAMILY_BLOCKS;
        Unserved { chain: p.key, family: crate::arcstats::family_name(family), why, first: e.first, last: e.last, poster: e.poster, merge_mined, asked: Instant::now() }
    }
}

/// After a look at a listing: one whose holder's time ran out is listed for the operator (arc.unserved), whatever its
/// family; one that was shown whole isn't any more, and its leaf hashes are done with.
fn note_look<T>(p: &'static arcade_chain::params::ChainParams, family: u8, e: &block::CatalogEntry, id: &Hash, r: &Outcome<T>) {
    if r.shown {
        UNSERVED.lock().unwrap().remove(id);
        KEPT.lock().unwrap().retain(|k, _| k.0 != *id);
    } else if r.late {
        let u = Unserved::of(p, family, e, TOO_SLOW);
        let (what, first, last) = (u.family, u.first, u.last);
        if UNSERVED.lock().unwrap().insert(*id, u).is_none() {
            eprintln!("arc: the holder of the listed {} {what} segment {first}..={last} is too slow to show it in time: going on later (arc.unserved lists such ones)", p.name);
        }
    }
}

/// arc.unserved: the listings of [`UNSERVED`] that still stand and weren't dealt with since.
pub fn unserved(listed: impl Fn(&Hash) -> bool) -> serde_json::Value {
    let done = CHECKED.lock().unwrap();
    let mut g = UNSERVED.lock().unwrap();
    g.retain(|id, _| listed(id) && !done.contains(id));
    json!({"segments": g.iter().map(|(id, u)| json!({"segment": hex::encode(id), "chain": u.chain, "family": u.family, "why": u.why, "first": u.first, "last": u.last,
                                                      "poster": hex::encode(u.poster), "merge_mined": u.merge_mined})).collect::<Vec<_>>()})
}

// ---------------- the mesh ----------------

/// On the link's tick: the asks waiting for this peer go out.
pub fn tick(link: &mut Link, frame: impl Fn(&str, Value) -> Frame) -> Result<(), LinkError> {
    let asks: Vec<Value> = OUTBOX.lock().unwrap().get_or_insert_with(HashMap::new).get_mut(&link.peer_id).map(|q| q.drain(..).collect()).unwrap_or_default();
    for a in asks {
        link.send(&frame("lq", a))?;
    }
    Ok(())
}

/// An answer from `peer`: kept when it is the first to an ask of that peer still waited for.
pub fn on_answer(peer: &str, head: &Value, blob: &[u8]) {
    let Some(id) = head["id"].as_u64() else { return };
    if let Some(a) = PENDING.lock().unwrap().get_mut(&(peer.to_string(), id)).filter(|a| a.is_none()) {
        *a = Some((head.clone(), blob.to_vec()));
    }
}

/// A peer's ask about a segment we hold: a page of its leaf hashes, or a run of its leaves with the path, from our
/// sealed copy. Nothing when we don't hold it.
pub fn serve(node: &Node, net: &Net, link: &mut Link, head: &Value, frame: impl Fn(&str, Value) -> Frame) -> Result<(), LinkError> {
    let id = head["id"].as_u64().unwrap_or(0);
    let Some(seg) = head["seg"].as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| <Hash>::try_from(b).ok()) else { return Ok(()) };
    let Some(r) = crate::arcseal::replicas(node, net).into_iter().find(|r| r.segment == seg) else { return Ok(()) };
    let (first, count) = (head["first"].as_u64().unwrap_or(0), head["count"].as_u64().unwrap_or(0));
    let me = node.identity.verifying_key().to_bytes();
    match head["kind"].as_str() {
        Some("h") => {
            let end = first.saturating_add(count.min(HASHES_PER_PAGE)).min(r.leaves);
            if first >= end {
                return Ok(());
            }
            // The same bytes the old data.hashes file held for this page, rebuilt from the sealed leaves.
            let Ok(blob) = r.data_hash_page(&me, first, end - first) else { return Ok(()) };
            let mut f = frame("la", json!({"id": id, "leaves": r.leaves}));
            f.blob = blob;
            link.send(&f)
        }
        Some("r") if (1..=LEAVES_PER_RUN).contains(&count) && first + count <= r.leaves => {
            let mut blob = Vec::with_capacity(count as usize * DATA_LEAF);
            for i in first..first + count {
                match r.data_leaf(&me, i) {
                    Ok(l) => blob.extend_from_slice(&l),
                    Err(_) => return Ok(()),
                }
            }
            let Ok(path) = r.data_run_path(&me, first, count) else { return Ok(()) };
            let mut f = frame("la", json!({"id": id, "first": first, "path": path.iter().map(hex::encode).collect::<Vec<_>>()}));
            f.blob = blob;
            link.send(&f)
        }
        _ => Ok(()),
    }
}

/// Ask `peer` and wait for the answer. An ask given up on leaves nothing behind: not in the peer's queue, and an answer
/// that comes later isn't taken in. A peer with no link now can't answer: nothing is waited for, and nothing counted
/// against it for when it is back.
fn ask(peer: &str, req: Value) -> Option<(Value, Vec<u8>)> {
    let wait = NOW.get().map_or(WAIT, |l| l.left.min(WAIT));
    if wait.is_zero() || !crate::crvia::linked(peer) {
        showed(false);
        return None;
    }
    let t0 = Instant::now();
    let a = ask_within(peer, req, TAKE, wait);
    let took = t0.elapsed();
    NOW.set(NOW.get().map(|l| Look { left: l.left.saturating_sub(took), prompt: l.prompt + took.min(PROMPT), whole: l.whole && a.is_some() }));
    note_waited(peer, took.saturating_sub(PROMPT));
    a
}

fn ask_within(peer: &str, mut req: Value, take: Duration, wait: Duration) -> Option<(Value, Vec<u8>)> {
    let id = u64::from_le_bytes(arcade_mesh::random::bytes());
    req["id"] = json!(id);
    let key = (peer.to_string(), id);
    PENDING.lock().unwrap().insert(key.clone(), None);
    OUTBOX.lock().unwrap().get_or_insert_with(HashMap::new).entry(peer.to_string()).or_default().push_back(req);
    let queued = || OUTBOX.lock().unwrap().as_ref().and_then(|o| o.get(peer)).is_some_and(|q| q.iter().any(|r| r["id"] == id));
    let t0 = Instant::now();
    while t0.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(200).min(wait));
        if PENDING.lock().unwrap().get(&key).is_some_and(|a| a.is_some()) || (t0.elapsed() >= take && queued()) {
            break;
        }
    }
    if let Some(o) = OUTBOX.lock().unwrap().as_mut() {
        if let Some(q) = o.get_mut(peer) {
            q.retain(|r| r["id"] != id);
            if q.is_empty() {
                o.remove(peer);
            }
        }
    }
    PENDING.lock().unwrap().remove(&key).flatten()
}

/// A run of `count` leaves from `first` of segment `seg`, from `peer`, checked against the segment's root.
fn run_from(peer: &str, seg: &Hash, root: &Hash, bytes: u64, first: u64, count: u64) -> Option<Run> {
    let run = asked_run(peer, seg, root, bytes, first, count);
    if run.is_none() {
        showed(false);
    }
    run
}

fn asked_run(peer: &str, seg: &Hash, root: &Hash, bytes: u64, first: u64, count: u64) -> Option<Run> {
    let (h, blob) = ask(peer, json!({"seg": hex::encode(seg), "kind": "r", "first": first, "count": count}))?;
    if blob.len() != count as usize * DATA_LEAF {
        return None;
    }
    let leaves: Vec<[u8; DATA_LEAF]> = blob.chunks_exact(DATA_LEAF).map(|c| c.try_into().expect("a leaf")).collect();
    let path: Vec<Hash> = h["path"].as_array()?.iter().map(|p| hex::decode(p.as_str()?).ok()?.try_into().ok()).collect::<Option<_>>()?;
    let run = Run { first: h["first"].as_u64()?, leaves, path };
    (run.first == first && run.leaves.len() as u64 == count && run.proves(root, bytes)).then_some(run)
}

/// The run of leaves that holds bytes `at .. at + len` of the segment.
fn bytes_from(peer: &str, seg: &Hash, root: &Hash, total: u64, at: u64, len: u64) -> Option<Run> {
    let (first, n) = segment::leaves_of(at, len);
    run_from(peer, seg, root, total, first, n)
}

// ---------------- the watch ----------------

/// The leaf hashes of segment bytes held in memory.
fn leaf_hashes(data: &[u8]) -> Vec<Hash> {
    data.chunks(DATA_LEAF)
        .map(|c| {
            let mut l = [0u8; DATA_LEAF];
            l[..c.len()].copy_from_slice(c);
            merkle::leaf_hash(&l)
        })
        .collect()
}

/// Where two lists of leaf hashes first differ.
pub fn first_difference(ours: &[Hash], theirs: &[Hash]) -> Option<u64> {
    let n = ours.len().min(theirs.len());
    (0..n).find(|&i| ours[i] != theirs[i]).map(|i| i as u64).or((ours.len() != theirs.len()).then_some(n as u64))
}

/// The height whose block holds byte `at` of a segment, by its own table (`row(h)` reads the row of height `h`):
/// the last height whose block starts at or before it.
pub fn height_holding(first: u64, last: u64, at: u64, mut row: impl FnMut(u64) -> Option<u64>) -> Option<u64> {
    let (mut lo, mut hi) = (first, last);
    if row(first)? > at {
        return Some(first);
    }
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if row(mid)? <= at {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Some(lo)
}

/// Every ten minutes: listed segments of blocks of the chains kept here, against our own roots.
pub fn start(node: std::sync::Arc<Node>) {
    let _ = std::thread::Builder::new().name("arc fraud watch".into()).spawn(move || loop {
        // Every 10 minutes, or 10 blocks on a faster test chain: well inside a segment's challenge window (§15 step 11).
        let every = crate::arcsvc::svc().map_or(600, |s| (s.net().block_seconds * 10).clamp(10, 600));
        std::thread::sleep(Duration::from_secs(every));
        let began = std::time::Instant::now();
        if let Err(e) = watch(&node) {
            eprintln!("arc: fraud watch: {e}");
        }
        // The CPU level's share (crate::cpu): a weak machine rests in proportion to the watch's work.
        std::thread::sleep(crate::cpu::rest_for(began.elapsed()));
    });
}

fn watch(node: &Node) -> Result<(), String> {
    let Some(svc) = crate::arcsvc::svc() else { return Ok(()) };
    let net = svc.net();
    let reg = svc.registry();
    let _ = unserved(|id| reg.catalog().get(id).is_some()); // the ones gone since are forgotten
    KEPT.lock().unwrap().retain(|k, _| reg.catalog().get(&k.0).is_some() && !CHECKED.lock().unwrap().contains(&k.0));
    LOOKED.lock().unwrap().retain(|id, t| t.elapsed() < look_again(&net) && reg.catalog().get(id).is_some());
    let looked = |id: &Hash| LOOKED.lock().unwrap().contains_key(id);
    ROUND.set(ROUND_SLOW);
    for p in crate::arcseg::kept(node, &net, svc.next_height()) {
        if crate::arcsvc::runs(p) || crate::borrow::is_borrowed(p.key) {
            continue;
        }
        // The coins family (§15 step 12): a listed record that isn't ours, proved wrong by its own making transaction.
        for (first, last, l) in reg.catalog().spans(p.key, segment::FAMILY_COINS) {
            let Some(l) = l else { continue };
            if CHECKED.lock().unwrap().contains(&l.id) || looked(&l.id) {
                continue;
            }
            let Some((bytes, root)) = crate::arcseg::root_of(node, p, segment::FAMILY_COINS, first, last) else { continue };
            if (bytes, root) == (l.entry.bytes, l.entry.root) {
                CHECKED.lock().unwrap().insert(l.id);
                continue;
            }
            if oversized(p, &l.entry, &l.id, bytes) {
                continue;
            }
            if crate::sealflow::mismatch(&format!("{} coins {first}", p.key)) {
                eprintln!("arc: the listed {} coins segment {first}..={last} isn't the one this arcade makes: looking for the proof", p.name);
            }
            let mut holders: Vec<String> = reg.all_replicas().iter().filter(|r| r.1 == l.id).map(|r| hex::encode(r.2)).collect();
            let poster = hex::encode(l.entry.poster);
            if !holders.contains(&poster) {
                holders.push(poster);
            }
            let r = look(holders, l.entry.bytes, |peer| investigate_coins(node, p, &l.entry, &l.id, peer));
            note_look(p, segment::FAMILY_COINS, &l.entry, &l.id, &r);
            match (r.found, r.put_off) {
                (Some(proof), _) => {
                    eprintln!("arc: {} coins record of block {} is wrong (entry {}): fraud proof posted", p.name, proof.height, proof.entry);
                    if crate::arcseg::post(Item::BadCoins(Box::new(proof))) {
                        CHECKED.lock().unwrap().insert(l.id);
                    }
                }
                // (Its holders may have been away.)
                (None, false) => {
                    LOOKED.lock().unwrap().insert(l.id, Instant::now());
                }
                (None, true) => {}
            }
        }
        // The ord journal (§15 step 13): a listed record that isn't ours, proved wrong where its row is a one-piece
        // inscription's.
        for (first, last, l) in reg.catalog().spans(p.key, segment::FAMILY_ORD) {
            let Some(l) = l else { continue };
            // One that isn't ours is looked into again every ORD_AGAIN until its proof is found: its holders may have
            // been away.
            if CHECKED.lock().unwrap().contains(&l.id) || ORD_LOOKED.lock().unwrap().get(&l.id).is_some_and(|t| t.elapsed() < ORD_AGAIN) {
                continue;
            }
            let Some((bytes, root)) = crate::arcseg::root_of(node, p, segment::FAMILY_ORD, first, last) else { continue };
            if (bytes, root) == (l.entry.bytes, l.entry.root) {
                CHECKED.lock().unwrap().insert(l.id);
                continue;
            }
            if oversized(p, &l.entry, &l.id, bytes) {
                continue;
            }
            if crate::sealflow::mismatch(&format!("{} ord {first}", p.key)) {
                eprintln!("arc: the listed {} ord segment {first}..={last} isn't the one this arcade makes: looking for the proof", p.name);
            }
            let mut holders: Vec<String> = reg.all_replicas().iter().filter(|r| r.1 == l.id).map(|r| hex::encode(r.2)).collect();
            let poster = hex::encode(l.entry.poster);
            if !holders.contains(&poster) {
                holders.push(poster);
            }
            let r = look(holders, l.entry.bytes, |peer| investigate_ord(node, p, &l.entry, &l.id, peer));
            note_look(p, segment::FAMILY_ORD, &l.entry, &l.id, &r);
            match (r.found, r.put_off) {
                (Some(proof), _) => {
                    eprintln!("arc: {} ord record of block {} is wrong (row {}): fraud proof posted", p.name, proof.height, proof.entry);
                    if crate::arcseg::post(Item::BadOrd(Box::new(proof))) {
                        CHECKED.lock().unwrap().insert(l.id);
                    }
                    ORD_LOOKED.lock().unwrap().insert(l.id, Instant::now());
                }
                (None, false) => {
                    ORD_LOOKED.lock().unwrap().insert(l.id, Instant::now());
                }
                (None, true) => {}
            }
        }
        for (first, last, l) in reg.catalog().spans(p.key, segment::FAMILY_BLOCKS) {
            let Some(l) = l else { continue };
            if CHECKED.lock().unwrap().contains(&l.id) || looked(&l.id) || UNSERVED.lock().unwrap().get(&l.id).is_some_and(|u| u.why != TOO_SLOW && u.asked.elapsed() < ASK_AGAIN) {
                continue;
            }
            // Each listing judged in its own form: a merge-mined chain's blocks listed from rules version 10 are
            // canonical (no AuxPoW, docs/ARC-ROOTS.md).
            let kind = crate::arcseg::listed_kind(segment::FAMILY_BLOCKS, l.canon);
            let Some((bytes, root)) = crate::arcseg::root_of(node, p, kind, first, last) else { continue };
            if (bytes, root) == (l.entry.bytes, l.entry.root) {
                // Ours is the listed root in canonical form, but held here only in raw form (sealed before rules
                // version 10): sealed again in canonical form, the raw replica of the same heights set aside.
                if l.canon && adopt_due(&l.id) {
                    match reseal_canonical(node, &net, &reg, p, &l.entry, &l.id) {
                        Ok(Resealed { sealed, raw_kept }) => {
                            if sealed {
                                eprintln!("arc: {} blocks {first}..={last}: sealed again in canonical form (rules version 10)", p.name);
                            }
                            if raw_kept {
                                continue; // looked at again next round, until the chain lets the raw replica go
                            }
                        }
                        Err(why) => {
                            eprintln!("arc: {} blocks {first}..={last}: not sealed in canonical form yet: {why}", p.name);
                            continue;
                        }
                    }
                }
                CHECKED.lock().unwrap().insert(l.id);
                continue;
            }
            if oversized(p, &l.entry, &l.id, bytes) {
                continue;
            }
            if crate::sealflow::mismatch(&format!("{} blocks {first}", p.key)) {
                eprintln!("arc: the listed {} segment {first}..={last} isn't the one this arcade makes: looking for the proof", p.name);
            }
            // Its replicas' owners, and its poster: in its challenge window nobody is registered yet, but the poster
            // made the root from the data.
            let mut holders: Vec<String> = reg.all_replicas().iter().filter(|r| r.1 == l.id).map(|r| hex::encode(r.2)).collect();
            let poster = hex::encode(l.entry.poster);
            if !holders.contains(&poster) {
                holders.push(poster);
            }
            let mut holders = in_turn(holders);
            holders.retain(|p| turn(p) != Turn::Rests);
            let now: Vec<&String> = holders.iter().filter(|p| turn(p) == Turn::Now).collect();
            if now.is_empty() && !holders.is_empty() {
                continue; // the next round
            }
            // A holder that hands out nothing can't be checked against: its leaves are demanded on the chain (§2.4).
            let reachable = now.iter().any(|peer| ask(peer, json!({"seg": hex::encode(l.id), "kind": "h", "first": 0, "count": 1})).is_some_and(|a| !a.1.is_empty()));
            // On a merge-mined chain the same block can carry other, equally valid AuxPoW: the coin's own nodes don't
            // agree byte for byte (Flopcoin 2026-12-06: blocks in 330000..=349999, 360000..=379999 and
            // 580000..=599999 differed between its P2P peers). The listed form is taken over when every differing
            // block is the same block (id, transactions) with a valid proof; ours, sealed already, is set aside.
            // Only a raw listing: a canonical one (rules version 10) can't differ from ours by AuxPoW.
            if p.format.auxpow && !l.canon && reachable && adopt_due(&l.id) {
                match adopt_listed(node, &net, p, &l.entry, &l.id, &holders) {
                    Ok(n) => {
                        if n > 0 {
                            eprintln!("arc: {} blocks {first}..={last}: took the listed form of {n} merge-mined block(s) (same blocks, other AuxPoW), sealed", p.name);
                        }
                        CHECKED.lock().unwrap().insert(l.id);
                        continue;
                    }
                    Err(why) => eprintln!("arc: {} blocks {first}..={last}: the listed form not taken: {why}", p.name),
                }
            }
            // Nobody hands it out, so nothing shows whether it is bad. Its leaves aren't demanded on the chain by itself:
            // whoever holds the data can answer, which leaves the listing as it was and costs the arcade that asked its
            // draw weight for an audit period, and every arcade here would ask. It is listed for the operator
            // (arc.unserved), who can (arc.reveal), and asked for again after ASK_AGAIN. (On a merge-mined chain a root that
            // differs from ours may also be other, equally valid AuxPoW: ARCADE #11, the JB20B, for Flopcoin 539930.)
            if !reachable {
                let mut m = UNSERVED.lock().unwrap();
                // (While a slow holder rests, nothing new is known of it.)
                let why = m.get(&l.id).filter(|_| holders.is_empty()).map_or(NOT_HANDED_OUT, |u| u.why);
                if m.insert(l.id, Unserved::of(p, segment::FAMILY_BLOCKS, &l.entry, why)).is_none() {
                    eprintln!("arc: no holder of the listed {} segment {first}..={last} hands out its leaves: asking again later (arc.unserved lists such ones)", p.name);
                }
                continue;
            }
            UNSERVED.lock().unwrap().retain(|id, u| *id != l.id || u.why == TOO_SLOW);
            let r = look(holders, l.entry.bytes, |peer| investigate(node, p, &l.entry, &l.id, peer, kind));
            note_look(p, segment::FAMILY_BLOCKS, &l.entry, &l.id, &r);
            match (r.found, r.put_off) {
                (Some(proof), _) if !proof_made(p, &l.entry, &proof) => {
                    // Shown as the listings nobody hands out are: the operator's to judge.
                    eprintln!("arc: {} block {} in the listed segment isn't the source chain's: arc.unserved lists it", p.name, proof.height);
                    UNSERVED.lock().unwrap().insert(l.id, Unserved::of(p, segment::FAMILY_BLOCKS, &l.entry, NOT_THE_CHAINS));
                }
                (Some(proof), _) => {
                    eprintln!("arc: {} block {} in the listed segment isn't the source chain's: fraud proof posted", p.name, proof.height);
                    if crate::arcseg::post(Item::BadHeader(Box::new(proof))) {
                        CHECKED.lock().unwrap().insert(l.id);
                    }
                }
                (None, false) => {
                    LOOKED.lock().unwrap().insert(l.id, Instant::now());
                }
                (None, true) => {}
            }
        }
    }
    Ok(())
}

/// Whether arcades make a proof of this header: its block id is the usual one (Format::block_id).
fn proof_made(p: &arcade_chain::params::ChainParams, e: &block::CatalogEntry, f: &BadHeader) -> bool {
    let Some(units) = e.bytes.checked_sub(segment::table_bytes(e.last - e.first + 1)) else { return false };
    let version = f.row.row(segment::row_at(units, e.first, f.height)).and_then(|at| f.header.bytes(at, 4)).and_then(|b| b.try_into().ok()).map(i32::from_le_bytes);
    !p.format.carried_id && version.is_some_and(|v| v >= p.format.scrypt_id_below_version)
}

/// The entries of a coins record, each with its end (from the record's start): (entry, bytes from the start to its end).
fn coins_entries(rec: &[u8]) -> Option<Vec<(arcade_arc::registry::CoinsEntry, u64)>> {
    let run = Run::of_bytes(rec);
    let n = u32::from_le_bytes(rec.get(..4)?.try_into().ok()?);
    let mut out = Vec::new();
    let mut at = 4u64;
    for k in 0..n {
        let e = arcade_arc::registry::coins_entry(&run, 0, k)?;
        at += 53 + e.script.len() as u64;
        out.push((e, at));
    }
    Some(out)
}

/// From one holder: the proof that a coins record in the segment is wrong, if one is (§15 step 12). The first leaf
/// that differs from ours, the record holding it, its first entry unlike ours, and that coin's making transaction
/// with its block's header and Merkle path, from this arcade's own copy of the chain.
/// A listed segment of a record family (coins, a journal) whose root isn't ours: from `peer`, the first height whose
/// record differs, with its table row run, the record's start, their record (as far as a proof can carry) and ours.
struct Differing {
    height: u64,
    row_run: Run,
    start: u64,
    theirs: Vec<u8>,
    ours: Vec<u8>,
}

/// The leaf hashes of a listed segment from `peer`, page by page, checked against its root: only of one near the size
/// ours has here (`kind`: the form its units are made in), since the size it was listed with is its poster's word.
fn their_hashes(node: &Node, p: &arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash, peer: &str, kind: u8) -> Option<Arc<Vec<Hash>>> {
    let (ours, _) = crate::arcseg::root_of(node, p, kind, e.first, e.last)?;
    if !near_size(e.bytes, ours) {
        eprintln!("arc: the listed {} segment {}..={} says {} bytes where ours has {ours}: not fetched", p.name, e.first, e.last, e.bytes);
        return None;
    }
    let n = e.bytes.div_ceil(DATA_LEAF as u64);
    go_on(seg, peer, n, &e.root, |first| ask(peer, json!({"seg": hex::encode(seg), "kind": "h", "first": first, "count": HASHES_PER_PAGE})).map(|a| a.1))
}

/// The `n` leaf hashes of a segment from `peer`, from where the last look at it stopped ([`KEPT`]). None while some are
/// missing, or when they aren't the leaves of `root`: then its next look starts anew. Once they are here, any holder will do.
fn go_on(seg: &Hash, peer: &str, n: u64, root: &Hash, page: impl FnMut(u64) -> Option<Vec<u8>>) -> Option<Arc<Vec<Hash>>> {
    let had = {
        let mut m = KEPT.lock().unwrap();
        if let Some(k) = m.iter_mut().find(|(k, v)| k.0 == *seg && v.whole).map(|x| x.1) {
            k.at = Instant::now();
            return Some(k.hashes.clone());
        }
        m.remove(&(*seg, peer.to_string()))
    };
    let mut theirs = had.map(|k| Arc::unwrap_or_clone(k.hashes)).unwrap_or_default();
    let whole = hash_pages(n, &mut theirs, page).is_some();
    if theirs.is_empty() || (whole && merkle::root(&theirs).ok()? != *root) {
        return None;
    }
    theirs.shrink_to_fit(); // KEPT_HASHES counts what is held
    let theirs = Arc::new(theirs);
    let mut m = KEPT.lock().unwrap();
    if whole {
        m.retain(|k, _| k.0 != *seg);
    }
    if theirs.len() <= KEPT_HASHES {
        while m.len() >= KEPT_LISTS || m.values().map(|k| k.hashes.len()).sum::<usize>() + theirs.len() > KEPT_HASHES {
            let Some(oldest) = m.iter().min_by_key(|x| x.1.at).map(|x| x.0.clone()) else { break };
            m.remove(&oldest);
        }
        m.insert((*seg, peer.to_string()), Kept { hashes: theirs.clone(), whole, at: Instant::now() });
    }
    whole.then_some(theirs)
}

/// The rest of `n` leaf hashes after the ones in `theirs`, page by page (`page(first)` asks for one), each page whole as
/// [`serve`] sends it: an answer of fewer hashes ends it.
fn hash_pages(n: u64, theirs: &mut Vec<Hash>, mut page: impl FnMut(u64) -> Option<Vec<u8>>) -> Option<()> {
    while (theirs.len() as u64) < n {
        let first = theirs.len() as u64;
        let blob = page(first)?;
        if blob.len() as u64 != 32 * HASHES_PER_PAGE.min(n - first) {
            return None;
        }
        theirs.extend(blob.chunks_exact(32).map(|c| <Hash>::try_from(c).expect("32 bytes")));
    }
    Some(())
}

/// Whether a listing is far bigger than the segment made here (`ours` bytes): not fetched to be compared, and never
/// attested here (its root isn't ours). Its leaves aren't demanded on the chain either (see [`watch`]).
fn oversized(p: &arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash, ours: u64) -> bool {
    if near_size(e.bytes, ours) {
        return false;
    }
    if CHECKED.lock().unwrap().insert(*seg) {
        eprintln!("arc: the listed {} segment {}..={} says {} bytes where ours has {ours}: not the one this arcade makes, and too big to compare", p.name, e.first, e.last, e.bytes);
    }
    true
}

/// Whether a listed size is one worth comparing with ours: at most twice as much, and some.
fn near_size(listed: u64, ours: u64) -> bool {
    listed <= ours.saturating_mul(2).saturating_add(MAX_BODY)
}

/// The most bytes one block of a segment is fetched for.
const MAX_BODY: u64 = 64 << 20;

/// The bytes of a unit from `start` to `end` of a segment whose units end at `units_end`, as its own table says: None
/// when they can't be a unit's (that table is its poster's word, too).
fn unit_span(start: u64, end: u64, units_end: u64, least: u64) -> Option<u64> {
    let n = end.checked_sub(start)?;
    (end <= units_end && (least..=MAX_BODY).contains(&n)).then_some(n)
}

fn differing_record(node: &Node, p: &arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash, peer: &str, family: u8) -> Option<Differing> {
    let theirs = their_hashes(node, p, e, seg, peer, family)?;
    showed(true);
    let mut data = Vec::new();
    let mut sizes = Vec::new();
    let mut ours_by_h = Vec::new();
    for h in e.first..=e.last {
        let u = crate::arcseg::unit_bytes(node, p, family, h as u32)?;
        sizes.push(u.len() as u64);
        data.extend_from_slice(&u);
        ours_by_h.push(u);
    }
    data.extend(segment::table(&sizes));
    let at = first_difference(&leaf_hashes(&data), &theirs)? * DATA_LEAF as u64;
    let data_bytes = e.bytes.checked_sub(segment::table_bytes(e.last - e.first + 1))?;
    let row = |h: u64| bytes_from(peer, seg, &e.root, e.bytes, segment::row_at(data_bytes, e.first, h), segment::ROW).and_then(|r| r.row(segment::row_at(data_bytes, e.first, h)));
    let height = if at >= data_bytes { (e.first + (at - data_bytes) / segment::ROW).min(e.last) } else { height_holding(e.first, e.last, at, row)? };
    let rows_at = segment::row_at(data_bytes, e.first, height);
    let row_run = bytes_from(peer, seg, &e.root, e.bytes, rows_at, if height == e.last { segment::ROW } else { 2 * segment::ROW })?;
    let start = row_run.row(rows_at)?;
    let end = if height == e.last { data_bytes } else { row_run.row(rows_at + segment::ROW)? };
    let most = (block::MAX_COINS_PROOF_LEAVES as u64 - 2) * DATA_LEAF as u64;
    let take = unit_span(start, end, data_bytes, 1)?.min(most);
    let rec_run = bytes_from(peer, seg, &e.root, e.bytes, start, take)?;
    let theirs_rec = rec_run.bytes(start, take)?;
    Some(Differing { height, row_run, start, theirs: theirs_rec, ours: ours_by_h[(height - e.first) as usize].clone() })
}

/// The making transaction of `txid` from this arcade's copy of the chain: (raw, height, its block's header, index,
/// Merkle path).
fn made_by(node: &Node, p: &arcade_chain::params::ChainParams, txid: &Hash256) -> Option<(Vec<u8>, u32, Vec<u8>, usize, Vec<Hash>)> {
    let (raw, bh) = node.chain.tx_raw(p, txid).ok().flatten()?;
    let made_at = node.chain.block_height_of(p.chain_no, bh).ok()??;
    let bid = node.chain.hash_at(p.chain_no, made_at).ok()??;
    let braw = node.chain.block_raw(p.chain_no, &bid).ok()??;
    let blk = arcade_chain::Block::parse_with(&braw, &p.format).ok()?;
    let ids: Vec<Hash256> = blk.txs.iter().map(|x| x.txid).collect();
    let index = ids.iter().position(|x| x == txid)?;
    Some((raw, made_at, braw[..80].to_vec(), index, merkle_path(&ids, index)))
}

/// From one holder: the proof that an ord journal row in the segment is wrong, if one is provable (§15 step 13): the
/// first row of the first differing record that isn't ours, when it is a one-piece inscription's row.
fn investigate_ord(node: &Node, p: &arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash, peer: &str) -> Option<block::BadOrd> {
    let d = differing_record(node, p, e, seg, peer, segment::FAMILY_ORD)?;
    let (theirs, ours) = (Run::of_bytes(&d.theirs), Run::of_bytes(&d.ours));
    let n = u32::from_le_bytes(d.theirs.get(..4)?.try_into().ok()?);
    let mut at = 4u64;
    for k in 0..n {
        let Some(t) = arcade_arc::registry::journal_row(&theirs, 0, k) else { break };
        at += 1 + t.0.len() as u64 + 4 + t.1.len() as u64 + 1 + t.2.as_ref().map_or(0, |v| 4 + v.len() as u64);
        if arcade_arc::registry::journal_row(&ours, 0, k).as_ref() == Some(&t) {
            continue;
        }
        let claim = (t.0 == "ord.v1.insc").then(|| t.2.as_deref().and_then(crate::arcsvc::ord_claim)).flatten();
        let Some(claim) = claim else {
            eprintln!("arc: {} ord record of block {} differs at a row no proof reaches yet: left to the weight behind it", p.name, d.height);
            return None;
        };
        let Some((raw, made_at, header, index, path)) = made_by(node, p, &Hash256(claim.txid)) else {
            eprintln!("arc: {} ord record of block {} names transaction {} that this arcade doesn't have", p.name, d.height, Hash256(claim.txid).to_hex());
            return None;
        };
        let record = bytes_from(peer, seg, &e.root, e.bytes, d.start, at)?;
        return Some(block::BadOrd { segment: *seg, height: d.height, row: d.row_run, record, entry: k, at: made_at as u64, header, tx: raw, index: index as u64, path });
    }
    None
}

fn investigate_coins(node: &Node, p: &arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash, peer: &str) -> Option<block::BadCoins> {
    let d = differing_record(node, p, e, seg, peer, segment::FAMILY_COINS)?;
    let (height, row_run, start, theirs_rec) = (d.height, d.row_run, d.start, d.theirs);
    let ours = coins_entries(&d.ours)?;
    // Their entries as far as the run reaches, each against ours.
    let mut k = 0u32;
    let mut entry_end = None;
    let their_n = u32::from_le_bytes(theirs_rec.get(..4)?.try_into().ok()?);
    let mut pos = 4u64;
    while k < their_n {
        let Some(t) = arcade_arc::registry::coins_entry(&Run::of_bytes(&theirs_rec), 0, k) else { break };
        pos += 53 + t.script.len() as u64;
        if ours.get(k as usize).map(|o| &o.0) != Some(&t) {
            entry_end = Some((t, pos));
            break;
        }
        k += 1;
    }
    let Some((t, len)) = entry_end else {
        eprintln!("arc: {} coins record of block {height} differs only past what a proof can carry, or in its count: left to reveal demands", p.name);
        return None;
    };
    // The coin's making transaction, from our own copy of the chain.
    let txid = Hash256(t.txid);
    let Some((raw, made_at, header, index, path)) = made_by(node, p, &txid) else {
        eprintln!("arc: {} coins record of block {height} names transaction {} that this arcade doesn't have: left to reveal demands", p.name, txid.to_hex());
        return None;
    };
    let record = bytes_from(peer, seg, &e.root, e.bytes, start, len)?;
    Some(block::BadCoins {
        segment: *seg,
        height,
        row: row_run,
        record,
        entry: k,
        at: made_at as u64,
        header,
        tx: raw,
        index: index as u64,
        path,
    })
}

/// Listed segments the listed form was last tried for (once an hour each: a holder may be slow or away).
static ADOPT_TRIED: Mutex<Option<HashMap<Hash, Instant>>> = Mutex::new(None);

fn adopt_due(seg: &Hash) -> bool {
    let mut m = ADOPT_TRIED.lock().unwrap();
    let m = m.get_or_insert_with(HashMap::new);
    if m.get(seg).is_some_and(|t| t.elapsed() < Duration::from_secs(3600)) {
        return false;
    }
    m.insert(*seg, Instant::now());
    true
}

/// Is `theirs` the same block as `ours` (block `height`, id `id`) in another merge-mined form? Same header, the same
/// transactions byte for byte, the same signature and trailing bytes; only the AuxPoW differs, and theirs proves the
/// header's work under the chain's own rules.
pub fn same_block_other_auxpow(p: &arcade_chain::params::ChainParams, height: u32, id: &Hash256, ours: &[u8], theirs: &[u8]) -> Result<(), String> {
    let a = arcade_chain::Block::parse_with(ours, &p.format).map_err(|e| format!("block {height} here: {e}"))?;
    let b = arcade_chain::Block::parse_with(theirs, &p.format).map_err(|e| format!("listed block {height}: {e}"))?;
    if a.id != *id || b.id != *id {
        return Err(format!("block {height}: another block (id)"));
    }
    if a.header.encode() != b.header.encode() || b.computed_merkle_root() != b.header.merkle_root {
        return Err(format!("block {height}: another header or merkle root"));
    }
    if a.txs.len() != b.txs.len() || a.txs.iter().zip(&b.txs).any(|(x, y)| x.raw != y.raw) || a.sig != b.sig || a.extra != b.extra {
        return Err(format!("block {height}: other transactions"));
    }
    let aux = b.auxpow.as_ref().ok_or_else(|| format!("listed block {height}: no AuxPoW"))?;
    if !p.format.auxpow {
        return Err("not a merge-mined chain".into());
    }
    arcade_chain::params::check_auxpow_proof(p, &b.header, b.id, aux, height).map_err(|e| format!("listed block {height}'s AuxPoW: {e}"))
}

/// The largest listed segment taken over this way: its bytes are held in memory while they are checked, and they come
/// over the mesh a run (63 kB) at a time. A larger one is left as it was before (asked again every round).
const ADOPT_MOST_BYTES: u64 = 256 << 20;
/// The longest the fetch of one listed segment may take (the fraud watch does nothing else meanwhile).
const ADOPT_FETCH_MOST: Duration = Duration::from_secs(1_800);

/// The listed segment's bytes from its `holders`, run by run, each run checked against the listed root. A holder
/// that doesn't hand out a run isn't asked again (each ask waits WAIT for its answer), and the whole fetch has its
/// time limit.
fn listed_bytes(e: &block::CatalogEntry, seg: &Hash, holders: &[String]) -> Result<Vec<u8>, String> {
    if e.bytes > ADOPT_MOST_BYTES {
        return Err(format!("the segment holds {} bytes, more than is taken over in one piece ({ADOPT_MOST_BYTES})", e.bytes));
    }
    let leaves = e.bytes.div_ceil(DATA_LEAF as u64);
    let mut data = Vec::new();
    let mut first = 0u64;
    let mut asked: Vec<&String> = holders.iter().collect();
    // (Each run is checked by itself, so the next holder goes on where a slow one is left.)
    let each = (ADOPT_FETCH_MOST / holders.len().max(1) as u32).max(Duration::from_secs(300));
    let (began, mut since) = (Instant::now(), Instant::now());
    while first < leaves {
        let n = LEAVES_PER_RUN.min(leaves - first);
        if began.elapsed() > ADOPT_FETCH_MOST {
            // The one asked last rests, so another is asked first the next time.
            if let Some(peer) = asked.first() {
                note_slow(peer);
            }
            return Err(format!("the holders took too long (leaves {first} of {leaves} in {} s)", began.elapsed().as_secs()));
        }
        let Some(peer) = asked.first().copied() else { return Err(format!("no holder handed out leaves {first}..{}", first + n)) };
        match run_from(peer, seg, &e.root, e.bytes, first, n) {
            Some(run) => {
                for l in &run.leaves {
                    data.extend_from_slice(l);
                }
                first += n;
                if since.elapsed() > each && asked.len() > 1 {
                    asked.remove(0);
                    since = Instant::now();
                }
            }
            None => {
                asked.remove(0);
                since = Instant::now();
            }
        }
    }
    data.truncate(e.bytes as usize);
    Ok(data)
}

/// Take over a listed blocks segment's form of merge-mined blocks that differ from ours only in their AuxPoW. Only
/// for a segment this arcade sealed in its own form already (the same heights, another root): its bytes are fetched
/// from the holders (checked against the listed root), every block that differs is checked to be the same block with
/// a valid proof, the listed form is sealed (its replica then counts for the listed segment), and ours is set aside.
/// The number of blocks taken over.
fn adopt_listed(node: &Node, net: &arcade_arc::params::Net, p: &'static arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash, holders: &[String]) -> Result<usize, String> {
    let mine = crate::arcseal::replicas(node, net);
    let ours = mine.iter().find(|r| r.chain == p.key && r.family == segment::FAMILY_BLOCKS && r.first == e.first && r.last == e.last && r.segment != *seg).cloned();
    // The listed form is sealed here already (seal_with checked it against the listed root), yet the root made here
    // isn't the listed one: a swap that stopped part way (the arcade stopped, or the move was refused, between the
    // seal and the steps after it). Finished here: with both forms in sealed/ ours was never set aside, and with the
    // old root still kept the watch asked the holders about this segment every round for good.
    if mine.iter().any(|r| r.segment == *seg && r.root == e.root) {
        if let Some(ours) = &ours {
            let aside = crate::arcseal::set_aside(node, net, ours)?;
            eprintln!("arc: {} {}..={}: the listed form is sealed here; our own form set aside in {}", p.name, e.first, e.last, aside.display());
        }
        crate::arcseg::prune_sealed(node, p, e.first, e.last);
        crate::arcseg::forget_roots(node, p, segment::FAMILY_BLOCKS, e.first, e.last);
        return Ok(0);
    }
    let ours = ours.ok_or("this arcade hasn't sealed those heights in its own form (sealing goes on first)")?;
    if crate::arcseal::sealing().is_some() {
        return Err("a segment is being sealed: next round".into());
    }
    if !near_size(e.bytes, ours.leaves.saturating_mul(DATA_LEAF as u64)) {
        return Err(format!("it is listed as {} bytes, far more than ours", e.bytes));
    }
    let data = listed_bytes(e, seg, holders)?;
    let count = e.last - e.first + 1;
    let block_bytes = e.bytes.checked_sub(segment::table_bytes(count)).ok_or("a listed segment smaller than its table")?;
    let row = |h: u64| -> u64 {
        let at = (block_bytes + (h - e.first) * segment::ROW) as usize;
        u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
    };
    let span = |h: u64| -> Result<(usize, usize), String> {
        let (s, t) = (row(h), if h == e.last { block_bytes } else { row(h + 1) });
        (s <= t && t <= block_bytes).then_some((s as usize, t as usize)).ok_or_else(|| format!("a bad table row at {h}"))
    };
    let mut taken = 0;
    for h in e.first..=e.last {
        let (s, t) = span(h)?;
        let here = crate::arcseg::unit_bytes(node, p, segment::FAMILY_BLOCKS, h as u32).ok_or_else(|| format!("block {h} isn't here"))?;
        if here[..] == data[s..t] {
            continue;
        }
        let id = node.chain.hash_at(p.chain_no, h as u32).map_err(|e| e.to_string())?.ok_or_else(|| format!("no block {h} here"))?;
        same_block_other_auxpow(p, h as u32, &id, &here, &data[s..t])?;
        taken += 1;
    }
    if taken == 0 {
        return Err("no block differs (the roots made here are stale?)".into());
    }
    let r = crate::arcseal::seal_with(node, net, p, segment::FAMILY_BLOCKS, *seg, e.first, e.last, e.bytes, e.root, false, &mut |h| {
        let (s, t) = span(h)?;
        Ok(data[s..t].to_vec())
    })?;
    let aside = crate::arcseal::set_aside(node, net, &ours)?;
    eprintln!("arc: {} {}..={}: sealed the listed form ({}); our own form set aside in {}", p.name, r.first, r.last, hex::encode(&r.segment[..8]), aside.display());
    crate::arcseg::prune_sealed(node, p, e.first, e.last);
    crate::arcseg::forget_roots(node, p, segment::FAMILY_BLOCKS, e.first, e.last);
    Ok(taken)
}

/// From one holder: the proof that the segment holds a header that isn't the source chain's, if it does.
/// `kind`: the units the listing's root is over (crate::arcseg::listed_kind: canonical merge-mined blocks from rules
/// version 10).
/// What [`reseal_canonical`] did: whether it sealed the canonical form, and whether a raw replica of exactly those
/// heights is still kept because the chain still has it registered.
struct Resealed {
    sealed: bool,
    raw_kept: bool,
}

/// Rules version 10 (docs/ARC-ROOTS.md): a canonical listing whose root this arcade makes, held here only in raw form
/// (a replica of the same heights sealed before the version, or a segment open across it): sealed again in canonical
/// form from this arcade's own blocks (seal_with). The raw replica of exactly those heights is set aside (moved to
/// quarantine/, never deleted) only once the chain no longer has it registered: until then an audit may pick it, and
/// it must be here to answer (the_wizard, testnet block 15,796: set aside while registered, picked, missed).
fn reseal_canonical(node: &Node, net: &arcade_arc::params::Net, reg: &arcade_arc::registry::Registry, p: &'static arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash) -> Result<Resealed, String> {
    let mine = crate::arcseal::replicas(node, net);
    let me = node.identity.verifying_key().to_bytes();
    let covered = |r: &crate::arcseal::Replica| r.chain == p.key && r.family == segment::FAMILY_BLOCKS && !r.canon && r.first <= e.last && e.first <= r.last;
    // The raw replica of exactly these heights: set aside if the chain let it go, else kept (whether it is kept).
    let settle_raw = |mine: &[crate::arcseal::Replica]| -> Result<bool, String> {
        let Some(raw) = mine.iter().find(|x| covered(x) && x.first == e.first && x.last == e.last) else { return Ok(false) };
        if reg.registered(&block::replica_id(net, &raw.segment, &me)) {
            return Ok(true);
        }
        let aside = crate::arcseal::set_aside(node, net, raw)?;
        eprintln!("arc: {} {}..={}: the raw form, no longer registered, set aside in {}", p.name, raw.first, raw.last, aside.display());
        Ok(false)
    };
    if mine.iter().any(|r| r.segment == *seg) {
        return Ok(Resealed { sealed: false, raw_kept: settle_raw(&mine)? });
    }
    if !mine.iter().any(covered) {
        return Ok(Resealed { sealed: false, raw_kept: false }); // nothing of those heights sealed here: the sealing run takes them in canonical form
    }
    if crate::arcseal::sealing().is_some() {
        return Err("a segment is being sealed: next round".into());
    }
    let r = crate::arcseal::seal_with(node, net, p, segment::FAMILY_BLOCKS, *seg, e.first, e.last, e.bytes, e.root, true, &mut |h| {
        crate::arcseg::unit_bytes(node, p, crate::arcseg::UNIT_CANON, h as u32).ok_or_else(|| format!("block {h} isn't here"))
    })?;
    eprintln!("arc: {} {}..={}: sealed in canonical form ({})", p.name, r.first, r.last, hex::encode(&r.segment[..8]));
    let raw_kept = settle_raw(&mine)?;
    if raw_kept {
        eprintln!("arc: {} {}..={}: the raw form stays while the chain has it registered (an audit may pick it)", p.name, e.first, e.last);
    }
    Ok(Resealed { sealed: true, raw_kept })
}

fn investigate(node: &Node, p: &arcade_chain::params::ChainParams, e: &arcade_arc::block::CatalogEntry, seg: &Hash, peer: &str, kind: u8) -> Option<BadHeader> {
    // Their leaf hashes, page by page, and ours: where they first differ.
    let theirs = their_hashes(node, p, e, seg, peer, kind)?;
    showed(true);
    let mut data = Vec::new();
    let mut sizes = Vec::new();
    for h in e.first..=e.last {
        let u = crate::arcseg::unit_bytes(node, p, kind, h as u32)?;
        sizes.push(u.len() as u64);
        data.extend(u);
    }
    data.extend(segment::table(&sizes));
    let at = first_difference(&leaf_hashes(&data), &theirs)? * DATA_LEAF as u64;
    // Their table: the block holding that byte (or, in the table, the height of that row).
    let block_bytes = e.bytes.checked_sub(segment::table_bytes(e.last - e.first + 1))?;
    let row = |h: u64| bytes_from(peer, seg, &e.root, e.bytes, segment::row_at(block_bytes, e.first, h), segment::ROW).and_then(|r| r.row(segment::row_at(block_bytes, e.first, h)));
    let height = if at >= block_bytes { (e.first + (at - block_bytes) / segment::ROW).min(e.last) } else { height_holding(e.first, e.last, at, row)? };
    let row_run = bytes_from(peer, seg, &e.root, e.bytes, segment::row_at(block_bytes, e.first, height), segment::ROW)?;
    let start = row_run.row(segment::row_at(block_bytes, e.first, height))?;
    let header = bytes_from(peer, seg, &e.root, e.bytes, start, 80)?;
    let h80 = header.bytes(start, 80)?;
    let ours: Hash256 = node.chain.hash_at(p.chain_no, height as u32).ok()??;
    if arcade_chain::hash::sha256d(&h80) == ours {
        // The right header, other transactions: challenge the first that isn't in our block (second kind).
        challenge(node, p, e, seg, peer, height, block_bytes, kind);
        return None;
    }
    Some(BadHeader { segment: *seg, height, row: row_run, header })
}

/// The second kind (§2.4): block `height` of the listed segment has the right header but holds a transaction our block
/// doesn't. Its body is fetched from `peer`, read transaction by transaction, and the first one not in our block is
/// challenged (posted as Item::TxChallenge, signed by this arcade).
#[allow(clippy::too_many_arguments)]
fn challenge(node: &Node, p: &arcade_chain::params::ChainParams, e: &block::CatalogEntry, seg: &Hash, peer: &str, height: u64, block_bytes: u64, kind: u8) -> Option<()> {
    let rows_at = segment::row_at(block_bytes, e.first, height);
    let row = bytes_from(peer, seg, &e.root, e.bytes, rows_at, if height == e.last { segment::ROW } else { 2 * segment::ROW })?;
    let start = row.row(rows_at)?;
    let end = if height == e.last { block_bytes } else { row.row(rows_at + segment::ROW)? };
    // Their block, fetched a run at a time.
    if unit_span(start, end, block_bytes, 80).is_none() {
        eprintln!("arc: {} block {height} in the listed segment is said to be at {start}..{end} of {block_bytes}: not fetched", p.name);
        return None;
    }
    let mut body = Vec::new();
    let mut at = start;
    while at < end {
        let len = (end - at).min(LEAVES_PER_RUN * DATA_LEAF as u64 - DATA_LEAF as u64);
        let run = bytes_from(peer, seg, &e.root, e.bytes, at, len)?;
        body.extend(run.bytes(at, len)?);
        at += len;
    }
    let theirs = arcade_chain::Block::parse_with(&body, &crate::arcseg::unit_format(p, kind)).ok()?;
    let raw_ours = crate::arcseg::unit_bytes(node, p, segment::FAMILY_BLOCKS, height as u32)?;
    let ours = arcade_chain::Block::parse_with(&raw_ours, &p.format).ok()?;
    let known: BTreeSet<Hash256> = ours.txs.iter().map(|t| t.txid).collect();
    // Where each of their transactions starts: after the header (and AuxPoW) and the count, back to back.
    let txs_bytes: u64 = theirs.txs.iter().map(|t| t.raw.len() as u64).sum();
    let mut off = start + body.len() as u64 - txs_bytes;
    for t in &theirs.txs {
        let len = t.raw.len() as u64;
        if !known.contains(&t.txid) {
            if len > (LEAVES_PER_RUN - 1) * DATA_LEAF as u64 {
                eprintln!("arc: {} block {height}'s transaction {} isn't ours but is too big to challenge", p.name, t.txid.to_hex());
                return None;
            }
            let header = bytes_from(peer, seg, &e.root, e.bytes, start, 80)?;
            let tx = bytes_from(peer, seg, &e.root, e.bytes, off, len)?;
            let mut c = TxChallenge { segment: *seg, height, row, header, at: off, len, tx, challenger: node.identity.verifying_key().to_bytes(), sig: [0; 64] };
            let net = crate::arcsvc::svc()?.net();
            c.sig = block::sign(&node.identity, &c.message(&net));
            eprintln!("arc: {} block {height} in the listed segment holds transaction {} that isn't in it: challenged", p.name, t.txid.to_hex());
            crate::arcseg::add(Item::TxChallenge(Box::new(c)));
            return Some(());
        }
        off += len;
    }
    None
}

/// Demand `count` leaves of a listed segment from `first` on the chain (§2.4), signed by this arcade.
pub fn demand(node: &Node, net: &Net, segment: &Hash, first: u64, count: u64) -> Result<Hash, String> {
    let mut d = RevealDemand { segment: *segment, first, count, demander: node.identity.verifying_key().to_bytes(), sig: [0; 64] };
    d.sig = block::sign(&node.identity, &d.message(net));
    let id = d.id(net);
    if !crate::arcseg::post(Item::RevealDemand(d)) {
        return Err("too many of this arcade's items wait for a block already".into());
    }
    Ok(id)
}

/// Answer the open challenges and reveal demands against segments this arcade holds (§2.4): for a challenge, the
/// transaction of its own block that covers the challenged byte, with its Merkle path; for a demand, the leaves from
/// its sealed copy with their path.
pub fn answer(node: &Node, net: &Net, reg: &arcade_arc::registry::Registry) {
    // Its own answers.
    let waiting = crate::arcseg::own();
    let me = node.identity.verifying_key().to_bytes();
    for r in crate::arcseal::replicas(node, net) {
        for (id, first, count) in reg.demands_on(&r.segment) {
            if waiting.iter().any(|i| matches!(i, Item::RevealAnswer(a) if a.demand == id)) {
                continue;
            }
            let leaves: Option<Vec<[u8; DATA_LEAF]>> = (first..first + count).map(|i| r.data_leaf(&me, i).ok()).collect();
            let path = r.data_run_path(&me, first, count).ok();
            match (leaves, path) {
                (Some(leaves), Some(path)) => {
                    eprintln!("arc: answered a reveal demand for {count} leaves of a segment this arcade holds");
                    crate::arcseg::add(Item::RevealAnswer(RevealAnswer { demand: id, run: Run { first, leaves, path } }));
                }
                _ => {
                    if UNANSWERED.lock().unwrap().insert(id) {
                        eprintln!("arc: a reveal demand this arcade can't answer from its sealed copy");
                    }
                }
            }
        }
        let open = reg.challenges_on(&r.segment);
        if open.is_empty() {
            continue;
        }
        let Some(p) = arcade_chain::params::by_key(&r.chain) else { continue };
        for (id, height, at) in open {
            if waiting.iter().any(|i| matches!(i, Item::TxAnswer(a) if a.challenge == id)) {
                continue;
            }
            match answer_one(node, p, &r, id, height, at) {
                Some(a) => {
                    eprintln!("arc: answered a challenge to {} block {height}", p.name);
                    crate::arcseg::add(Item::TxAnswer(a));
                }
                None => {
                    if UNANSWERED.lock().unwrap().insert(id) {
                        eprintln!("arc: a challenge to {} block {height} that this arcade can't answer", p.name);
                    }
                }
            }
        }
    }
}

fn answer_one(node: &Node, p: &arcade_chain::params::ChainParams, r: &crate::arcseal::Replica, id: Hash, height: u64, at: u64) -> Option<TxAnswer> {
    // Our segment, as it is listed: the blocks, then the table.
    let mut data = Vec::new();
    let mut sizes = Vec::new();
    let kind = crate::arcseg::listed_kind(r.family, r.canon);
    for h in r.first..=r.last {
        let u = crate::arcseg::unit_bytes(node, p, kind, h as u32)?;
        sizes.push(u.len() as u64);
        data.extend(u);
    }
    let start: u64 = sizes[..(height - r.first) as usize].iter().sum();
    data.extend(segment::table(&sizes));
    let raw = &data[start as usize..(start + sizes[(height - r.first) as usize]) as usize];
    let b = arcade_chain::Block::parse_with(raw, &crate::arcseg::unit_format(p, kind)).ok()?;
    let txs_bytes: u64 = b.txs.iter().map(|t| t.raw.len() as u64).sum();
    let mut off = start + raw.len() as u64 - txs_bytes;
    let ids: Vec<Hash256> = b.txs.iter().map(|t| t.txid).collect();
    for (i, t) in b.txs.iter().enumerate() {
        let len = t.raw.len() as u64;
        if off <= at && at < off + len {
            let (first, n) = segment::leaves_of(off, len);
            let run = Run::of(&data, first, n).ok()?;
            let path = merkle_path(&ids, i);
            return Some(TxAnswer { challenge: id, at: off, len, tx: run, index: i as u64, path });
        }
        off += len;
    }
    None
}

/// A transaction's Merkle path in its block (Bitcoin's tree: the last node doubled on odd levels).
pub fn merkle_path(ids: &[Hash256], mut i: usize) -> Vec<Hash> {
    let (mut level, mut path) = (ids.to_vec(), Vec::new());
    while level.len() > 1 {
        if level.len() % 2 == 1 {
            level.push(*level.last().expect("not empty"));
        }
        path.push(level[i ^ 1].0);
        level = level.chunks(2).map(|x| arcade_chain::hash::sha256d(&[x[0].0, x[1].0].concat())).collect();
        i /= 2;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes and places a listing claims are held against ours before anything is fetched for them.
    #[test]
    fn claimed_sizes_are_bounded() {
        assert!(near_size(1_000, 1_000) && near_size(3 << 30, 2 << 30));
        assert!(!near_size(1 << 60, 2 << 30) && !near_size(u64::MAX, 2 << 30) && !near_size(1 << 40, 0));
        assert_eq!(unit_span(100, 400, 1_000, 80), Some(300));
        assert_eq!(unit_span(100, 100 + (1 << 62), u64::MAX, 80), None);
        assert_eq!(unit_span(100, 1_001, 1_000, 80), None, "past the units");
        assert_eq!(unit_span(400, 100, 1_000, 80), None, "backwards");
        assert_eq!(unit_span(100, 150, 1_000, 80), None, "no room for a header");
    }

    /// Held by the tests that list something in UNSERVED: each looks at all of it.
    static LISTING: Mutex<()> = Mutex::new(());

    /// A listing nobody hands out is kept for the operator until it goes from the catalog.
    #[test]
    fn unserved_listings_are_shown_while_they_stand() {
        let _one = LISTING.lock().unwrap_or_else(|e| e.into_inner());
        let of = |n: u8| Unserved { chain: "doge", family: "blocks", why: NOT_HANDED_OUT, first: n as u64, last: n as u64 + 9, poster: [3; 32], merge_mined: true, asked: Instant::now() };
        for n in [201u8, 202] {
            UNSERVED.lock().unwrap().insert([n; 32], of(n));
        }
        let ids = |v: serde_json::Value| v["segments"].as_array().unwrap().iter().map(|x| x["first"].as_u64().unwrap()).collect::<Vec<_>>();
        assert_eq!(ids(unserved(|_| true)), vec![201, 202]);
        assert_eq!(ids(unserved(|id| id[0] == 202)), vec![202]);
        assert_eq!(ids(unserved(|_| false)), Vec::<u64>::new());
    }

    /// Only the peer asked answers an ask, once, and only while it is waited for: anything else is left out, however
    /// much of it comes, and an ask given up on leaves nothing behind.
    #[test]
    fn only_asked_for_answers_are_taken_in() {
        let ms = Duration::from_millis;
        let mine = || PENDING.lock().unwrap().keys().filter(|k| k.0.starts_with("fraud-test-")).count();
        for id in 0..500u64 {
            on_answer("fraud-test-a", &json!({"id": id}), b"junk");
        }
        assert_eq!(mine(), 0);
        let asked = std::thread::spawn(move || ask_within("fraud-test-a", json!({"kind": "h"}), ms(5_000), ms(5_000)));
        let id = loop {
            let id = OUTBOX.lock().unwrap().as_ref().and_then(|o| o.get("fraud-test-a")).and_then(|q| q.front()).and_then(|r| r["id"].as_u64());
            match id {
                Some(id) => break id,
                None => std::thread::sleep(ms(5)),
            }
        };
        on_answer("fraud-test-b", &json!({"id": id}), b"another peer's");
        on_answer("fraud-test-a", &json!({"id": id ^ 1}), b"another ask's");
        on_answer("fraud-test-a", &json!({"id": id}), b"the answer");
        on_answer("fraud-test-a", &json!({"id": id}), b"a second one");
        assert_eq!(asked.join().unwrap().map(|a| a.1), Some(b"the answer".to_vec()));
        // Nobody's link takes it: given up early, and gone from the queue.
        let t0 = Instant::now();
        assert!(ask_within("fraud-test-c", json!({"kind": "h"}), ms(50), ms(60_000)).is_none());
        assert!(t0.elapsed() < ms(30_000));
        assert_eq!(mine(), 0);
        assert!(!OUTBOX.lock().unwrap().as_ref().unwrap().keys().any(|k| k.starts_with("fraud-test-")));
    }

    /// Leaf hashes come in whole pages: an answer of fewer ends the look at once.
    #[test]
    fn leaf_hashes_come_in_whole_pages() {
        let n = 2 * HASHES_PER_PAGE + 7;
        let mut asked = Vec::new();
        let mut all = Vec::new();
        let whole = hash_pages(n, &mut all, |first| {
            asked.push(first);
            Some(vec![1; 32 * HASHES_PER_PAGE.min(n - first) as usize])
        });
        assert_eq!((whole, all.len() as u64, asked), (Some(()), n, vec![0, HASHES_PER_PAGE, 2 * HASHES_PER_PAGE]));
        for short in [0usize, 31, 32, 32 * (HASHES_PER_PAGE as usize - 1), 32 * (HASHES_PER_PAGE as usize + 1)] {
            let mut asks = 0;
            assert!(hash_pages(n, &mut Vec::new(), |_| { asks += 1; Some(vec![1; short]) }).is_none());
            assert_eq!(asks, 1, "{short} bytes");
        }
    }

    /// A look that ends early leaves its leaf hashes for the next one, which goes on from there; pages that don't make the
    /// listed root are asked for anew, and never stand in another holder's list.
    #[test]
    fn a_look_goes_on_where_the_last_one_stopped() {
        let _one = LISTING.lock().unwrap_or_else(|e| e.into_inner());
        let n = 3 * HASHES_PER_PAGE + 7;
        let leaves: Vec<Hash> = (0..n).map(|i| merkle::leaf_hash(&i.to_le_bytes())).collect();
        let root = merkle::root(&leaves).unwrap();
        let seg = [0xd1; 32];
        let kept = |peer: &str| KEPT.lock().unwrap().get(&(seg, peer.to_string())).map(|k| (k.hashes.len() as u64, k.whole));
        // `pages` pages, then nothing more; which ones were asked for.
        let look = |peer: &str, pages: usize, from: &[Hash]| {
            let mut asked = Vec::new();
            let r = go_on(&seg, peer, n, &root, |first| {
                asked.push(first / HASHES_PER_PAGE);
                (asked.len() <= pages).then(|| from[first as usize..(first + HASHES_PER_PAGE).min(n) as usize].concat())
            });
            (r.is_some(), asked)
        };
        let wrong = vec![[9; 32]; n as usize];
        assert_eq!(look("slow", 0, &leaves), (false, vec![0]));
        assert_eq!(kept("slow"), None);
        assert_eq!(look("other", 2, &wrong), (false, vec![0, 1, 2]));
        assert_eq!(look("slow", 2, &leaves), (false, vec![0, 1, 2]));
        assert_eq!(kept("slow"), Some((2 * HASHES_PER_PAGE, false)));
        assert_eq!(look("other", 9, &wrong), (false, vec![2, 3]));
        assert_eq!(kept("other"), None, "not the listed segment's");
        assert_eq!(look("slow", 9, &leaves), (true, vec![2, 3]));
        assert_eq!(look("other", 0, &wrong), (true, vec![]), "all here, and they make the root");
        assert_eq!((kept("slow"), kept("other")), (Some((n, true)), None));

        // A look that ran out of time is shown to the operator, for any family, until one shows the listing whole.
        let p = arcade_chain::params::by_key("doge").unwrap();
        let e = block::CatalogEntry { poster: [3; 32], chain: "doge".into(), family: segment::FAMILY_COINS, first: 10, last: 19, bytes: n * DATA_LEAF as u64, manifest: [0; 32], root, sig: [0; 64] };
        let says = || UNSERVED.lock().unwrap().get(&seg).map(|u| (u.family, u.why));
        let r = |late, shown| Outcome { found: None::<()>, put_off: false, late, shown };
        note_look(p, segment::FAMILY_COINS, &e, &seg, &r(true, false));
        assert_eq!(says(), Some(("coins", TOO_SLOW)));
        note_look(p, segment::FAMILY_COINS, &e, &seg, &r(false, false));
        assert!(says().is_some() && kept("slow").is_some(), "nobody asked meanwhile: as it was");
        note_look(p, segment::FAMILY_COINS, &e, &seg, &r(false, true));
        assert!(says().is_none() && kept("slow").is_none());

        // Bounded: past the most kept, the ones looked at longest ago go.
        for i in 0..KEPT_LISTS as u64 + 9 {
            let mut one = Some(vec![7; 32 * HASHES_PER_PAGE as usize]);
            go_on(&[0xd2; 32], &format!("many-{i}"), n, &root, |_| one.take());
        }
        let m = KEPT.lock().unwrap();
        assert!(m.len() <= KEPT_LISTS && m.values().map(|k| k.hashes.len()).sum::<usize>() <= KEPT_HASHES);
        assert!(m.keys().any(|k| k.1 == format!("many-{}", KEPT_LISTS + 8)) && !m.keys().any(|k| k.1 == "many-0"));
    }

    /// A holder whose answers all come, but slowly, ends at its time limit, and the watch then leaves it out; one that
    /// is in time isn't.
    #[test]
    fn a_slow_holder_ends_at_its_limit_and_rests() {
        let peer = "fraud-slow-a";
        crate::crvia::up(peer);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = done.clone();
        // The peer: a whole page for every ask (each takes the 200 ms `ask` looks at its answer in).
        let far = std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let asks: Vec<Value> = OUTBOX.lock().unwrap().as_mut().and_then(|o| o.get_mut(peer)).map(|q| q.drain(..).collect()).unwrap_or_default();
                for a in asks {
                    on_answer(peer, &json!({"id": a["id"]}), &vec![1; 32 * HASHES_PER_PAGE as usize]);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let show = |pages: u64, most: Duration| in_time(peer, most, || hash_pages(pages * HASHES_PER_PAGE, &mut Vec::new(), |first| ask(peer, json!({"kind": "h", "first": first})).map(|a| a.1)));
        assert!(show(2, Duration::from_secs(60)).found.is_some() && turn(peer) == Turn::Now);
        let t0 = Instant::now();
        let r = show(100, Duration::from_millis(700));
        assert_eq!((r.found, r.late, r.shown), (None, true, false));
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
        assert_eq!((turn(peer), turn("fraud-slow-b")), (Turn::Rests, Turn::Now));
        // One that shows a listing whole is out of its rest, proof or none.
        assert!(in_time(peer, Duration::from_secs(1), || { showed(true); None::<()> }).shown);
        assert_eq!(turn(peer), Turn::Now);
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        far.join().unwrap();
        crate::crvia::down(peer);
        assert!(NOW.get().is_none(), "no limit outside a look");
        // A usual segment (16 MiB and its table) has some minutes, the largest compared under half an hour.
        assert!(look_time(17 << 20) >= Duration::from_secs(300) && look_time(100 << 20) < Duration::from_secs(1_800));
    }

    /// A holder whose arcade is off for a while: nobody waits for it, and it is asked as before once it is back.
    #[test]
    fn a_holder_with_no_link_is_not_waited_for() {
        let peer = "fraud-away";
        let t0 = Instant::now();
        for _ in 0..200 {
            assert!(ask(peer, json!({"kind": "h", "first": 0})).is_none());
            assert_eq!(look(vec![peer.into()], 1, |p| ask(p, json!({"kind": "h", "first": 0}))), Outcome { found: None, put_off: false, late: false, shown: false });
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        assert_eq!((waited(peer), turn(peer)), (Duration::ZERO, Turn::Now));
        assert!(!OUTBOX.lock().unwrap().as_ref().is_some_and(|o| o.contains_key(peer)), "nothing left to send");
    }

    /// What a holder is waited for counts over all listings; the holders waited for least come first, and the slow ones
    /// together have only a part of a round.
    #[test]
    fn a_holders_waits_add_up_and_the_prompt_ones_come_first() {
        // A look that ended by itself, over half its time gone.
        let early = |peer: &str, used: u64, most: u64| {
            in_time(peer, Duration::from_secs(most), || {
                NOW.set(NOW.get().map(|l| Look { left: Duration::from_secs(most - used), ..l }));
                note_waited(peer, Duration::from_secs(used));
                None::<()>
            })
        };
        early("fraud-ends-a", 300, 420);
        assert_eq!(turn("fraud-ends-a"), Turn::Rests);
        // One that only doesn't answer (it may not hold the segment yet) doesn't rest: what it costs adds up.
        for n in 0..WAITED_MOST.as_secs() / 30 {
            assert_eq!(turn("fraud-quiet"), Turn::Now, "{n}");
            early("fraud-quiet", 30, 420);
            ROUND.set(ROUND_SLOW);
        }
        assert_eq!(turn("fraud-quiet"), Turn::Rests);
        // A slow one waits for the next round once the slow ones had their part of this one; the others don't.
        early("fraud-slowish", 90, 420);
        assert_eq!(in_turn(vec!["fraud-slowish".into(), "fraud-prompt".into()]), ["fraud-prompt", "fraud-slowish"]);
        ROUND.set(Duration::from_secs(20));
        assert_eq!(turn("fraud-slowish"), Turn::Now);
        early("fraud-slowish", 30, 420);
        assert_eq!((turn("fraud-slowish"), turn("fraud-prompt")), (Turn::NextRound, Turn::Now));
        let mut asked = Vec::new();
        let r = look(vec!["fraud-slowish".into(), "fraud-prompt".into()], 1, |p| { asked.push(p.to_string()); None::<()> });
        assert_eq!((r.found, r.put_off, asked), (None, true, vec!["fraud-prompt".to_string()]));
        ROUND.set(ROUND_SLOW);
        assert_eq!(turn("fraud-slowish"), Turn::Now);
    }

    /// Proofs are made of headers with the usual block id; other listings are shown to the operator.
    #[test]
    fn a_wrong_header_is_listed_or_proved() {
        let kot = arcade_chain::params::by_key("kot").unwrap();
        let e = |version: i32| {
            let mut data = [&version.to_le_bytes()[..], &[7; 86]].concat();
            data.extend(segment::table(&[90]));
            let e = block::CatalogEntry { chain: "kot".into(), family: segment::FAMILY_BLOCKS, first: 5, last: 5, bytes: data.len() as u64, manifest: [0; 32], root: [0; 32], poster: [0; 32], sig: [0; 64] };
            let run = Run::of_bytes(&data);
            (e, BadHeader { segment: [0; 32], height: 5, row: run.clone(), header: run })
        };
        for (p, version, made) in [(kot, 6, false), (kot, 7, true), (arcade_chain::params::by_key("doge").unwrap(), 2, true)] {
            let (e, f) = e(version);
            assert_eq!(proof_made(p, &e, &f), made, "{} {version}", p.key);
        }
    }

    #[test]
    fn the_block_holding_a_byte_is_found_by_the_table() {
        // Blocks of 100, 50, 200 and 10 bytes from height 7: they start at 0, 100, 150, 350.
        let starts = [0u64, 100, 150, 350];
        let row = |h: u64| starts.get((h - 7) as usize).copied();
        assert_eq!(height_holding(7, 10, 0, row), Some(7));
        assert_eq!(height_holding(7, 10, 99, row), Some(7));
        assert_eq!(height_holding(7, 10, 100, row), Some(8));
        assert_eq!(height_holding(7, 10, 349, row), Some(9));
        assert_eq!(height_holding(7, 10, 355, row), Some(10));
        // A path made here checks with the chain's own branch walk, at every position of odd and even trees.
        for n in [1usize, 2, 3, 5, 8] {
            let ids: Vec<Hash256> = (0..n).map(|i| Hash256([i as u8 + 1; 32])).collect();
            let root = arcade_chain::hash::merkle_root(&ids);
            for i in 0..n {
                let path: Vec<Hash256> = merkle_path(&ids, i).into_iter().map(Hash256).collect();
                assert_eq!(arcade_chain::hash::merkle_branch_root(ids[i], &path, i as u32), root, "{n} {i}");
            }
        }
        let h = |b: u8| [b; 32];
        assert_eq!(first_difference(&[h(1), h(2), h(3)], &[h(1), h(2), h(3)]), None);
        assert_eq!(first_difference(&[h(1), h(2), h(3)], &[h(1), h(9), h(3)]), Some(1));
        assert_eq!(first_difference(&[h(1), h(2)], &[h(1), h(2), h(3)]), Some(2));
    }

    /// Flopcoin block 335,921 as its P2P peers handed it out (2026-12-06): another merge-mined form of it (an AuxPoW
    /// byte changed) is the same block; a form whose proof doesn't hold, or with other transactions, isn't.
    #[test]
    fn a_merge_mined_block_in_another_form_is_the_same_block() {
        let p = arcade_chain::params::by_key("flop").unwrap();
        let real = include_bytes!("testdata/flop-335921.bin").to_vec();
        let id = arcade_chain::Block::parse_with(&real, &p.format).unwrap().id;
        assert_eq!(same_block_other_auxpow(p, 335_921, &id, &real, &real), Ok(()));
        // A byte inside the parent coinbase's script (header 80, then the coinbase: version 4, 1 input, outpoint 36,
        // script length 1): the same block, its proof no longer holding.
        let mut other = real.clone();
        other[80 + 4 + 1 + 36 + 1 + 2] ^= 1;
        assert_eq!(arcade_chain::Block::parse_with(&other, &p.format).unwrap().id, id, "the id covers the header only");
        assert_eq!(same_block_other_auxpow(p, 335_921, &id, &other, &real), Ok(()), "ours in another form: the listed one is taken");
        assert!(same_block_other_auxpow(p, 335_921, &id, &real, &other).unwrap_err().contains("AuxPoW"), "a listed form whose proof fails");
        // The last byte (the last transaction's lock time): other transactions.
        let mut txs = real.clone();
        *txs.last_mut().unwrap() ^= 1;
        assert!(same_block_other_auxpow(p, 335_921, &id, &real, &txs).is_err());
        assert!(same_block_other_auxpow(p, 335_921, &Hash256::ZERO, &real, &real).is_err(), "another block");
        // A byte after the block, and the same proof under another chain's id.
        let mut tail = real.clone();
        tail.push(0);
        assert!(same_block_other_auxpow(p, 335_921, &id, &real, &tail).is_err(), "trailing bytes");
        let doge = arcade_chain::params::by_key("doge").unwrap();
        assert!(same_block_other_auxpow(doge, 335_921, &id, &real, &real).unwrap_err().contains("AuxPoW"), "another chain's proof");
    }
}
